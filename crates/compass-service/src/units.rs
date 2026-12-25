use super::parked::is_drive_key;
use super::scope::{identity, path_eq, path_is_under, Scope};
use crate::platform::left_out_below;
use anyhow::Result;
use compass_windows::{verbatim, volume_root};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Unit {
    pub(super) key: String,
    pub(super) volume: PathBuf,
    pub(super) roots: Vec<PathBuf>,
}

impl Unit {
    pub(super) fn contains(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| path_is_under(path, root))
    }

    pub(super) fn is_drive(&self) -> bool {
        is_drive_key(&self.key)
    }

    pub(super) fn is_on(&self, drive: &Path) -> bool {
        volume_root(&self.volume).is_ok_and(|letter| path_eq(&letter, drive))
    }
}

pub(super) struct UnitScope<'a> {
    unit: &'a Unit,
    exclusions: Vec<PathBuf>,
    cancel: &'a AtomicBool,
}

impl<'a> UnitScope<'a> {
    pub(super) fn of(unit: &'a Unit, units: &[Unit], whole: &Scope<'a>) -> Self {
        Self {
            unit,
            exclusions: own_exclusions(unit, units, whole.exclusions),
            cancel: whole.cancel,
        }
    }

    pub(super) fn as_mounted(unit: &'a Unit, units: &[Unit], whole: &Scope<'a>) -> Result<Self> {
        let mut own = Self::of(unit, units, whole);
        for root in &unit.roots {
            own.exclusions.extend(left_out_below(root)?);
        }
        Ok(own)
    }

    pub(super) fn scope(&self) -> Scope<'_> {
        Scope {
            roots: &self.unit.roots,
            exclusions: &self.exclusions,
            cancel: self.cancel,
        }
    }
}

pub(super) fn units_of(roots: &[PathBuf]) -> Vec<Unit> {
    group(roots, |root| {
        volume_root(root).ok().filter(|_| !through_a_link(root))
    })
}

fn through_a_link(root: &Path) -> bool {
    // Rebuilt from its components: with a trailing separator a link is followed.
    let named: PathBuf = root.components().collect();
    named.ancestors().any(|folder| {
        std::fs::symlink_metadata(verbatim(folder))
            .is_ok_and(|found| found.file_type().is_symlink())
    })
}

fn group(roots: &[PathBuf], volume_of: impl Fn(&Path) -> Option<PathBuf>) -> Vec<Unit> {
    let mut units: Vec<Unit> = Vec::new();
    for root in roots {
        let volume = volume_of(root).unwrap_or_else(|| root.clone());
        match units.iter_mut().find(|unit| path_eq(&unit.volume, &volume)) {
            Some(unit) => unit.roots.push(root.clone()),
            None => units.push(Unit {
                key: identity(&volume),
                volume,
                roots: vec![root.clone()],
            }),
        }
    }
    units
}

pub(super) fn nested_in<'a>(
    unit: &'a Unit,
    units: &'a [Unit],
) -> impl Iterator<Item = &'a Unit> + 'a {
    units
        .iter()
        .filter(move |other| other.key != unit.key && unit.contains(&other.volume))
}

pub(super) fn unit_of<'a>(units: &'a [Unit], path: &Path) -> Option<&'a Unit> {
    units
        .iter()
        .filter(|unit| unit.contains(path))
        .max_by_key(|unit| unit.key.len())
}

pub(super) fn leaves_whole(key: &str, units: &[Unit]) -> bool {
    let key = Path::new(key);
    units.iter().all(|unit| {
        let volume = Path::new(&unit.key);
        !path_is_under(key, volume) && !path_is_under(volume, key)
    })
}

pub(super) fn exclusions_of<'a>(unit: &Unit, exclusions: &'a [PathBuf]) -> Vec<&'a PathBuf> {
    exclusions
        .iter()
        .filter(|excluded| {
            unit.roots
                .iter()
                .any(|root| path_is_under(excluded, root) || path_is_under(root, excluded))
        })
        .collect()
}

pub(super) fn own_exclusions(unit: &Unit, units: &[Unit], exclusions: &[PathBuf]) -> Vec<PathBuf> {
    exclusions_of(unit, exclusions)
        .into_iter()
        .chain(nested_in(unit, units).flat_map(|nested| &nested.roots))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests;
