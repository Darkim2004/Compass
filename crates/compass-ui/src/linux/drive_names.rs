use crate::index_status::DriveName;
use compass_core::native;
use compass_service::Bounded;
use gio::UnixMountEntry;
use rustix::fs::{openat2, Mode, OFlags, ResolveFlags, CWD};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

const UDEV_RECORDS: &str = "/run/udev/data";
const LABEL: &str = "E:ID_FS_LABEL_ENC=";
const KIND: &str = "E:ID_FS_TYPE=";
const KIND_OF_ANY_FUSE_DISK: &str = "fuseblk";

static LOOK: Bounded = Bounded::new("compass-drive-names", Duration::from_secs(1));

struct Mount {
    point: PathBuf,
    kind: String,
    label: Option<String>,
    is_on_a_disk: bool,
}

pub fn ask(paths: Vec<String>) -> Vec<DriveName> {
    let (table, _) = UnixMountEntry::mounts();
    let mounts: Vec<Mount> = table.iter().map(Mount::read).collect();
    let is_plain = |folder: PathBuf| LOOK.ask(move || is_plain(&folder));
    paths
        .into_iter()
        .filter_map(|path| drive_name(path, &mounts, is_plain))
        .collect()
}

fn drive_name(
    path: String,
    mounts: &[Mount],
    is_plain: impl Fn(PathBuf) -> bool,
) -> Option<DriveName> {
    let folder = native::path(Path::new(&path)).into_owned();
    let mount = nearest(mounts, &folder)?;
    let is_its_point = mount.point == folder;
    if !is_its_point && !(mount.is_on_a_disk && is_plain(folder)) {
        return None;
    }
    Some(DriveName {
        path,
        label: mount.label.clone().filter(|_| is_its_point),
        file_system: Some(mount.kind.clone()),
    })
}

fn nearest<'a>(mounts: &'a [Mount], folder: &Path) -> Option<&'a Mount> {
    folder.ancestors().find_map(|above| {
        // The last one at a point covers the others, as a disk does its automount.
        mounts.iter().rev().find(|mount| mount.point == above)
    })
}

fn is_plain(folder: &Path) -> bool {
    let flags = OFlags::PATH | OFlags::CLOEXEC;
    openat2(CWD, folder, flags, Mode::empty(), ResolveFlags::NO_SYMLINKS).is_ok()
}

impl Mount {
    fn read(entry: &UnixMountEntry) -> Self {
        let disk = disk(&entry.device_path());
        let record = disk.and_then(udev_record).unwrap_or_default();
        Self {
            point: entry.unix_mount_get_mount_path(),
            kind: kind(&entry.fs_type(), &record),
            label: label(&record),
            is_on_a_disk: disk.is_some(),
        }
    }
}

fn disk(source: &Path) -> Option<u64> {
    let node = std::fs::metadata(source.starts_with("/dev").then_some(source)?).ok()?;
    node.file_type().is_block_device().then(|| node.rdev())
}

fn udev_record(disk: u64) -> Option<String> {
    let name = format!("b{}:{}", libc::major(disk), libc::minor(disk));
    std::fs::read_to_string(Path::new(UDEV_RECORDS).join(name)).ok()
}

fn kind(mounted: &str, record: &str) -> String {
    let on_the_disk = (mounted == KIND_OF_ANY_FUSE_DISK).then(|| value(record, KIND));
    on_the_disk.flatten().unwrap_or(mounted).to_owned()
}

fn label(record: &str) -> Option<String> {
    let label = unescaped(value(record, LABEL)?).trim().to_owned();
    (!label.is_empty()).then_some(label)
}

fn value<'a>(record: &'a str, key: &str) -> Option<&'a str> {
    record.lines().find_map(|line| line.strip_prefix(key))
}

fn unescaped(text: &str) -> String {
    let mut parts = text.split(r"\x");
    let mut bytes = parts.next().unwrap_or_default().as_bytes().to_vec();
    for part in parts {
        let (digits, rest) = part.split_at_checked(2).unwrap_or((part, ""));
        bytes.extend(u8::from_str_radix(digits, 16));
        bytes.extend(rest.as_bytes());
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests;
