use super::{is_excluded, split_at, unreadable};
use super::{FileRef, ScanResult};
use compass_core::{native, Access, Entry};
use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{
    fgetxattr, fstat, lgetxattr, openat, openat2, statx, AtFlags, FileType, Mode, OFlags, RawDir,
    ResolveFlags, Statx, StatxFlags, StatxTimestamp, CWD,
};
use rustix::io::Errno;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

mod encryption;

use encryption::{encryption_of, has_encrypted_bit};
pub use encryption::{is_encrypted, is_locked, is_unlocked, ENCRYPTION_REQUESTS};

const LISTING_BUFFER: usize = 64 * 1024;
const ACL: &str = "system.posix_acl_access";
// More than an ACL that Compass reads can take.
const ACL_BUFFER: usize = 1024;
const LISTED: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC);
// Needs no permission on the folder itself.
const HELD: OFlags = OFlags::PATH.union(OFlags::DIRECTORY).union(OFlags::CLOEXEC);

pub struct HeldRoot {
    handle: OwnedFd,
    path: PathBuf,
}

impl HeldRoot {
    pub fn hold(path: &Path) -> io::Result<Self> {
        let root = Self {
            handle: openat(CWD, &*native::path(path), HELD, Mode::empty())?,
            path: path.to_path_buf(),
        };
        match root.open(path, HELD) {
            Ok(_) => Ok(root),
            Err(error) if !matches!(error, Errno::NOSYS | Errno::PERM) => Err(error.into()),
            Err(error) => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("the openat2 system call was refused ({error}); it needs Linux 5.6"),
            )),
        }
    }

    pub fn open_folder(&self, path: &Path) -> io::Result<OwnedFd> {
        Ok(self.open(path, LISTED)?)
    }

    pub fn identity(&self) -> io::Result<(u64, u64)> {
        let stat = fstat(&self.handle)?;
        Ok((stat.st_dev, stat.st_ino))
    }

    fn open(&self, path: &Path, flags: OFlags) -> Result<OwnedFd, Errno> {
        let below = path.strip_prefix(&self.path).map_err(|_| Errno::INVAL)?;
        let below = if below.as_os_str().is_empty() {
            Path::new(".")
        } else {
            below
        };
        openat2(
            &self.handle,
            &*native::path(below),
            flags,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        )
    }
}

fn is_no_folder(error: Errno) -> bool {
    matches!(error, Errno::LOOP | Errno::NOTDIR)
}

fn stat(folder: impl AsFd, name: impl rustix::path::Arg) -> Result<Statx, Errno> {
    statx(
        folder,
        name,
        AtFlags::SYMLINK_NOFOLLOW,
        StatxFlags::BASIC_STATS | StatxFlags::BTIME,
    )
}

fn stat_below(root: &HeldRoot, start: &Path) -> Result<Statx, Errno> {
    let (Some(parent), Some(name)) = (start.parent(), start.file_name()) else {
        return Err(Errno::INVAL);
    };
    stat(root.open(parent, HELD)?, &*native::path(Path::new(name)))
}

fn file_type(stat: &Statx) -> FileType {
    FileType::from_raw_mode(stat.stx_mode.into())
}

pub(super) fn attributes(mode: u32, name: &str) -> u32 {
    let kind = FileType::from_raw_mode(mode);
    let mut attributes = match kind {
        FileType::Directory => 0x10,
        FileType::Symlink => 0x400,
        _ => 0x20,
    };
    if mode & 0o222 == 0 {
        attributes |= 0x01;
    }
    if name.starts_with('.') {
        attributes |= 0x02;
    }
    attributes
}

fn seconds(time: &StatxTimestamp) -> i64 {
    // Toward the epoch, as `system_time_seconds` rounds.
    if time.tv_sec < 0 && time.tv_nsec > 0 {
        time.tv_sec + 1
    } else {
        time.tv_sec
    }
}

fn entry_from_stat(path: String, name: String, stat: &Statx) -> Entry {
    let is_dir = file_type(stat).is_dir();
    let has_created = stat.stx_mask & StatxFlags::BTIME.bits() != 0;
    Entry {
        attributes: attributes(stat.stx_mode.into(), &name),
        path,
        name,
        size: (!is_dir).then_some(stat.stx_size),
        created: has_created.then(|| seconds(&stat.stx_btime)),
        modified: Some(seconds(&stat.stx_mtime)),
        is_dir,
        access: Access::Unknown,
        inode: if is_dir { 0 } else { stat.stx_ino },
        linked: !is_dir && stat.stx_nlink > 1,
    }
}

