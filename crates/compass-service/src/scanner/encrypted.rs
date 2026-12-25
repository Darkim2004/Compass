use super::{Plan, Scanner};
use crate::delta::Delta;
use crate::log;
use crate::platform::is_unlocked;
use crate::scope::{path_eq, path_is_under};
use crate::units::Unit;
use compass_windows::{EncryptedFolder, FolderKey};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) struct EncryptedFolders(BTreeMap<String, Vec<EncryptedFolder>>);

impl EncryptedFolders {
    pub(super) fn scanned(&mut self, found: BTreeMap<String, Vec<EncryptedFolder>>) {
        self.0.extend(found);
    }

    pub(super) fn read(&mut self, unit: &Unit, delta: &mut Delta) {
        let found = std::mem::take(&mut delta.encrypted);
        let folders = self.0.entry(unit.key.clone()).or_default();
        if !folders.is_empty() {
            let again = delta.read_again();
            folders.retain(|folder| !again.covers(&folder.path));
        }
        for folder in found {
            if !folders.iter().any(|above| is_in(&folder.path, above)) {
                folders.push(folder);
            }
        }
    }

    pub(super) fn hides(&self, unit: &str, path: &Path) -> bool {
        self.of(unit)
            .iter()
            .any(|folder| !folder.unlocked && is_in(path, folder) && !path_eq(path, &folder.path))
    }

    pub(super) fn knows(&self, unit: &str, path: &Path) -> bool {
        self.of(unit).iter().any(|folder| is_in(path, folder))
    }

    fn of(&self, unit: &str) -> &[EncryptedFolder] {
        self.0.get(unit).map_or(&[], Vec::as_slice)
    }

    fn changed(
        &self,
        unit: &Unit,
        is_unlocked: &impl Fn(&Path, &FolderKey) -> Option<bool>,
    ) -> Vec<PathBuf> {
        let now = |folder: &EncryptedFolder| {
            let root = unit
                .roots
                .iter()
                .find(|root| path_is_under(&folder.path, root));
            root.and_then(|root| is_unlocked(root, &folder.key))
        };
        self.of(&unit.key)
            .iter()
            .filter(|folder| now(folder).is_some_and(|now| now != folder.unlocked))
            .map(|folder| folder.path.clone())
            .collect()
    }
}

fn is_in(path: &Path, folder: &EncryptedFolder) -> bool {
    path_is_under(path, &folder.path)
}

impl Scanner {
    pub(super) fn follow_locks(&mut self, scan: &mut Option<Plan>) {
        self.follow_locks_as(scan, is_unlocked);
    }

    pub(super) fn follow_locks_as(
        &mut self,
        scan: &mut Option<Plan>,
        is_unlocked: impl Fn(&Path, &FolderKey) -> Option<bool>,
    ) {
        let changed: Vec<(Unit, Vec<PathBuf>)> = self
            .units
            .iter()
            .map(|unit| (unit.clone(), self.encrypted.changed(unit, &is_unlocked)))
            .filter(|(_, folders)| !folders.is_empty())
            .collect();
        let mut unsettled = Vec::new();
        for (unit, folders) in changed {
            let mut roots = unit.roots.iter();
            if !roots.all(|root| self.watches.follows_the_disk(root)) {
                log::info(&format!(
                    "{} is scanned again: {} encrypted folders in it were locked or unlocked",
                    unit.volume.display(),
                    folders.len()
                ));
                // The old watch has none on what was locked, or keeps it from being locked.
                for root in &unit.roots {
                    self.watches.rewatch(root);
                }
                Plan::add(scan, Plan::Units(BTreeSet::from([unit.key.clone()])));
            } else if !scan.as_ref().is_some_and(|plan| plan.covers(&unit.key)) {
                log::info(&format!(
                    "reading again {} encrypted folders of {} that were locked or unlocked",
                    folders.len(),
                    unit.volume.display()
                ));
                let folders = folders.iter().map(PathBuf::as_path);
                unsettled.extend(self.read_again(&unit, folders).unwrap_or_default());
            }
        }
        self.scan_again(unsettled);
    }
}
