use super::btrfs::{top_of, BTRFS};
use super::handles::{number, open_by_handle, path_of, taken, HANDLE_HEADER};
use super::inotify::WatchLimits;
use super::watcher::{Ending, Source};
use crate::watch::{Changed, Report};
use anyhow::{bail, ensure, Context, Result};
use compass_core::native;
use compass_windows::{is_excluded, HeldRoot};
use nix::errno::Errno;
use nix::libc;
use nix::sys::fanotify::{EventFFlags, Fanotify, InitFlags, MarkFlags, MaskFlags};
use rustix::fs::{fstat, fstatfs};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

// Others may call a living folder stale, and its changes would be lost in silence.
const EXT: i64 = 0xEF53;
const XFS: i64 = 0x5846_5342;

const NAMED: MaskFlags = MaskFlags::FAN_CREATE
    .union(MaskFlags::FAN_DELETE)
    .union(MaskFlags::FAN_MOVED_FROM)
    .union(MaskFlags::FAN_MOVED_TO);
const TOLD: MaskFlags = NAMED
    .union(MaskFlags::FAN_MODIFY)
    .union(MaskFlags::FAN_CLOSE_WRITE)
    .union(MaskFlags::FAN_ATTRIB)
    .union(MaskFlags::FAN_ONDIR);
const NEVER_ASKED: MaskFlags = MaskFlags::FAN_OPEN;

pub(super) const ONLY_HANDLES: InitFlags = InitFlags::FAN_CLASS_NOTIF
    .union(InitFlags::FAN_CLOEXEC)
    .union(InitFlags::FAN_NONBLOCK)
    .union(InitFlags::from_bits_retain(libc::FAN_REPORT_DFID_NAME));

const BUFFER: usize = 256 * 1024;
// Read at once, each write of a busy file would wake the reader.
const GATHERING: Duration = Duration::from_millis(10);
const PATIENCE: Duration = Duration::from_secs(5);

pub(super) struct Mark {
    fanotify: Fanotify,
    root: PathBuf,
    identity: (u64, u64),
}

impl Mark {
    pub(super) fn on_disk_of(root: &Path) -> Result<Self> {
        let held = HeldRoot::hold(root)?;
        let folder = held.open_folder(root)?;
        ensure!(
            matches!(fstatfs(&folder)?.f_type, EXT | XFS | BTRFS),
            "its file system is not ext4, XFS or btrfs"
        );
        let whole = whole_disk(folder).context("open the top of its volume")?;
        let fanotify =
            Fanotify::init(ONLY_HANDLES, EventFFlags::O_RDONLY).context("start fanotify")?;
        fanotify
            .mark(
                on_the_disk(MarkFlags::FAN_MARK_ADD),
                TOLD,
                &whole,
                Some("."),
            )
            .context("follow the whole disk with fanotify")?;
        Ok(Self {
            fanotify,
            root: root.to_path_buf(),
            identity: held.identity()?,
        })
    }

    // Taking away what was never asked changes nothing, but fails when there is no mark.
    pub(super) fn is_gone(&self) -> bool {
        let root = HeldRoot::hold(&self.root).and_then(|held| held.open_folder(&self.root));
        match root.and_then(whole_disk) {
            Ok(whole) => {
                let remove = on_the_disk(MarkFlags::FAN_MARK_REMOVE);
                self.fanotify.mark(remove, NEVER_ASKED, &whole, Some(".")) == Err(Errno::ENOENT)
            }
            Err(error) => error.kind() == ErrorKind::NotFound,
        }
    }
}

// The kernel refuses a mark on a subvolume, but not on the top of the volume that holds it.
fn whole_disk(folder: OwnedFd) -> io::Result<OwnedFd> {
    match fstatfs(&folder)?.f_type {
        BTRFS => top_of(&folder),
        _ => Ok(folder),
    }
}

fn on_the_disk(action: MarkFlags) -> MarkFlags {
    action | MarkFlags::FAN_MARK_FILESYSTEM
}

pub(super) struct Marked {
    mark: Arc<Mark>,
    exclusions: Vec<PathBuf>,
    ending: Ending,
    buffer: Vec<u8>,
    gathers: bool,
}

// Read again for each batch: held for longer, the disk could not be unmounted.
struct Ground {
    folder: OwnedFd,
    real: PathBuf,
}

impl Marked {
    pub(super) fn new(mark: Arc<Mark>, limits: &WatchLimits, ending: Ending) -> Self {
        Self {
            mark,
            // The roots nested in it stay: an unmount can uncover folders of this disk there.
            exclusions: limits.configured_exclusions(),
            ending,
            buffer: vec![0; BUFFER],
            gathers: true,
        }
    }

    fn ground(&self) -> Result<Ground> {
        let held = HeldRoot::hold(&self.mark.root)?;
        ensure!(
            held.identity()? == self.mark.identity,
            "another folder has taken its place"
        );
        let folder = held.open_folder(&self.mark.root)?;
        let real = path_of(&folder)?;
        Ok(Ground { folder, real })
    }

    fn read(&mut self) -> Result<usize> {
        if self.gathers {
            std::thread::sleep(GATHERING);
        }
        let length = match rustix::io::read(&self.mark.fanotify, &mut self.buffer) {
            Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => 0,
            read => read.context("read fanotify")?,
        };
        self.gathers = length < BUFFER / 2;
        Ok(length)
    }

