use super::btrfs::snapshots_below;
use super::disks::{has_own_disk, is_own_disk};
use anyhow::{Context, Result};
use compass_core::native;
use compass_windows::verbatim;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

const MOUNT_TABLE: &str = "/proc/self/mountinfo";
const RUNTIME: &str = "/run";
const MOUNTED_BY_THE_DESKTOP: &str = "/run/media";
const WHOLE_DISK_OF_AN_IMAGE: &str = "/sysroot";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Mount {
    id: u32,
    parent: u32,
    pub(super) device: (u32, u32),
    folder: PathBuf,
    pub(super) point: PathBuf,
    pub(super) kind: OsString,
    pub(super) source: PathBuf,
}

#[derive(Default)]
pub(crate) struct Mounts(Vec<Mount>);

pub(crate) fn left_out_below(root: &Path) -> Result<Vec<PathBuf>> {
    let real = match std::fs::canonicalize(verbatim(root)) {
        // The walk says what is wrong with a root that is not there.
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        real => native::text_path(&real.with_context(|| format!("resolve {}", root.display()))?),
    };
    let mounts = Mounts::now().with_context(|| {
        format!(
            "cannot tell which file systems are mounted below {}",
            root.display()
        )
    })?;
    let mut left_out = mounts.below(&real, root);
    left_out.extend(snapshots_below(root)?);
    Ok(left_out)
}

impl Mounts {
    pub(crate) fn now() -> Result<Self> {
        let table = std::fs::read(MOUNT_TABLE).with_context(|| format!("read {MOUNT_TABLE}"))?;
        Ok(Self::parse(&table))
    }

    pub(crate) fn parse(table: &[u8]) -> Self {
        let lines = table.split(|byte| *byte == b'\n');
        Self(lines.filter_map(Mount::parse).collect())
    }

    fn below(&self, real: &Path, root: &Path) -> Vec<PathBuf> {
        self.0
            .iter()
            .filter(|mount| !self.is_in_its_own_place(mount))
            .filter_map(|mount| mount.point.strip_prefix(real).ok())
            .filter(|rest| !rest.as_os_str().is_empty())
            .map(|rest| root.join(rest))
            .collect()
    }

    // As systemd mounts /home in a service that may not write to it.
    fn is_in_its_own_place(&self, mount: &Mount) -> bool {
        self.0.iter().any(|around| {
            around.id == mount.parent
                && around.device == mount.device
                && mount
                    .point
                    .strip_prefix(&around.point)
                    .is_ok_and(|rest| mount.folder == around.folder.join(rest))
        })
    }

    pub(crate) fn disks(&self) -> Vec<PathBuf> {
        // Where they cannot be listed, the scan of that disk says so.
        self.disks_among(is_own_disk, |disk| {
            snapshots_below(&disk.point).unwrap_or_default()
        })
    }

    pub(crate) fn still_there(&self, disks: &[PathBuf]) -> Vec<PathBuf> {
        self.still_there_among(disks, has_own_disk)
    }

    fn still_there_among(
        &self,
        disks: &[PathBuf],
        is_there: impl Fn(&Mount) -> bool,
    ) -> Vec<PathBuf> {
        let holds = |disk: &&PathBuf| {
            self.at(disk).is_some_and(|mount| {
                mount.point == **disk && (mount.point == Path::new("/") || is_there(mount))
            })
        };
        disks.iter().filter(holds).cloned().collect()
    }

    fn disks_among(
        &self,
        is_disk: impl Fn(&Mount) -> bool,
        snapshots: impl Fn(&Mount) -> Vec<PathBuf>,
    ) -> Vec<PathBuf> {
        let is_root = |mount: &Mount| mount.point == Path::new("/");
        let mut candidates: Vec<&Mount> = self
            .0
            .iter()
            .filter(|mount| is_root(mount) || may_be_indexed(&mount.point))
            .filter(|mount| self.at(&mount.point).is_some_and(|seen| seen == *mount))
            .filter(|mount| is_root(mount) || is_disk(mount))
            .collect();
        candidates.sort_by_key(|mount| (!is_root(mount), mount.folder.components().count()));
        let mut kept: Vec<&Mount> = Vec::new();
        for mount in candidates {
            let is_shown =
                |kept: &&Mount| kept.shares_with(mount) && !kept.leaves_out(mount, &snapshots);
            if !kept.iter().any(is_shown) {
                kept.push(mount);
            }
        }
        kept.into_iter().map(|mount| mount.point.clone()).collect()
    }

