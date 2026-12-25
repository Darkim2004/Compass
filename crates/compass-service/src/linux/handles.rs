use compass_core::native;
use nix::errno::Errno;
use nix::libc;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;

pub(super) const HANDLE_HEADER: usize = 8;

#[repr(C, align(8))]
struct Handle([u8; HANDLE_HEADER + libc::MAX_HANDLE_SZ as usize]);

// `handle` starts with its header: the length of the rest, then its type.
pub(super) fn open_by_handle(disk: &OwnedFd, handle: &[u8]) -> Result<OwnedFd, Errno> {
    let length = number(handle, 0).map(|length| HANDLE_HEADER + length);
    if length != Some(handle.len()) {
        return Err(Errno::EINVAL);
    }
    let mut copy = Handle([0; _]);
    let room = copy.0.get_mut(..handle.len()).ok_or(Errno::EINVAL)?;
    room.copy_from_slice(handle);
    let flags = libc::O_PATH | libc::O_CLOEXEC;
    // SAFETY: `copy` is aligned for a file_handle, and the length in its header, which the kernel
    // reads up to, was just checked to be that of the bytes copied.
    let opened = Errno::result(unsafe {
        libc::open_by_handle_at(disk.as_raw_fd(), copy.0.as_mut_ptr().cast(), flags)
    })?;
    // SAFETY: the call has just opened it, for nobody else.
    Ok(unsafe { OwnedFd::from_raw_fd(opened) })
}

pub(super) fn path_of(folder: &OwnedFd) -> io::Result<PathBuf> {
    let path = std::fs::read_link(format!("/proc/self/fd/{}", folder.as_raw_fd()))?;
    Ok(native::text_path(&path))
}

pub(super) fn taken<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at + N)?.try_into().ok()
}

pub(super) fn number(bytes: &[u8], at: usize) -> Option<usize> {
    usize::try_from(u32::from_ne_bytes(taken(bytes, at)?)).ok()
}
