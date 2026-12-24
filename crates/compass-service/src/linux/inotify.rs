use super::budget::{Budget, Share};
use super::mounts_below;
use crate::units::{own_exclusions, Unit};
use crate::watch::Report;
use anyhow::{bail, ensure, Context, Result};
use compass_windows::{is_excluded, subfolders, HeldRoot};
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::fs::inotify::{
    add_watch, init, remove_watch, CreateFlags, ReadFlags, Reader, WatchFlags,
};
use rustix::io::Errno;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::{PipeReader, PipeWriter};
use std::mem::MaybeUninit;
use std::ops::Bound;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{Builder, JoinHandle};

const BUFFER: usize = 64 * 1024;
const WATCHED: WatchFlags = WatchFlags::CREATE
    .union(WatchFlags::DELETE)
    .union(WatchFlags::MOVED_FROM)
    .union(WatchFlags::MOVED_TO)
    .union(WatchFlags::MODIFY)
    .union(WatchFlags::ATTRIB)
    .union(WatchFlags::ONLYDIR)
    .union(WatchFlags::EXCL_UNLINK);
const NAMED_ANEW: ReadFlags = ReadFlags::CREATE
    .union(ReadFlags::MOVED_FROM)
    .union(ReadFlags::MOVED_TO);

#[derive(Default)]
pub(crate) struct WatchLimits {
    exclusions: Vec<(PathBuf, Vec<PathBuf>)>,
    every_exclusion: Vec<PathBuf>,
    budget: Arc<Budget>,
    stop: Arc<AtomicBool>,
}

impl WatchLimits {
    pub(crate) fn new(units: &[Unit], exclusions: &[PathBuf], stop: &Arc<AtomicBool>) -> Self {
        let of = |unit: &Unit| {
            let own = own_exclusions(unit, units, exclusions);
            let roots = unit.roots.clone();
            roots.into_iter().map(move |root| (root, own.clone()))
        };
        Self {
            exclusions: units.iter().flat_map(of).collect(),
            every_exclusion: exclusions.to_vec(),
            budget: Arc::default(),
            stop: Arc::clone(stop),
        }
    }

    fn exclusions_of(&self, root: &Path) -> Vec<PathBuf> {
        self.exclusions
            .iter()
            .find(|(path, _)| path == root)
            .map_or(&self.every_exclusion, |(_, exclusions)| exclusions)
            .clone()
    }
}

pub(crate) struct TreeWatcher {
    closing: PipeWriter,
    reader: JoinHandle<()>,
}

impl TreeWatcher {
    pub(crate) fn arm(
        root: &Path,
        limits: &WatchLimits,
        handler: impl Fn(Vec<PathBuf>, Report, String) + Send + 'static,
    ) -> Result<Self> {
        let (closed, closing) = std::io::pipe()?;
        let mut tree = Tree::new(root, limits, closed)?;
        tree.watch_tree(&tree.ground()?, root)?;
        let reader = Builder::new()
            .name("compass-inotify".into())
            .spawn(move || tree.follow(handler))?;
        Ok(Self { closing, reader })
    }

    pub(crate) fn close(self, _root: &Path) {
        drop(self.closing);
        // A reader that panicked has closed its watches too.
        let _ = self.reader.join();
    }
}

#[derive(Default)]
struct Folders {
    by_descriptor: HashMap<i32, Arc<Path>>,
    by_path: BTreeMap<Arc<Path>, i32>,
}

impl Folders {
    fn insert(&mut self, descriptor: i32, path: &Path) -> Option<i32> {
        let path: Arc<Path> = path.into();
        if let Some(old) = self
            .by_descriptor
            .insert(descriptor, Arc::clone(&path))
            .filter(|old| *old != path)
        {
            self.by_path.remove(&old);
        }
        let replaced = self.by_path.insert(path, descriptor)?;
        if replaced == descriptor {
            return None;
        }
        self.by_descriptor.remove(&replaced);
        Some(replaced)
    }

    fn remove(&mut self, descriptor: i32) -> Option<Arc<Path>> {
        let path = self.by_descriptor.remove(&descriptor)?;
        self.by_path.remove(&path);
        Some(path)
    }