    fn open(&self, disk: &OwnedFd, handle: &[u8]) -> Result<OwnedFd, Errno> {
        let asked = Instant::now();
        loop {
            match open_by_handle(disk, handle) {
                // The number of a removed folder is on its way to a new one.
                Err(Errno::ENOMEM) if asked.elapsed() < PATIENCE && !self.ending.asked() => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                opened => return opened,
            }
        }
    }

    fn place(&self, ground: &Ground, handle: &[u8]) -> Result<Option<PathBuf>> {
        let folder = match self.open(&ground.folder, handle) {
            // It was removed, which its own parent tells.
            Err(Errno::ESTALE) => return Ok(None),
            folder => folder.context("open a folder that changed")?,
        };
        let real = match path_of(&folder) {
            // No path leads that deep, so the scan does not go there either.
            Err(error) if error.raw_os_error() == Some(libc::ENAMETOOLONG) => return Ok(None),
            real => real?,
        };
        let found = fstat(&folder)?;
        let is_root = (found.st_dev, found.st_ino) == self.mark.identity;
        Ok(place_below(&self.mark.root, &ground.real, &real, is_root))
    }

    fn take(&self, told: &Told<'_>, folder: &Path, changed: &mut Changed) {
        let mut add = |path: PathBuf, whole: bool| {
            if !is_excluded(&path, &self.exclusions) {
                let to = match whole {
                    true => &mut changed.paths,
                    false => &mut changed.folders,
                };
                to.insert(path);
            }
        };
        if told.name == b"." {
            add(folder.to_path_buf(), false);
            return;
        }
        if told.mask.intersects(NAMED) {
            add(folder.to_path_buf(), false);
        }
        let name = native::text(OsStr::from_bytes(told.name));
        add(folder.join(&*name), true);
    }
}

impl Source for Marked {
    fn ending(&self) -> &Ending {
        &self.ending
    }

    fn events(&self) -> BorrowedFd<'_> {
        self.mark.fanotify.as_fd()
    }

    fn take_batch(&mut self, changed: &mut Changed) -> Result<Report> {
        let length = self.read()?;
        if length == 0 {
            return Ok(Report::Fine);
        }
        let ground = self.ground()?;
        let mut places = HashMap::new();
        let mut report = Report::Fine;
        for told in told(&self.buffer[..length])? {
            if told.mask.contains(MaskFlags::FAN_Q_OVERFLOW) {
                report = Report::Missed;
                continue;
            }
            let place = match places.get(told.handle) {
                Some(place) => place,
                None => {
                    let place = self.place(&ground, told.handle)?;
                    &*places.entry(told.handle).or_insert(place)
                }
            };
            if let Some(folder) = place {
                self.take(&told, folder, changed);
            }
        }
        Ok(report)
    }
}

fn place_below(root: &Path, ground: &Path, real: &Path, is_root: bool) -> Option<PathBuf> {
    if is_root {
        return Some(root.to_path_buf());
    }
    // An empty rest is another folder of the volume, one that no path from this mount leads to.
    let below = real.strip_prefix(ground).ok()?;
    (!below.as_os_str().is_empty()).then(|| root.join(below))
}

#[derive(Debug, PartialEq)]
struct Told<'a> {
    mask: MaskFlags,
    handle: &'a [u8],
    name: &'a [u8],
}

fn told(mut bytes: &[u8]) -> Result<Vec<Told<'_>>> {
    let mut found = Vec::new();
    while !bytes.is_empty() {
        let Some((told, rest)) = first_told(bytes) else {
            bail!("the system reported changes in a form that Compass does not know");
        };
        found.push(told);
        bytes = rest;
    }
    Ok(found)
}

fn first_told(bytes: &[u8]) -> Option<(Told<'_>, &[u8])> {
    const HEADER: usize = size_of::<libc::fanotify_event_metadata>();
    let (event, rest) = bytes.split_at_checked(number(bytes, 0)?)?;
    let header = usize::from(u16::from_ne_bytes(taken(event, 6)?));
    if header < HEADER || *event.get(4)? != libc::FANOTIFY_METADATA_VERSION {
        return None;
    }
    let mask = MaskFlags::from_bits_retain(u64::from_ne_bytes(taken(event, 8)?));
    if mask.contains(MaskFlags::FAN_Q_OVERFLOW) {
        let (handle, name) = (&[][..], &[][..]);
        return Some((Told { mask, handle, name }, rest));
    }
    let mut infos = event.get(header..)?;
    loop {
        let length = usize::from(u16::from_ne_bytes(taken(infos, 2)?));
        let (info, others) = infos.split_at_checked(length.max(1))?;
        if info[0] == libc::FAN_EVENT_INFO_TYPE_DFID_NAME {
            let (handle, name) = folder_and_name(info)?;
            return Some((Told { mask, handle, name }, rest));
        }
        infos = others;
    }
}

fn folder_and_name(info: &[u8]) -> Option<(&[u8], &[u8])> {
    const HANDLE: usize = 12;
    let from_handle = info.get(HANDLE..)?;
    let length = HANDLE_HEADER + number(from_handle, 0)?;
    let (handle, name) = from_handle.split_at_checked(length)?;
    let end = name.iter().position(|byte| *byte == 0)?;
    Some((handle, &name[..end]))
}

#[cfg(test)]
mod tests;
