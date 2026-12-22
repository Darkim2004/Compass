use super::{
    identity, is_gap, is_unreadable, issue_owner, unit_of_key, State, LOADING_ISSUE, MISSING_ISSUE,
    UNREADABLE_DRIVE_ISSUE,
};
use crate::windows::scope::path_eq;
use crate::windows::units::Unit;
use crate::{VolumeState, VolumeStatus};
use compass_core::{Counts, SearchIndex};
use compass_windows::volume_root;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tests;

#[derive(Default)]
struct Gaps<'a> {
    denied: BTreeMap<&'a str, usize>,
    units: BTreeSet<&'a str>,
}

pub(super) struct Held {
    pub(super) entries: usize,
    counts: Vec<Counts>,
    hidden: BTreeSet<String>,
}

impl Held {
    pub(super) fn of(units: &[Unit], index: &SearchIndex) -> Self {
        let roots: Vec<String> = units
            .iter()
            .flat_map(|unit| &unit.roots)
            .map(|root| root.to_string_lossy().into_owned())
            .collect();
        Self {
            entries: index.len(),
            counts: index.count_under(&roots),
            hidden: index.hidden().iter().cloned().collect(),
        }
    }
}

impl State {
    pub(super) fn volumes(&self, held: &Held) -> Vec<VolumeStatus> {
        let gaps = self.gaps();
        let mut counts = held.counts.iter();
        let mut volumes: Vec<VolumeStatus> = self
            .units
            .iter()
            .map(|unit| {
                let counted = counts.by_ref().take(unit.roots.len());
                self.volume_of_unit(unit, counted, &gaps, &held.hidden)
            })
            .collect();
        for (prefix, state) in [
            (UNREADABLE_DRIVE_ISSUE, VolumeState::Unreadable),
            (MISSING_ISSUE, VolumeState::Missing),
        ] {
            for drive in self.drives_reported(prefix) {
                if !volumes
                    .iter()
                    .any(|known| path_eq(Path::new(&known.path), &drive))
                {
                    volumes.push(VolumeStatus {
                        path: drive.display().to_string(),
                        state,
                        ..VolumeStatus::default()
                    });
                }
            }
        }
        volumes
    }

    fn drives_reported<'a>(&'a self, prefix: &'a str) -> impl Iterator<Item = PathBuf> + 'a {
        self.issues
            .iter()
            .filter(move |(key, _)| key.starts_with(prefix))
            .filter_map(|(_, condition)| condition.path.as_deref())
            .map(|path| volume_root(Path::new(path)).unwrap_or_else(|_| PathBuf::from(path)))
    }

    fn volume_of_unit<'a>(
        &self,
        unit: &Unit,
        counts: impl Iterator<Item = &'a Counts>,
        gaps: &Gaps,
        hidden: &BTreeSet<String>,
    ) -> VolumeStatus {
        let key = unit.key.as_str();
        let state = self.volume_state(unit, hidden);
        let mut volume = VolumeStatus {
            path: unit.volume.display().to_string(),
            state,
            metadata_pending: self.names_only.contains(key),
            denied: gaps.denied.get(key).copied().unwrap_or_default(),
            last_update_unix: self.updates.get(key).copied(),
            ..VolumeStatus::default()
        };
        if let Some(scan) = self.scans.get(key) {
            volume.complete =
                state == VolumeState::Ready && scan.complete && !gaps.units.contains(key);
            volume.followed = scan.followed;
            volume.last_caught_up_unix = scan.caught_up_unix;
            volume.last_scan_unix = scan.scanned_unix;
        }
        for counted in counts {
            volume.files += counted.files;
            volume.folders += counted.folders;
        }
        volume
    }

    fn volume_state(&self, unit: &Unit, hidden: &BTreeSet<String>) -> VolumeState {
        if self.on_unreadable_drive(&unit.volume) {
            return VolumeState::Unreadable;
        }
        let indexing = self.issues.contains_key(LOADING_ISSUE)
            || self.scanning.contains(&unit.key)
            || self.awaiting.contains(&unit.key)
            || !self.scans.contains_key(&unit.key)
            || unit
                .roots
                .iter()
                .any(|root| hidden.contains(&identity(root)));
        if indexing {
            VolumeState::Indexing
        } else {
            VolumeState::Ready
        }
    }

    fn gaps(&self) -> Gaps<'_> {
        let mut gaps = Gaps::default();
        for (key, condition) in &self.path_issues {
            let Some(unit) = unit_of_key(&self.units, key) else {
                continue;
            };
            if is_unreadable(condition) {
                *gaps.denied.entry(unit).or_default() += condition.count as usize;
            }
            if is_gap(condition) {
                gaps.units.insert(unit);
            }
        }
        for (key, scan) in &self.scans {
            if scan.conditions.iter().any(is_gap) {
                gaps.units.insert(key);
            }
        }
        for (key, condition) in &self.issues {
            if is_gap(condition) {
                gaps.units.extend(issue_owner(&self.units, key));
            }
        }
        gaps
    }
}