    fn at_or_below(&self, path: &Path) -> Vec<i32> {
        self.by_path
            .range::<Path, _>((Bound::Included(path), Bound::Unbounded))
            .take_while(|(folder, _)| folder.starts_with(path))
            .map(|(_, descriptor)| *descriptor)
            .collect()
    }
}

struct Told {
    descriptor: i32,
    events: ReadFlags,
    name: Option<OsString>,
}

// Read again for each batch that adds folders: held for longer, the root could not be unmounted.
struct Ground {
    held: HeldRoot,
    exclusions: Vec<PathBuf>,
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq)]
enum Step {
    Opened,
    Watched,
}

#[cfg(test)]
type Hook = dyn FnMut(Step, &Path) + Send;

struct Tree {
    root: PathBuf,
    identity: (u64, u64),
    inotify: OwnedFd,
    closed: PipeReader,
    stop: Arc<AtomicBool>,
    exclusions: Vec<PathBuf>,
    share: Share,
    folders: Folders,
    listing: Vec<MaybeUninit<u8>>,
    #[cfg(test)]
    hook: Option<Box<Hook>>,
}

impl Tree {
    fn new(root: &Path, limits: &WatchLimits, closed: PipeReader) -> Result<Self> {
        Ok(Self {
            root: root.to_path_buf(),
            identity: HeldRoot::hold(root)?.identity()?,
            inotify: init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).context("start inotify")?,
            closed,
            stop: Arc::clone(&limits.stop),
            exclusions: limits.exclusions_of(root),
            share: Share::of(&limits.budget),
            folders: Folders::default(),
            listing: vec![MaybeUninit::uninit(); BUFFER],
            #[cfg(test)]
            hook: None,
        })
    }

    fn ground(&self) -> Result<Ground> {
        let held = HeldRoot::hold(&self.root)?;
        ensure!(
            held.identity()? == self.identity,
            "another folder has taken its place"
        );
        let mut exclusions = self.exclusions.clone();
        exclusions.extend(mounts_below(&self.root)?);
        Ok(Ground { held, exclusions })
    }

    fn closing(&self) -> bool {
        let now = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let mut closed = [PollFd::new(&self.closed, PollFlags::IN)];
        self.stop.load(Ordering::Relaxed) || poll(&mut closed, Some(&now)) != Ok(0)
    }

    fn watch_tree(&mut self, ground: &Ground, start: &Path) -> Result<()> {
        let mut pending = Vec::new();
        if start.to_str().is_some() && !is_excluded(start, &ground.exclusions) {
            pending.push(start.to_path_buf());
        }
        while let Some(folder) = pending.pop() {
            ensure!(!self.closing(), "the watch is being closed");
            match self.enter(ground, &folder) {
                Ok(found) => pending.extend(found.into_iter().filter(|path| !self.watches(path))),
                Err(error) if folder != self.root && is_left_to_the_walk(&error) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn watches(&self, folder: &Path) -> bool {
        self.folders.by_path.contains_key(folder)
    }

    fn enter(&mut self, ground: &Ground, folder: &Path) -> Result<Vec<PathBuf>> {
        let unread = || format!("read {}", folder.display());
        let handle = ground.held.open_folder(folder).with_context(unread)?;
        #[cfg(test)]
        self.run_hook(Step::Opened, folder);
        // Before the listing: a folder made between the two is then an event.
        self.watch(folder, &handle)?;
        #[cfg(test)]
        self.run_hook(Step::Watched, folder);
        subfolders(folder, &handle, &ground.exclusions, &mut self.listing).with_context(unread)
    }

    #[cfg(test)]
    fn run_hook(&mut self, step: Step, folder: &Path) {
        if let Some(hook) = self.hook.as_mut() {
            hook(step, folder);
        }
    }

    fn watch(&mut self, folder: &Path, handle: &OwnedFd) -> Result<()> {
        let through = format!("/proc/self/fd/{}", handle.as_raw_fd());
        let descriptor = match add_watch(&self.inotify, through, WATCHED) {
            Ok(descriptor) => descriptor,
            Err(Errno::NOSPC) => bail!(self.share.refused()),
            Err(error) => {
                return Err(std::io::Error::from(error))
                    .with_context(|| format!("watch {}", folder.display()))
            }
        };
        if !self.folders.by_descriptor.contains_key(&descriptor) && !self.share.take() {
            bail!(self.share.exhausted());
        }
        if let Some(replaced) = self.folders.insert(descriptor, folder) {
            self.unwatch(replaced);
        }
        Ok(())
    }

    fn unwatch(&mut self, descriptor: i32) {
        // An error means that the folder is gone, and its watch with it.
        let _ = remove_watch(&self.inotify, descriptor);
        self.share.give_back();
    }

    fn forget(&mut self, path: &Path) {
        for descriptor in self.folders.at_or_below(path) {
            self.folders.remove(descriptor);
            self.unwatch(descriptor);
        }
    }

    fn follow(mut self, handler: impl Fn(Vec<PathBuf>, Report, String)) {
        let mut buffer = vec![MaybeUninit::uninit(); BUFFER];
        while self.wait() {
            let mut changed = HashSet::new();
            let read = self.take_batch(&mut buffer, &mut changed);
            if self.closing() {
                return;
            }
            let changed = changed.into_iter().collect();
            if let Err(error) = read {
                handler(changed, Report::Ended, format!("{error:#}"));
                return;
            }
            handler(changed, Report::Fine, String::new());
        }
    }

    fn wait(&self) -> bool {
        loop {
            let mut ready = [
                PollFd::new(&self.closed, PollFlags::IN),
                PollFd::new(&self.inotify, PollFlags::IN),
            ];
            if poll(&mut ready, None) != Err(Errno::INTR) {
                return ready[0].revents().is_empty();
            }
        }
    }

    fn take_batch(
        &mut self,
        buffer: &mut [MaybeUninit<u8>],
        changed: &mut HashSet<PathBuf>,
    ) -> Result<()> {
        let mut ground = None;
        for told in read_once(&self.inotify, buffer)? {
            self.take(told, &mut ground, changed)?;
        }
        Ok(())
    }

    fn take(
        &mut self,
        told: Told,
        ground: &mut Option<Ground>,
        changed: &mut HashSet<PathBuf>,
    ) -> Result<()> {
        ensure!(
            !told.events.contains(ReadFlags::QUEUE_OVERFLOW),
            "changes came faster than they could be read"
        );
        if told.events.contains(ReadFlags::IGNORED) {
            if let Some(folder) = self.folders.remove(told.descriptor) {
                self.share.give_back();
                ensure!(*folder != *self.root, "{} was removed", folder.display());
            }
            return Ok(());
        }
        let (Some(folder), Some(name)) = (
            self.folders.by_descriptor.get(&told.descriptor),
            told.name.as_ref(),
        ) else {
            return Ok(());
        };
        let path = folder.join(name);
        if told.events.contains(ReadFlags::ISDIR) {
            let anew = told.events.intersects(NAMED_ANEW);
            if anew {
                self.forget(&path);
            }
            // A change of its mode may let it be read, or let what is below it be reached.
            if anew || told.events.contains(ReadFlags::ATTRIB) {
                let ground = match ground {
                    Some(ground) => ground,
                    None => ground.insert(self.ground()?),
                };
                self.watch_tree(ground, &path)?;
            }
        }
        changed.insert(path);
        Ok(())
    }
}

fn read_once(inotify: &OwnedFd, buffer: &mut [MaybeUninit<u8>]) -> Result<Vec<Told>> {
    let mut told = Vec::new();
    let mut reader = Reader::new(inotify, buffer);
    loop {
        match reader.next() {
            Ok(event) => told.push(Told {
                descriptor: event.wd(),
                events: event.events(),
                name: event
                    .file_name()
                    .map(|name| OsStr::from_bytes(name.to_bytes()).to_os_string()),
            }),
            Err(Errno::AGAIN | Errno::INTR) => return Ok(told),
            Err(error) => return Err(error).context("read inotify"),
        }
        if reader.is_buffer_empty() {
            return Ok(told);
        }
    }
}

fn is_left_to_the_walk(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref().and_then(Errno::from_io_error),
        Some(Errno::NOENT | Errno::NOTDIR | Errno::LOOP | Errno::ACCESS | Errno::NAMETOOLONG)
    )
}

#[cfg(test)]
mod tests;
