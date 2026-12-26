use super::{HeldRoot, LISTED};
use crate::verbatim;
use crate::walk::{EncryptedFolder, FolderKey};
use rustix::fd::{AsFd, OwnedFd};
use rustix::fs::{openat, statx, AtFlags, Mode, OFlags, Statx, StatxAttributes, StatxFlags, CWD};
use rustix::io::Errno;
use rustix::ioctl::{ioctl, opcode, Opcode, Updater};
use std::path::Path;

const VERSION_2: u8 = 2;
const IDENTIFIER: u32 = 2;
const PRESENT: u32 = 2;

#[repr(C)]
#[derive(Default)]
struct Policy {
    size: u64,
    version: u8,
    options: [u8; 7],
    key: [u8; 16],
}

#[repr(C)]
#[derive(Default)]
struct KeyStatus {
    kind: u32,
    reserved: u32,
    key: [u8; 16],
    rest_of_key: [u8; 16],
    reserved_too: [u32; 6],
    status: u32,
    unused: [u32; 15],
}

// Its number counts the size and the version only, not all that is passed.
const GET_POLICY: Opcode = opcode::read_write::<[u8; 9]>(b'f', 22);
const GET_KEY_STATUS: Opcode = opcode::read_write::<KeyStatus>(b'f', 26);
pub const ENCRYPTION_REQUESTS: [Opcode; 2] = [GET_POLICY, GET_KEY_STATUS];

// None too for a version 1 policy: its key can be where nobody but its account can ask for it.
fn key_of(folder: &OwnedFd) -> Option<FolderKey> {
    let mut policy = Policy {
        size: 24,
        ..Policy::default()
    };
    // SAFETY: `Policy` is laid out as fscrypt_get_policy_ex_arg, whose size field gives the 24
    // bytes that the kernel may write after it, and any bytes are valid in it.
    unsafe { ioctl(folder, Updater::<GET_POLICY, Policy>::new(&mut policy)) }.ok()?;
    (policy.version == VERSION_2).then_some(FolderKey(policy.key))
}

fn has_key(disk: impl AsFd, key: &FolderKey) -> Result<bool, Errno> {
    let mut asked = KeyStatus {
        kind: IDENTIFIER,
        key: key.0,
        ..KeyStatus::default()
    };
    // SAFETY: `KeyStatus` is laid out as fscrypt_get_key_status_arg, 128 bytes that the kernel
    // reads and writes, and any bytes are valid in it.
    unsafe { ioctl(disk, Updater::<GET_KEY_STATUS, KeyStatus>::new(&mut asked)) }?;
    // Partly removed, some folders list encoded names already.
    Ok(asked.status == PRESENT)
}

pub(super) fn encryption_of(path: &Path, folder: &OwnedFd) -> Option<EncryptedFolder> {
    let key = key_of(folder)?;
    let unlocked = has_key(folder, &key).ok()?;
    Some(EncryptedFolder {
        path: path.to_path_buf(),
        key,
        unlocked,
    })
}

pub(super) fn has_encrypted_bit(found: &Statx) -> bool {
    found.stx_attributes.contains(StatxAttributes::ENCRYPTED)
}

pub fn is_locked(folder: &OwnedFd) -> bool {
    encryption_of(Path::new(""), folder).is_some_and(|found| !found.unlocked)
}

pub fn is_encrypted(folder: &Path) -> bool {
    let path = verbatim(folder);
    statx(CWD, &*path, AtFlags::SYMLINK_NOFOLLOW, StatxFlags::empty())
        .is_ok_and(|found| has_encrypted_bit(&found))
        && openat(CWD, &*path, LISTED | OFlags::NOFOLLOW, Mode::empty())
            .is_ok_and(|folder| key_of(&folder).is_some())
}

pub fn is_unlocked(root: &Path, key: &FolderKey) -> Option<bool> {
    let root = HeldRoot::hold(root).ok()?;
    has_key(root.open(&root.path, LISTED).ok()?, key).ok()
}

#[cfg(test)]
mod tests;