// What is read of the folder that was opened goes together with its names, whatever was listed before.
fn as_opened(listed: Entry, handle: &OwnedFd) -> Entry {
    let flags = StatxFlags::BASIC_STATS | StatxFlags::BTIME;
    let Ok(found) = statx(handle, "", AtFlags::EMPTY_PATH, flags) else {
        return listed;
    };
    let mut buffer = [0; ACL_BUFFER];
    let read = fgetxattr(handle, ACL, &mut buffer[..]).map(|length| &buffer[..length]);
    let owner = (found.stx_uid, found.stx_gid);
    Entry {
        access: access_from(owner, found.stx_mode.into(), read),
        ..entry_from_stat(listed.path, listed.name, &found)
    }
}

pub fn access_of(path: &Path, metadata: &fs::Metadata) -> Access {
    if !metadata.is_dir() {
        return Access::Unknown;
    }
    let mut buffer = [0; ACL_BUFFER];
    let read = lgetxattr(&*native::path(path), ACL, &mut buffer[..]);
    let read = read.map(|length| &buffer[..length]);
    access_from((metadata.uid(), metadata.gid()), metadata.mode(), read)
}

fn access_from((user, group): (u32, u32), mode: u32, acl: Result<&[u8], Errno>) -> Access {
    match acl {
        Ok(acl) => Access::of_folder(user, group, mode, Some(acl)),
        Err(Errno::NODATA | Errno::OPNOTSUPP) => Access::of_folder(user, group, mode, None),
        Err(_) => Access::Unknown,
    }
}

fn join(folder: &str, name: &str) -> String {
    let mut path = String::with_capacity(folder.len() + 1 + name.len());
    path.push_str(folder);
    if !folder.ends_with('/') {
        path.push('/');
    }
    path.push_str(name);
    path
}

pub fn subfolders(
    folder: &Path,
    handle: &OwnedFd,
    exclusions: &[PathBuf],
    buffer: &mut [MaybeUninit<u8>],
) -> io::Result<Vec<PathBuf>> {
    let guarded = leads_to_one(folder, exclusions);
    let mut found = Vec::new();
    let mut listing = RawDir::new(handle, buffer);
    while let Some(listed) = listing.next() {
        let listed = match listed {
            Err(Errno::NOENT) => break,
            listed => listed?,
        };
        let bytes = listed.file_name().to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        if !matches!(listed.file_type(), FileType::Directory | FileType::Unknown) {
            continue;
        }
        let path = folder.join(&*native::text(OsStr::from_bytes(bytes)));
        if guarded && is_excluded(&path, exclusions) {
            continue;
        }
        let is_folder = listed.file_type() == FileType::Directory
            || stat(handle, listed.file_name()).is_ok_and(|found| file_type(&found).is_dir());
        if is_folder {
            found.push(path);
        }
    }
    Ok(found)
}

fn leads_to_one(folder: &Path, exclusions: &[PathBuf]) -> bool {
    exclusions
        .iter()
        .any(|excluded| excluded.starts_with(folder))
}

struct Walk<'a> {
    exclusions: &'a [PathBuf],
    cancel: &'a AtomicBool,
    result: &'a mut ScanResult,
    sink: &'a mut dyn FnMut(Entry, Option<FileRef>),
}

pub(super) fn walk_from(
    start: &Path,
    below: Option<&Path>,
    exclusions: &[PathBuf],
    cancel: &AtomicBool,
    result: &mut ScanResult,
    sink: &mut dyn FnMut(Entry, Option<FileRef>),
) -> bool {
    let mut walk = Walk {
        exclusions,
        cancel,
        result,
        sink,
    };
    if walk.cancelled() {
        return false;
    }
    match walk.open_start(start, below) {
        Some((root, start, handle)) => walk.tree(&root, start, handle),
        None => true,
    }
}

