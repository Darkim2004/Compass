use super::handles::{number, open_by_handle, path_of, taken};
use anyhow::{Context, Result};
use compass_windows::verbatim;
use rustix::fs::{open, statfs, Mode, OFlags};
use rustix::io::Errno;
use rustix::ioctl::{ioctl, opcode, Opcode, Updater};
use std::io::{self, ErrorKind};
use std::ops::RangeInclusive;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

pub(super) const BTRFS: i64 = 0x9123_683E;

const TREE_OF_ROOTS: u64 = 1;
const TOP: u64 = 5;
const SUBVOLUMES: RangeInclusive<u64> = 256..=u64::MAX - 255;
const OWN_FOLDER: u64 = 256;
const INODE_ITEM: u32 = 1;
const ROOT_ITEM: u32 = 132;
const HANDLE_WITHOUT_PARENT: i32 = 0x4D;

const ITEM_HEADER: usize = 32;
const FOUND: usize = 4096 - 104;

#[repr(C)]
struct Search {
    tree: u64,
    numbers: [u64; 2],
    offsets: [u64; 2],
    transactions: [u64; 2],
    kinds: [u32; 2],
    items: u32,
    unused: [u32; 9],
    found: [u8; FOUND],
}

pub(super) const TREE_SEARCH: Opcode = opcode::read_write::<Search>(0x94, 17);

#[derive(Debug, PartialEq)]
struct Item<'a> {
    number: u64,
    offset: u64,
    kind: u32,
    data: &'a [u8],
}

// The volume's own top, which is seldom mounted.
pub(super) fn top_of(folder: &OwnedFd) -> io::Result<OwnedFd> {
    open_subvolume(folder, TOP)
}

pub(super) fn snapshots_below(root: &Path) -> Result<Vec<PathBuf>> {
    let found = statfs(verbatim(root))
        .map_err(io::Error::from)
        .and_then(|disk| {
            if disk.f_type == BTRFS {
                list_snapshots(root)
            } else {
                Ok(Vec::new())
            }
        });
    match found {
        // It takes CAP_SYS_ADMIN to list them, and a file has none.
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::PermissionDenied | ErrorKind::NotADirectory
            ) =>
        {
            Ok(Vec::new())
        }
        found => {
            found.with_context(|| format!("cannot list the snapshots below {}", root.display()))
        }
    }
}

fn list_snapshots(root: &Path) -> io::Result<Vec<PathBuf>> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let folder = open(verbatim(root), flags, Mode::empty())?;
    let real = path_of(&folder)?;
    let mut below = Vec::new();
    for snapshot in snapshots(&folder)? {
        let path = match open_subvolume(&folder, snapshot).and_then(|opened| path_of(&opened)) {
            Ok(path) => path,
            Err(error) if is_out_of_reach(&error) => continue,
            Err(error) => return Err(error),
        };
        match path.strip_prefix(&real) {
            Ok(rest) if !rest.as_os_str().is_empty() => below.push(root.join(rest)),
            _ => {}
        }
    }
    Ok(below)
}

// A deleted one is listed for as long as something in it is open. A damaged one is left to the walk.
fn is_out_of_reach(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::NotFound | ErrorKind::StaleNetworkFileHandle | ErrorKind::InvalidFilename
    ) || matches!(Errno::from_io_error(error), Some(Errno::IO | Errno::UCLEAN))
}

fn snapshots(volume: &OwnedFd) -> io::Result<Vec<u64>> {
    let mut snapshots = Vec::new();
    let mut numbers = SUBVOLUMES;
    loop {
        let mut search = Search::of(TREE_OF_ROOTS, numbers.clone(), ROOT_ITEM);
        let items = search.run(volume)?;
        let Some(last) = items.last() else {
            return Ok(snapshots);
        };
        // Other items share the numbers and come between: the next one may be the root sought.
        let next = last.number + u64::from(last.kind >= ROOT_ITEM);
        snapshots.extend(
            items
                .iter()
                .filter(|item| item.is_snapshot())
                .map(|item| item.number),
        );
        numbers = next..=*SUBVOLUMES.end();
    }
}

fn open_subvolume(volume: &OwnedFd, tree: u64) -> io::Result<OwnedFd> {
    let mut search = Search::of(tree, OWN_FOLDER..=OWN_FOLDER, INODE_ITEM);
    let items = search.run(volume)?;
    let folder = items.first().ok_or(ErrorKind::NotFound)?;
    let generation = taken(folder.data, 0).ok_or(ErrorKind::InvalidData)?;
    Ok(open_by_handle(
        volume,
        &handle(tree, u32::from_le_bytes(generation)),
    )?)
}

fn handle(tree: u64, generation: u32) -> Vec<u8> {
    let mut handle = 20u32.to_ne_bytes().to_vec();
    handle.extend(HANDLE_WITHOUT_PARENT.to_ne_bytes());
    handle.extend(OWN_FOLDER.to_ne_bytes());
    handle.extend(tree.to_ne_bytes());
    handle.extend(generation.to_ne_bytes());
    handle
}

impl Search {
    fn of(tree: u64, numbers: RangeInclusive<u64>, kind: u32) -> Self {
        Self {
            tree,
            numbers: [*numbers.start(), *numbers.end()],
            offsets: [0, u64::MAX],
            transactions: [0, u64::MAX],
            kinds: [kind, kind],
            items: 4096,
            unused: [0; 9],
            found: [0; FOUND],
        }
    }

    fn run(&mut self, volume: &OwnedFd) -> io::Result<Vec<Item<'_>>> {
        // SAFETY: `Search` is laid out as btrfs_ioctl_search_args, 4,096 bytes that the kernel
        // reads and writes, and any bytes are valid in it.
        unsafe { ioctl(volume, Updater::<TREE_SEARCH, Self>::new(self)) }?;
        parse(&self.found, self.items).ok_or_else(|| ErrorKind::InvalidData.into())
    }
}

fn parse(mut bytes: &[u8], count: u32) -> Option<Vec<Item<'_>>> {
    let mut items = Vec::new();
    for _ in 0..count {
        let (header, rest) = bytes.split_at_checked(ITEM_HEADER)?;
        let (data, rest) = rest.split_at_checked(number(header, 28)?)?;
        items.push(Item {
            number: u64::from_ne_bytes(taken(header, 8)?),
            offset: u64::from_ne_bytes(taken(header, 16)?),
            kind: u32::from_ne_bytes(taken(header, 24)?),
            data,
        });
        bytes = rest;
    }
    Some(items)
}

impl Item<'_> {
    // The transaction that made it. Its parent's UUID would miss those of a volume older than UUIDs.
    fn is_snapshot(&self) -> bool {
        self.kind == ROOT_ITEM && self.offset != 0
    }
}

#[cfg(test)]
mod tests;
