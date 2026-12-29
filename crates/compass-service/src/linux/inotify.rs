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
use std::fmt;
use std::mem::MaybeUninit;
use std::ops::Bound;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

const UNREAD_RETRY: Duration = Duration::from_secs(15 * 60);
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

// Everybody who may see the root is told: the folder may be one that they may not.
#[derive(Debug)]
struct Unread;

impl fmt::Display for Unread {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("read one of its folders")
    }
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
    Adding,
    Watched,
    Listed,
}

#[cfg(test)]
type Hook = dyn FnMut(Step, &Path) -> Option<Errno> + Send;

pub(super) struct Tree {
    root: PathBuf,
    identity: (u64, u64),
    inotify: OwnedFd,
    ending: Ending,
    exclusions: Vec<PathBuf>,
    share: Share,
    folders: Folders,
    unread: BTreeMap<PathBuf, Errno>,
    tried_at: Instant,
    listing: Vec<MaybeUninit<u8>>,
    buffer: Vec<MaybeUninit<u8>>,
    #[cfg(test)]
    hook: Option<Box<Hook>>,
}

impl Tree {
    pub(super) fn over(root: &Path, limits: &WatchLimits, ending: Ending) -> Result<Self> {
        let mut tree = Self::new(root, limits, ending)?;
        tree.watch_tree(&tree.ground()?, root)?;
        if let Some((first, errno)) = tree.unread.first_key_value() {
            log::warn(&format!(
                "{} folders below {} cannot be read and are not watched, {} among them ({}); \
                 they are tried again every 15 minutes",
                tree.unread.len(),
                root.display(),
                first.display(),
                std::io::Error::from(*errno)
            ));
        }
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
            unread: BTreeMap::new(),
            tried_at: Instant::now(),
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
            match self.enter(ground, &folder, &mut pending) {
                Ok(()) => {
                    self.unread.remove(&folder);
                }
                Err(error) => self.leave_out(folder, error)?,
            }
        }
        Ok(())
    }

    fn leave_out(&mut self, folder: PathBuf, error: anyhow::Error) -> Result<()> {
        let is_below = folder != self.root;
        match error.downcast_ref().and_then(Errno::from_io_error) {
            Some(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) if is_below => {
                self.unread.remove(&folder);
            }
            // An event tells when that changes.
            Some(Errno::ACCESS | Errno::NAMETOOLONG) if is_below => {}
            Some(errno) if is_below && error.is::<Unread>() && !is_shortage(errno) => {
                self.unread.insert(folder, errno);
            }
            _ => {
                log::warn(&format!("cannot watch {}: {error:#}", folder.display()));
                return Err(error);
            }
        }
        Ok(())
    }

    fn try_unread_again(
        &mut self,
        ground: &mut Option<Ground>,
        changed: &mut Changed,
    ) -> Result<()> {
        let ground = self.stand_on(ground)?;
        let folders: Vec<PathBuf> = self.unread.keys().cloned().collect();
        for folder in folders {
            let watched = self.folders.by_path.len();
            self.watch_tree(ground, &folder)?;
            let is_read = !self.unread.contains_key(&folder) && self.watches(&folder);
            // A listing that fails again may have told of more folders than the last.
            if is_read || self.folders.by_path.len() > watched {
                changed.paths.insert(folder);
            }
        }
        self.tried_at = Instant::now();
        Ok(())
    }

    fn stand_on<'a>(&self, ground: &'a mut Option<Ground>) -> Result<&'a Ground> {
        match ground {
            Some(ground) => Ok(ground),
            None => Ok(ground.insert(self.ground()?)),
        }
    }

    fn watches(&self, folder: &Path) -> bool {
        self.folders.by_path.contains_key(folder)
    }

    fn enter(&mut self, ground: &Ground, folder: &Path, pending: &mut Vec<PathBuf>) -> Result<()> {
        let handle = ground.held.open_folder(folder).context(Unread)?;
        // A watch on it would keep it from being locked completely.
        if is_locked(&handle) {
            return Ok(());
        }
        #[cfg(test)]
        self.run_hook(Step::Opened, folder).context(Unread)?;
        // Before the listing: a folder made between the two is then an event.
        self.watch(folder, &handle)?;
        #[cfg(test)]
        self.run_hook(Step::Watched, folder).context(Unread)?;
        let mut found = Vec::new();
        let buffer = &mut self.listing;
        let listed = subfolders(folder, &handle, &ground.exclusions, buffer, &mut found);
        #[cfg(test)]
        let listed = listed.and_then(|()| self.run_hook(Step::Listed, folder));
        // What was listed before a failure is entered, as the walk enters it.
        pending.extend(found.into_iter().filter(|path| !self.watches(path)));
        listed.context(Unread)
    }

    #[cfg(test)]
    fn run_hook(&mut self, step: Step, folder: &Path) -> std::io::Result<()> {
        let failure = self.hook.as_mut().and_then(|hook| hook(step, folder));
        failure.map_or(Ok(()), |errno| Err(errno.into()))
    }

    fn watch(&mut self, folder: &Path, handle: &OwnedFd) -> Result<()> {
        #[cfg(test)]
        self.run_hook(Step::Adding, folder)
            .context("watch one of its folders")?;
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
                self.watch_tree(self.stand_on(ground)?, &path)?;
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
        if self.wakes_at().is_some_and(|at| Instant::now() >= at) {
            self.try_unread_again(&mut ground, changed)?;
        }
        Ok(Report::Fine)
    }

    fn wakes_at(&self) -> Option<Instant> {
        (!self.unread.is_empty()).then(|| self.tried_at + UNREAD_RETRY)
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

// Of the process or of the system: it says nothing about the folder.
fn is_shortage(errno: Errno) -> bool {
    matches!(errno, Errno::MFILE | Errno::NFILE | Errno::NOMEM)
}

#[cfg(test)]
mod tests;
