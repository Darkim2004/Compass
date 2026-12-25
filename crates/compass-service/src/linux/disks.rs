use super::mounts::Mount;
use compass_windows::verbatim;
use rustix::fs::{major, minor, stat, FileType};
use std::path::{Path, PathBuf};

const BLOCK_DEVICES: &str = "/sys/dev/block";
const LOOP: u32 = 7;

pub(super) fn is_own_disk(mount: &Mount) -> bool {
    // It has no block device of its own to look at.
    if mount.kind == "zfs" {
        return true;
    }
    let Some(device) = block_device(mount.device, &mount.source) else {
        return false;
    };
    !comes_and_goes(device) && verbatim(&mount.point).is_dir()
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
    // Pulled out without being unmounted, it is still in the mount table.
    let Ok(block) = std::fs::canonicalize(block) else {
        return true;
    };
    let below: Vec<PathBuf> = std::fs::read_dir(block.join("slaves"))
        .map(|slaves| slaves.flatten().map(|slave| slave.path()).collect())
        .unwrap_or_default();
    if !below.is_empty() {
        return below.iter().any(|slave| is_removable(slave));
    }
    let disk = match block.join("partition").exists() {
        true => block.parent().unwrap_or(&block),
        false => &block,
    };
    let says = |file: &str, value: &str| {
        std::fs::read_to_string(disk.join(file)).is_ok_and(|text| text.trim() == value)
    };
    let on_usb = block.components().any(|part| {
        let part = part.as_os_str().to_string_lossy();
        part.strip_prefix("usb")
            .is_some_and(|bus| bus.parse::<u32>().is_ok())
    });
    on_usb || says("removable", "1") || says("device/type", "SD")
}

#[cfg(test)]
mod tests;
