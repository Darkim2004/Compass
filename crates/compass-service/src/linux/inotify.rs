use super::budget::{Budget, Share};
use super::left_out_below;
use super::watcher::{Ending, Source, TOO_FAST};
use crate::log;
use crate::units::{own_exclusions, Unit};
use crate::watch::{Changed, Report};
use anyhow::{bail, ensure, Context, Result};
use compass_core::native;
use compass_windows::{is_excluded, is_locked, subfolders, HeldRoot};
use rustix::fs::inotify::{
    add_watch, init, remove_watch, CreateFlags, ReadFlags, Reader, WatchFlags,
};
use rustix::io::Errno;
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsStr;
use std::mem::MaybeUninit;
use std::ops::Bound;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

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

    pub(super) fn stop(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.stop)
    }

    pub(super) fn configured_exclusions(&self) -> Vec<PathBuf> {
        self.every_exclusion.clone()
    }

    pub(super) fn exclusions_of(&self, root: &Path) -> Vec<PathBuf> {
        self.exclusions
            .iter()
            .find(|(path, _)| path == root)
            .map_or(&self.every_exclusion, |(_, exclusions)| exclusions)
            .clone()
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
    name: Option<String>,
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

pub(super) struct Tree {
    root: PathBuf,
    identity: (u64, u64),
    inotify: OwnedFd,
    ending: Ending,
    exclusions: Vec<PathBuf>,
    share: Share,
    folders: Folders,
    listing: Vec<MaybeUninit<u8>>,
    buffer: Vec<MaybeUninit<u8>>,
    #[cfg(test)]
    hook: Option<Box<Hook>>,
}

impl Tree {
    pub(super) fn over(root: &Path, limits: &WatchLimits, ending: Ending) -> Result<Self> {
        let mut tree = Self::new(root, limits, ending)?;
        tree.watch_tree(&tree.ground()?, root)?;
        Ok(tree)
    }

    fn new(root: &Path, limits: &WatchLimits, ending: Ending) -> Result<Self> {
        Ok(Self {
            root: root.to_path_buf(),
            identity: HeldRoot::hold(root)?.identity()?,
            inotify: init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK).context("start inotify")?,
            ending,
            exclusions: limits.exclusions_of(root),
            share: Share::of(&limits.budget),
            folders: Folders::default(),
            listing: vec![MaybeUninit::uninit(); BUFFER],
            buffer: vec![MaybeUninit::uninit(); BUFFER],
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
        exclusions.extend(left_out_below(&self.root)?);
        Ok(Ground { held, exclusions })
    }

    fn watch_tree(&mut self, ground: &Ground, start: &Path) -> Result<()> {
        let mut pending = Vec::new();
        if !is_excluded(start, &ground.exclusions) {
            pending.push(start.to_path_buf());
        }
        while let Some(folder) = pending.pop() {
            ensure!(!self.ending.asked(), "the watch is being closed");
            match self.enter(ground, &folder) {
                Ok(found) => pending.extend(found.into_iter().filter(|path| !self.watches(path))),
                Err(error) if folder != self.root && is_left_to_the_walk(&error) => {}
                Err(error) => {
                    log::warn(&format!("cannot watch {}: {error:#}", folder.display()));
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    fn watches(&self, folder: &Path) -> bool {
        self.folders.by_path.contains_key(folder)
    }

    fn enter(&mut self, ground: &Ground, folder: &Path) -> Result<Vec<PathBuf>> {
        // Everybody who may see the root is told: the folder may be one that they may not.
        let unread = "read one of its folders";
        let handle = ground.held.open_folder(folder).context(unread)?;
        // A watch on it would keep it from being locked completely.
        if is_locked(&handle) {
            return Ok(Vec::new());
        }
        #[cfg(test)]
        self.run_hook(Step::Opened, folder);
        // Before the listing: a folder made between the two is then an event.
        self.watch(folder, &handle)?;
        #[cfg(test)]
        self.run_hook(Step::Watched, folder);
        subfolders(folder, &handle, &ground.exclusions, &mut self.listing).context(unread)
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
                return Err(std::io::Error::from(error)).context("watch one of its folders")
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

    fn take(
        &mut self,
        told: Told,
        ground: &mut Option<Ground>,
        changed: &mut Changed,
    ) -> Result<()> {
        ensure!(!told.events.contains(ReadFlags::QUEUE_OVERFLOW), TOO_FAST);
        if told.events.contains(ReadFlags::IGNORED) {
            if let Some(folder) = self.folders.remove(told.descriptor) {
                self.share.give_back();
                ensure!(*folder != *self.root, "{} was removed", folder.display());
            }
            return Ok(());
        }
        let Some(folder) = self.folders.by_descriptor.get(&told.descriptor) else {
            return Ok(());
        };
        let Some(name) = told.name.as_ref() else {
            // Only of the root: any other folder is named by the watch of its parent.
            if told.events.contains(ReadFlags::ATTRIB) && **folder == *self.root {
                changed.folders.insert(self.root.clone());
            }
            return Ok(());
        };
        if told.events.intersects(NAMED_ANEW | ReadFlags::DELETE) {
            changed.folders.insert(folder.to_path_buf());
        }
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
        changed.paths.insert(path);
        Ok(())
    }
}

impl Source for Tree {
    fn ending(&self) -> &Ending {
        &self.ending
    }

    fn events(&self) -> BorrowedFd<'_> {
        self.inotify.as_fd()
    }

    fn take_batch(&mut self, changed: &mut Changed) -> Result<Report> {
        let mut ground = None;
        for told in read_once(&self.inotify, &mut self.buffer)? {
            self.take(told, &mut ground, changed)?;
        }
        Ok(Report::Fine)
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
                    .map(|name| native::text(OsStr::from_bytes(name.to_bytes())).into_owned()),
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
