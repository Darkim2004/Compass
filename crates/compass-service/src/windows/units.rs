use super::scope::{identity, path_eq, path_is_under};
use compass_windows::volume_root;
use std::path::{Path, PathBuf};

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
}

pub(super) fn units_of(roots: &[PathBuf]) -> Vec<Unit> {
    group(roots, |root| volume_root(root).ok())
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

pub(super) fn unit_of<'a>(units: &'a [Unit], path: &Path) -> Option<&'a Unit> {
    units.iter().find(|unit| unit.contains(path))
}

pub(super) fn owner_of<'a>(units: &'a [Unit], path: &Path) -> Option<&'a Unit> {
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

#[cfg(test)]
mod tests;
