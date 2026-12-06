use super::plan::unsettled_reason;
use super::{Plan, Scanner};
use crate::log;
use crate::windows::delta::{rescan_into, settle_unreached, Delta};
use crate::windows::drives::Change;
use crate::windows::journal::VolumeJournal;
use crate::windows::persistence::commit_delta;
use crate::windows::scope::{path_eq, path_is_under, Scope};
use crate::windows::units::{unit_of, Unit};
use crate::windows::watch::{watch_targets, WatchSignal};
use compass_windows::unreadable;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct UnreadableRetry {
    pub(super) next_retry: HashMap<String, Instant>,
}

pub(super) const UNREADABLE_FIRST_RETRY: Duration = Duration::from_secs(60 * 60);
pub(super) const UNREADABLE_LATER_RETRIES: Duration = Duration::from_secs(24 * 60 * 60);

impl UnreadableRetry {
    pub(super) fn due(
        &mut self,
        unreadable: &[(String, String)],
        now: Instant,
    ) -> Vec<(String, String)> {
        self.next_retry
            .retain(|key, _| unreadable.iter().any(|(known, _)| known == key));
        unreadable
            .iter()
            .filter(|(key, _)| {
                let at = self
                    .next_retry
                    .entry(key.clone())
                    .or_insert(now + UNREADABLE_FIRST_RETRY);
                now >= *at
            })
            .cloned()
            .collect()
    }

    pub(super) fn retried(&mut self, key: &str, still: bool, now: Instant) {
        if !still {
            self.next_retry.remove(key);
        } else if let Some(at) = self.next_retry.get_mut(key) {
            *at = now + UNREADABLE_LATER_RETRIES;
        }
    }
}

impl Scanner {
    pub(super) fn retry_unreadable(&mut self, scanning: Option<&Plan>) {
        let now = Instant::now();
        let unreadable = match self.shared.read() {
            Ok(state) => state.unreadable_paths(),
            Err(_) => return,
        };
        let unreadable: Vec<(String, String)> = unreadable
            .into_iter()
            .filter(|(_, path)| !scanning.is_some_and(|plan| self.reads(plan, Path::new(path))))
            .collect();
        let due = self.unreadable.due(&unreadable, now);
        if due.is_empty() {
            return;
        }
        let mut by_unit: BTreeMap<String, (Unit, Vec<(String, String)>)> = BTreeMap::new();
        for (key, path) in due {
            if let Some(unit) = unit_of(&self.units, Path::new(&path)) {
                by_unit
                    .entry(unit.key.clone())
                    .or_insert_with(|| (unit.clone(), Vec::new()))
                    .1
                    .push((key, path));
            }
        }
        let scope = self.coverage.scope();
        for (unit, paths) in by_unit.into_values() {
            let still_readable = || self.readable(&unit);
            if !still_readable() {
                continue;
            }
            log::info(&format!(
                "reading again {} paths of {} that could not be read",
                paths.len(),
                unit.volume.display()
            ));
            let mut delta = Delta::default();
            for (_, path) in &paths {
                if scope.cancelled() {
                    return;
                }
                rescan_into(Path::new(path), &scope, &mut delta);
            }
            if !still_readable() {
                log::info(&format!(
                    "{} changed while its unreadable paths were read again; \
                     they are read again later",
                    unit.volume.display()
                ));
                continue;
            }
            commit_delta(
                &self.shared,
                &mut self.persistence,
                delta,
                &mut [],
                &self.units,
            );
            let still: HashSet<String> = match self.shared.read() {
                Ok(state) => state
                    .unreadable_paths()
                    .into_iter()
                    .map(|(key, _)| key)
                    .collect(),
                Err(_) => return,
            };
            for (key, _) in paths {
                self.unreadable.retried(&key, still.contains(&key), now);
            }
        }
    }

    fn readable(&self, unit: &Unit) -> bool {
        !self.held.contains(&unit.key)
            && !self.attached.missed(&unit.volume)
            && self.attached.holds(&unit.volume)
            && !self.watches.leaving(&unit.roots)
    }

