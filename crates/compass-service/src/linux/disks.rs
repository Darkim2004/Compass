use super::mounts::Mount;
use compass_windows::verbatim;
use rustix::fs::{major, minor, stat, FileType};
use std::path::{Path, PathBuf};

const BLOCK_DEVICES: &str = "/sys/dev/block";
const LOOP: u32 = 7;

// It has no block device of its own to look at.
const WITHOUT_A_DEVICE: &str = "zfs";

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    Gone,
    Inside,
    Removable,
}

pub(super) fn is_own_disk(mount: &Mount) -> bool {
    has_own_disk(mount) && (mount.kind == WITHOUT_A_DEVICE || verbatim(&mount.point).is_dir())
}

pub(super) fn has_own_disk(mount: &Mount) -> bool {
    mount.kind == WITHOUT_A_DEVICE
        || block_device(mount.device, &mount.source).is_some_and(|device| !comes_and_goes(device))
}

fn block_device(number: (u32, u32), source: &Path) -> Option<(u32, u32)> {
    if number.0 != 0 {
        return Some(number);
    }
    // btrfs shows a number of its own in place of the disk's.
    let found = stat(verbatim(source.starts_with("/dev").then_some(source)?)).ok()?;
    FileType::from_raw_mode(found.st_mode)
        .is_block_device()
        .then(|| (major(found.st_rdev), minor(found.st_rdev)))
}

fn comes_and_goes((major, minor): (u32, u32)) -> bool {
    major == LOOP || is_removable(&Path::new(BLOCK_DEVICES).join(format!("{major}:{minor}")))
}

fn is_removable(block: &Path) -> bool {
    place(block) != Place::Inside
}

fn place(block: &Path) -> Place {
    // Pulled out without being unmounted, it is still in the mount table.
    let Ok(block) = std::fs::canonicalize(block) else {
        return Place::Gone;
    };
    if let (true, Some(disk)) = (block.join("partition").exists(), block.parent()) {
        return place(disk);
    }
    let below: Vec<PathBuf> = std::fs::read_dir(block.join("slaves"))
        .map(|slaves| slaves.flatten().map(|slave| slave.path()).collect())
        .unwrap_or_default();
    // A mirror goes on without one of its disks.
    if let Some(most) = below.iter().map(|slave| place(slave)).max() {
        return most;
    }
    let says = |file: &str, value: &str| {
        std::fs::read_to_string(block.join(file)).is_ok_and(|text| text.trim() == value)
    };
    let on_usb = block.components().any(|part| {
        let part = part.as_os_str().to_string_lossy();
        part.strip_prefix("usb")
            .is_some_and(|bus| bus.parse::<u32>().is_ok())
    });
    match on_usb || says("removable", "1") || says("device/type", "SD") {
        true => Place::Removable,
        false => Place::Inside,
    }
}

#[cfg(test)]
mod tests;