    // The mount the kernel finds at a path, which may be covered by another, there or above.
    fn at(&self, path: &Path) -> Option<&Mount> {
        let is_first = |mount: &Mount| {
            mount.point == Path::new("/") && !self.0.iter().any(|other| other.id == mount.parent)
        };
        let mut found = self.0.iter().find(|mount| is_first(mount))?;
        let mut above: Vec<&Path> = path.ancestors().collect();
        above.reverse();
        for folder in above {
            while let Some(over) = self
                .0
                .iter()
                .find(|mount| mount.parent == found.id && mount.point == folder)
            {
                found = over;
            }
        }
        Some(found)
    }

    pub(crate) fn changed_since(&self, before: &Self) -> Vec<PathBuf> {
        let (now, before) = (self.places(), before.places());
        let points = now
            .symmetric_difference(&before)
            .map(|(point, ..)| point.to_path_buf());
        points.collect::<BTreeSet<PathBuf>>().into_iter().collect()
    }

    fn places(&self) -> BTreeSet<(&Path, (u32, u32), &Path)> {
        self.0
            .iter()
            .map(|mount| (mount.point.as_path(), mount.device, mount.folder.as_path()))
            .collect()
    }
}

impl Mount {
    fn parse(line: &[u8]) -> Option<Self> {
        let fields: Vec<&[u8]> = line.split(|byte| *byte == b' ').collect();
        let optional_end = fields.iter().position(|field| *field == b"-")?;
        let text = |at: usize| std::str::from_utf8(fields.get(at)?).ok();
        let (major, minor) = text(2)?.split_once(':')?;
        Some(Self {
            id: text(0)?.parse().ok()?,
            parent: text(1)?.parse().ok()?,
            device: (major.parse().ok()?, minor.parse().ok()?),
            folder: unescaped(fields.get(3)?),
            point: unescaped(fields.get(4)?),
            kind: unescaped(fields.get(optional_end + 1)?).into(),
            source: unescaped(fields.get(optional_end + 2)?),
        })
    }

    fn shares_with(&self, other: &Self) -> bool {
        self.device == other.device
            && (self.folder.starts_with(&other.folder) || other.folder.starts_with(&self.folder))
    }

    fn leaves_out(&self, other: &Self, snapshots: impl Fn(&Self) -> Vec<PathBuf>) -> bool {
        let Ok(rest) = other.folder.strip_prefix(&self.folder) else {
            return false;
        };
        let place = self.point.join(rest);
        self.kind == "btrfs"
            && snapshots(self)
                .iter()
                .any(|left_out| place.starts_with(left_out))
    }
}

fn may_be_indexed(point: &Path) -> bool {
    point != Path::new(WHOLE_DISK_OF_AN_IMAGE)
        && (!point.starts_with(RUNTIME) || point.starts_with(MOUNTED_BY_THE_DESKTOP))
}

fn unescaped(field: &[u8]) -> PathBuf {
    let mut path = Vec::with_capacity(field.len());
    let mut rest = field;
    while let Some((&byte, after)) = rest.split_first() {
        let escaped = (byte == b'\\').then(|| after.get(..3).and_then(octal));
        match escaped.flatten() {
            Some(value) => {
                path.push(value);
                rest = &after[3..];
            }
            None => {
                path.push(byte);
                rest = after;
            }
        }
    }
    PathBuf::from(native::text(&OsString::from_vec(path)).into_owned())
}

fn octal(digits: &[u8]) -> Option<u8> {
    let digits = std::str::from_utf8(digits).ok()?;
    u8::from_str_radix(digits, 8).ok()
}

#[cfg(test)]
mod tests;
