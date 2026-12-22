use super::{is_gap, State, UnitScan};
use crate::windows::scope::key_is_under;
use compass_core::condition::code;
use compass_core::{path_identity_key, Condition, Unopened, UnopenedDrive};
use std::collections::BTreeSet;
use std::path::Path;

impl State {
    pub(in crate::windows) fn set_unopened(&mut self, drives: Vec<UnopenedDrive>) {
        self.unopened = drives;
    }

    pub(super) fn unopened(&self, told: &[Condition]) -> Option<Unopened> {
        let drives: Vec<UnopenedDrive> = self
            .unopened
            .iter()
            .filter(|drive| self.never_served(drive) && self.only_unopened(drive, told))
            .cloned()
            .collect();
        (!drives.is_empty()).then(|| Unopened {
            complete_without: self.complete_without(&drives),
            drives,
        })
    }

    fn never_served(&self, drive: &UnopenedDrive) -> bool {
        !self
            .units
            .iter()
            .any(|unit| unit.is_on(Path::new(&drive.path)) && self.served.contains(&unit.key))
    }

    fn only_unopened(&self, drive: &UnopenedDrive, told: &[Condition]) -> bool {
        let key = path_identity_key(&drive.path);
        let removable = |condition: &Condition| {
            [code::SCAN_DRIVE_UNREADABLE, code::WATCH_UNAVAILABLE]
                .contains(&condition.code.as_str())
                && condition.path.as_deref().map(path_identity_key).as_ref() == Some(&key)
                && told.contains(condition)
        };
        let scanned = |unit: &str| {
            self.scans
                .get(unit)
                .map_or(&[][..], |scan| &scan.conditions)
        };
        self.issues
            .iter()
            .all(|(issue, condition)| !is_about(issue, &key) || removable(condition))
            && !self
                .path_issues
                .keys()
                .chain(self.path_notices.keys())
                .any(|path| key_is_under(path, &key))
            && self
                .units
                .iter()
                .filter(|unit| unit.is_on(Path::new(&drive.path)))
                .all(|unit| scanned(&unit.key).is_empty())
    }

    pub(super) fn complete_without(&self, left_out: &[UnopenedDrive]) -> bool {
        let keys: Vec<String> = left_out
            .iter()
            .map(|drive| path_identity_key(&drive.path))
            .collect();
        let (out, units): (Vec<_>, Vec<_>) = self.units.iter().partition(|unit| {
            left_out
                .iter()
                .any(|drive| unit.is_on(Path::new(&drive.path)))
        });
        let out: BTreeSet<&str> = out.into_iter().map(|unit| unit.key.as_str()).collect();
        let scans: Vec<&UnitScan> = self
            .scans
            .iter()
            .filter(|(unit, _)| !out.contains(unit.as_str()))
            .map(|(_, scan)| scan)
            .collect();
        let issues = self
            .issues
            .iter()
            .filter(|(issue, _)| !keys.iter().any(|key| is_about(issue, key)))
            .map(|(_, condition)| condition);
        !self.indexing()
            && !scans.is_empty()
            && scans.iter().all(|scan| scan.complete)
            && units.iter().all(|unit| self.scans.contains_key(&unit.key))
            && !scans
                .iter()
                .flat_map(|scan| &scan.conditions)
                .chain(issues)
                .chain(self.path_issues.values())
                .any(is_gap)
    }
}

fn is_about(issue: &str, drive: &str) -> bool {
    issue
        .split_once(':')
        .is_some_and(|(_, subject)| key_is_under(subject, drive))
}

#[cfg(test)]
mod tests;