    pub(super) fn apply_watched(&mut self, changed_paths: &[PathBuf]) {
        let mut by_unit: BTreeMap<String, (Unit, Vec<PathBuf>)> = BTreeMap::new();
        for path in changed_paths {
            if let Some(unit) = unit_of(&self.units, path) {
                by_unit
                    .entry(unit.key.clone())
                    .or_insert_with(|| (unit.clone(), Vec::new()))
                    .1
                    .push(path.clone());
            }
        }
        let scope = self.coverage.scope();
        for (unit, paths) in by_unit.into_values() {
            let delta = match self.readable(&unit) {
                true => match watched_delta(&paths, &scope) {
                    Some(delta) => Some(delta),
                    None => return,
                },
                false => None,
            };
            let Some(delta) = delta.filter(|_| self.readable(&unit)) else {
                if self.held.insert(unit.key.clone()) {
                    log::info(&format!(
                        "{} changed while what its watch reported was read; \
                         it is scanned once a drive poll finds it",
                        unit.volume.display()
                    ));
                }
                if let Ok(mut state) = self.shared.write() {
                    state.await_probe(&unit.key);
                }
                self.next_drive_poll = Instant::now();
                continue;
            };
            commit_delta(
                &self.shared,
                &mut self.persistence,
                delta,
                &mut [],
                &self.units,
            );
        }
    }

    pub(super) fn take_in(
        &mut self,
        changes: Option<Vec<Change>>,
        journals: &mut Vec<VolumeJournal>,
        scan: &mut Option<Plan>,
    ) -> (Vec<String>, Vec<PathBuf>) {
        if let Some(changes) = changes {
            if let Some(more) = self.follow_drives(changes, journals) {
                Plan::add(scan, more);
            }
        }
        let mut paths = Vec::new();
        let signals: Vec<WatchSignal> = self.watch_rx.try_iter().collect();
        for signal in signals {
            match signal {
                WatchSignal::Paths(from, changed) => {
                    if self.watches.current(&from) {
                        paths.extend(changed);
                    }
                }
                WatchSignal::Removal(root, epoch) => {
                    if let Some(phase) = self.watches.removal(&root, epoch) {
                        self.removal_told(&root, phase);
                    }
                }
                WatchSignal::Idle => {}
            }
        }
        if self.watches.ready_deferred() {
            let targets = watch_targets(&self.coverage.roots, journals, self.ntfs_enabled);
            self.watches.sync(&targets, &self.shared);
        }
        let troubled = self.watches.absorb(&self.shared);
        let (again, due) = self.unsettled_due();
        let mut reasons = Vec::new();
        if !again.is_empty() {
            reasons.extend(
                troubled
                    .iter()
                    .filter(|(root, _)| due.iter().any(|path| path_eq(path, root)))
                    .map(|(root, reason)| {
                        format!("the watch of {} lost changes ({reason})", root.display())
                    }),
            );
            if reasons.is_empty() {
                reasons.push(unsettled_reason(&due));
            }
            Plan::add(scan, Plan::Units(again));
        }
        (reasons, paths)
    }
}

fn watched_delta(changed_paths: &[PathBuf], scope: &Scope) -> Option<Delta> {
    let mut delta = Delta::default();
    for path in dedupe_paths(changed_paths, scope.roots, scope.exclusions) {
        if scope.cancelled() {
            return None;
        }
        // Before reading: a link may have been put above the path since the watch reported it.
        if settle_unreached(&path, scope, &mut delta) {
            continue;
        }
        match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                delta.remove(&path);
                continue;
            }
            Err(error) => {
                delta.issue(
                    &path,
                    unreadable(
                        format!("cannot read {}: {error}", path.display()),
                        Some(&path),
                        Some(&error),
                    ),
                );
                continue;
            }
            Ok(_) => {}
        }
        delta.remove(&path);
        rescan_into(&path, scope, &mut delta);
    }
    Some(delta)
}

fn dedupe_paths(paths: &[PathBuf], roots: &[PathBuf], exclusions: &[PathBuf]) -> Vec<PathBuf> {
    let mut sorted: Vec<_> = paths
        .iter()
        .filter(|path| {
            !exclusions
                .iter()
                .any(|excluded| path_is_under(path, excluded))
                && !roots.iter().any(|root| path_eq(path, root))
        })
        .cloned()
        .collect();
    sorted.sort_by_key(|path| path.components().count());
    let mut result: Vec<PathBuf> = Vec::new();
    for path in sorted {
        if !result.iter().any(|parent| path_is_under(&path, parent)) {
            result.push(path);
        }
    }
    result
}