impl Walk<'_> {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn unscanned(&mut self, path: &Path, error: impl Into<io::Error>) {
        let error = error.into();
        self.result.warnings.push(unreadable(
            format!("cannot scan {}: {error}", path.display()),
            Some(path),
            Some(&error),
        ));
    }

    fn unopened<T>(&mut self, start: &Path, error: impl Into<io::Error>) -> Option<T> {
        self.unscanned(start, error);
        None
    }

    fn refused<T>(&mut self) -> Option<T> {
        self.result.start_refused = true;
        None
    }

    fn open_start(
        &mut self,
        start: &Path,
        below: Option<&Path>,
    ) -> Option<(HeldRoot, String, OwnedFd)> {
        let above = below.map(|root| HeldRoot::hold(&split_at(root, start).0));
        let above = match above.transpose() {
            Ok(above) => above,
            Err(error) => return self.unopened(start, error),
        };
        let found = match &above {
            Some(root) => stat_below(root, start),
            None => stat(CWD, &*native::path(start)),
        };
        let found = match found {
            Ok(found) => found,
            Err(error) if above.is_some() && is_no_folder(error) => return self.refused(),
            Err(error) => return self.unopened(start, error),
        };
        let kind = file_type(&found);
        let text = start.to_string_lossy().into_owned();
        let name = start.file_name().unwrap_or(start.as_os_str());
        let entry = entry_from_stat(text.clone(), name.to_string_lossy().into_owned(), &found);
        let followed = above.is_none() && kind.is_symlink();
        if !kind.is_dir() && !followed {
            (self.sink)(entry, None);
            return None;
        }
        let root = match above.map_or_else(|| HeldRoot::hold(start), Ok) {
            Ok(root) => root,
            Err(error) => {
                (self.sink)(entry, None);
                // A link to a file has nothing to list.
                if error.raw_os_error() != Some(Errno::NOTDIR.raw_os_error()) {
                    self.unscanned(start, error);
                }
                return None;
            }
        };
        match root.open(start, LISTED) {
            Ok(handle) => {
                // Nobody is told what is below a link: the folders that lead to its target are not read.
                let entry = match followed {
                    true => entry,
                    false => as_opened(entry, &handle),
                };
                (self.sink)(entry, None);
                let is_locked = self.found_locked(start, &handle);
                (!is_locked).then_some((root, text, handle))
            }
            Err(error) if below.is_some() && is_no_folder(error) => self.refused(),
            Err(error) => {
                (self.sink)(entry, None);
                self.unopened(start, error)
            }
        }
    }

    fn tree(&mut self, root: &HeldRoot, start: String, handle: OwnedFd) -> bool {
        let mut buffer = vec![MaybeUninit::<u8>::uninit(); LISTING_BUFFER];
        let mut pending = Vec::new();
        if !self.list(root, &start, &handle, &mut buffer, &mut pending) {
            return false;
        }
        while let Some(folder) = pending.pop() {
            if self.cancelled() {
                return false;
            }
            match root.open(Path::new(&folder.path), LISTED) {
                Ok(handle) => {
                    let folder = as_opened(folder, &handle);
                    let path = folder.path.clone();
                    (self.sink)(folder, None);
                    if !self.list(root, &path, &handle, &mut buffer, &mut pending) {
                        return false;
                    }
                }
                Err(Errno::NOENT) => {}
                Err(error) => {
                    if !is_no_folder(error) {
                        self.unscanned(Path::new(&folder.path), error);
                    }
                    (self.sink)(folder, None);
                }
            }
        }
        true
    }

    fn found_locked(&mut self, folder: &Path, handle: &OwnedFd) -> bool {
        let Some(found) = encryption_of(folder, handle) else {
            return false;
        };
        let is_locked = !found.unlocked;
        self.result.encrypted.push(found);
        is_locked
    }

    // Everything below an encrypted folder has its policy, so the topmost one tells for all.
    fn is_locked(&mut self, root: &HeldRoot, folder: &Path, found: &Statx) -> bool {
        has_encrypted_bit(found)
            && !self.is_in_an_encrypted_one(folder)
            && root
                .open(folder, LISTED)
                .is_ok_and(|handle| self.found_locked(folder, &handle))
    }

    fn is_in_an_encrypted_one(&self, folder: &Path) -> bool {
        let known = &self.result.encrypted;
        known.iter().any(|above| folder.starts_with(&above.path))
    }

    fn list(
        &mut self,
        root: &HeldRoot,
        folder: &str,
        handle: &OwnedFd,
        buffer: &mut [MaybeUninit<u8>],
        pending: &mut Vec<Entry>,
    ) -> bool {
        let folder_path = Path::new(folder);
        let guarded = leads_to_one(folder_path, self.exclusions);
        let queued = pending.len();
        let mut listing = RawDir::new(handle, buffer);
        while let Some(listed) = listing.next() {
            if self.cancelled() {
                return false;
            }
            let listed = match listed {
                Ok(listed) => listed,
                // The folder was removed after it was opened.
                Err(Errno::NOENT) => break,
                Err(error) => {
                    self.unscanned(folder_path, error);
                    break;
                }
            };
            let bytes = listed.file_name().to_bytes();
            if bytes == b"." || bytes == b".." {
                continue;
            }
            let name = native::text(OsStr::from_bytes(bytes));
            let path = join(folder, &name);
            // Before anything touches the entry: it may be a mount that no longer answers.
            if guarded && is_excluded(Path::new(&path), self.exclusions) {
                continue;
            }
            let found = match stat(handle, listed.file_name()) {
                Ok(found) => found,
                Err(Errno::NOENT) => continue,
                Err(error) => {
                    self.unscanned(Path::new(&path), error);
                    continue;
                }
            };
            let is_dir = file_type(&found).is_dir();
            let is_entered = is_dir && !self.is_locked(root, Path::new(&path), &found);
            let entry = entry_from_stat(path, name.into_owned(), &found);
            if is_entered {
                pending.push(entry);
            } else {
                (self.sink)(entry, None);
            }
        }
        // Popped from the end, so reversed to keep listing order.
        pending[queued..].reverse();
        true
    }
}

#[cfg(test)]
mod tests;
