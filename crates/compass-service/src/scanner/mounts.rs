use super::{Plan, Scanner};
use crate::journal::VolumeJournal;
use crate::log;
use crate::scope::{path_eq, path_is_under};
use crate::units::{unit_of, Unit};
use crate::watch::watch_targets;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

impl Scanner {
    pub(super) fn follow_mounts(
        &mut self,
        journals: &mut Vec<VolumeJournal>,
        scan: &mut Option<Plan>,
    ) {
        let changed = self.attached.poll_mounts();
        // Asked in every round, since a disk pulled out stays in the mount table.
        if let Some(disks) = self.attached.default_disks() {
            self.follow_disks(&disks, journals, scan);
        }
        if changed.is_empty() {
            return;
        }
        let mounted_anew: BTreeSet<String> = self
            .units
            .iter()
            .filter(|unit| {
                let leads_to = |root: &PathBuf| changed.iter().any(|at| path_is_under(root, at));
                unit.roots.iter().any(leads_to)
            })
            .map(|unit| unit.key.clone())
            .collect();
        if !mounted_anew.is_empty() {
            Plan::add(scan, Plan::Units(mounted_anew));
        }
        self.read_mount_points(changed, scan.as_ref());
    }

    pub(super) fn follow_disks(
        &mut self,
        disks: &[PathBuf],
        journals: &mut Vec<VolumeJournal>,
        scan: &mut Option<Plan>,
    ) {
        let before = self.units.clone();
        let is_there = |unit: &Unit| disks.iter().any(|disk| path_eq(disk, &unit.volume));
        // A disk inside one that is gone loses its rows with it, and arrives again.
        let is_gone = |unit: &&Unit| {
            let mut around = before.iter().filter(|around| around.contains(&unit.volume));
            around.any(|around| !is_there(around))
        };
        let mut gone: Vec<&Unit> = before.iter().filter(is_gone).collect();
        gone.sort_by_key(|unit| Reverse(unit.volume.components().count()));
        for unit in &gone {
            self.unit_departs(unit, &before, journals);
        }
        if !gone.is_empty() {
            let targets = watch_targets(&self.units, journals, self.ntfs_enabled);
            self.watches.sync(&targets, &self.shared);
        }
        for disk in disks {
            if self.units.iter().any(|unit| path_eq(disk, &unit.volume)) {
                continue;
            }
            if let Some(more) = self.arrive(disk, journals) {
                Plan::add(scan, more);
            }
        }
    }

    // What is mounted over goes unread, and what is uncovered is walked.
    fn read_mount_points(&mut self, changed: Vec<PathBuf>, scan: Option<&Plan>) {
        let mut by_unit: BTreeMap<String, (Unit, Vec<PathBuf>)> = BTreeMap::new();
        for point in changed {
            let Some(unit) = unit_of(&self.units, &point) else {
                continue;
            };
            let is_its_root = unit.roots.iter().any(|root| path_eq(root, &point));
            if is_its_root || scan.is_some_and(|plan| plan.covers(&unit.key)) {
                continue;
            }
            let (_, points) = by_unit
                .entry(unit.key.clone())
                .or_insert_with(|| (unit.clone(), Vec::new()));
            points.push(point);
        }
        let mut unsettled = Vec::new();
        for (unit, points) in by_unit.into_values() {
            log::info(&format!(
                "reading again {} folders of {} where something was mounted or unmounted",
                points.len(),
                unit.volume.display()
            ));
            match self.read_again(&unit, points.iter().map(PathBuf::as_path)) {
                Some(more) => unsettled.extend(more),
                None => {
                    self.await_probe(&unit.key);
                }
            }
        }
        self.scan_again(unsettled);
    }
}
