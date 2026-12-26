use super::{is_gap, told, Eyes, State};
use crate::scope::key_is_under;
use crate::units::Unit;
use compass_core::condition::code;
use compass_core::{path_identity_key, Condition, Unopened, UnopenedDrive};
use std::path::Path;

impl State {
    pub(crate) fn set_unopened(&mut self, drives: Vec<UnopenedDrive>) {
        self.unopened = drives;
    }

    pub(super) fn unopened(&self, told: &[Condition], eyes: Option<&Eyes>) -> Option<Unopened> {
        let drives: Vec<UnopenedDrive> = self
            .unopened
            .iter()
            .filter(|drive| eyes.is_none_or(|eyes| eyes.sees(&drive.path)))
            .filter(|drive| self.never_served(drive) && self.only_unopened(drive, told))
            .cloned()
            .collect();
        (!drives.is_empty()).then(|| Unopened {
            complete_without: self.complete_without(&drives, eyes),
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
            && !self.path_issues.keys().any(|path| key_is_under(path, &key))
            && self
                .units
                .iter()
                .filter(|unit| unit.is_on(Path::new(&drive.path)))
                .all(|unit| scanned(&unit.key).is_empty())
    }

    // An account that does not see everything is told of no gap that it cannot be told more about.
    pub(super) fn complete_without(&self, left_out: &[UnopenedDrive], eyes: Option<&Eyes>) -> bool {
        let keys: Vec<String> = left_out
            .iter()
            .map(|drive| path_identity_key(&drive.path))
            .collect();
        let is_out = |unit: &Unit| {
            left_out
                .iter()
                .any(|drive| unit.is_on(Path::new(&drive.path)))
        };
        let scans = || {
            self.scans
                .iter()
                .filter(|(key, _)| {
                    left_out.is_empty()
                        || !self
                            .units
                            .iter()
                            .any(|unit| is_out(unit) && unit.key == **key)
                })
                .map(|(_, scan)| scan)
        };
        let issues = self
            .issues
            .iter()
            .filter(|(issue, _)| !keys.iter().any(|key| is_about(issue, key)))
            .map(|(_, condition)| condition);
        !self.indexing()
            && scans().next().is_some()
            && (eyes.is_some() || scans().all(|scan| scan.complete))
            && self
                .units
                .iter()
                .all(|unit| is_out(unit) || self.scans.contains_key(&unit.key))
            && !scans()
                .flat_map(|scan| &scan.conditions)
                .chain(issues)
                .chain(self.path_issues.values())
                .any(|condition| is_gap(condition) && told(condition, eyes).is_some())
    }
}

fn is_about(issue: &str, drive: &str) -> bool {
    issue
        .split_once(':')
        .is_some_and(|(_, subject)| key_is_under(subject, drive))
}

#[cfg(test)]
mod tests;
