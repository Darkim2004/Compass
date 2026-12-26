use super::plan::unsettled_reason;
use super::{Plan, Scanner};
use crate::delta::{replace_into, rescan_into, settle_unreached, Covered, Delta};
use crate::drives::Change;
use crate::journal::VolumeJournal;
use crate::log;
use crate::metadata::entry_from_path;
use crate::persistence::commit_delta;
use crate::platform::is_encrypted;
use crate::scope::{path_eq, Scope};
use crate::state::read_index;
use crate::units::{nested_in, unit_of, Unit, UnitScope};
use crate::watch::{watch_targets, Changed, WatchSignal};
use compass_windows::{unreadable, verbatim};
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
        let mut unsettled = Vec::new();
        for (unit, paths) in by_unit.into_values() {
            log::info(&format!(
                "reading again {} paths of {} that could not be read",
                paths.len(),
                unit.volume.display()
            ));
            let named = paths.iter().map(|(_, path)| Path::new(path));
            let Some(more) = self.read_again(&unit, named) else {
                continue;
            };
            unsettled.extend(more);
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
        self.scan_again(unsettled);
    }

    pub(super) fn read_again<'a>(
        &mut self,
        unit: &Unit,
        paths: impl Iterator<Item = &'a Path>,
    ) -> Option<Vec<Unsettled>> {
        let whole = self.coverage.scope();
        let own = match UnitScope::as_mounted(unit, &self.units, &whole) {
            Ok(own) => own,
            Err(error) => {
                warn_unmapped(unit, &error);
                return None;
            }
        };
        let scope = own.scope();
        if !self.readable(unit) {
            return None;
        }
        let mut delta = Delta::default();
        for path in paths.filter(|path| !self.encrypted.hides(&unit.key, path)) {
            if scope.cancelled() {
                return None;
            }
            rescan_into(path, &scope, &mut delta);
        }
        if !self.readable(unit) {
            log::info(&format!(
                "{} changed while paths of it were read again; they are read again later",
                unit.volume.display()
            ));
            return None;
        }
        self.encrypted.read(unit, &mut delta);
        let unsettled = unsettled_by(&delta, unit, &self.units);
        commit_delta(
            &self.shared,
            &mut self.persistence,
            delta,
            &mut [],
            &self.units,
            &unit.key,
        );
        Some(unsettled)
    }

    pub(super) fn await_probe(&mut self, key: &str) -> bool {
        if let Ok(mut state) = self.shared.write() {
            state.await_probe(key);
        }
        self.next_drive_poll = Instant::now();
        self.held.insert(key.to_owned())
    }

    pub(super) fn scan_again(&mut self, unsettled: Vec<Unsettled>) {
        for Unsettled { unit, rebound } in unsettled {
            if rebound {
                for root in &unit.roots {
                    self.watches.rewatch(root);
                }
            }
            if self.await_probe(&unit.key) {
                log::info(&format!(
                    "what leads to {} changed; it is scanned again",
                    unit.volume.display()
                ));
            }
        }
    }

    fn readable(&self, unit: &Unit) -> bool {
        !self.held.contains(&unit.key)
            && !self.attached.missed(&unit.volume)
            && self.attached.holds(&unit.volume)
            && !self.watches.leaving(&unit.roots)
    }

    pub(super) fn apply_watched(&mut self, changed: &Changed) {
        let mut unsettled = Vec::new();
        for (unit, mut changed) in by_unit(changed, &self.units).into_values() {
            let delta = match self.readable(&unit) {
                true => {
                    let whole = self.coverage.scope();
                    match UnitScope::as_mounted(&unit, &self.units, &whole) {
                        Ok(own) => {
                            let scope = own.scope();
                            // Encrypting a folder is told by nothing but the first name made in it.
                            let is_encrypted_since = |folder: &&PathBuf| {
                                scope.contains(folder)
                                    && !self.encrypted.knows(&unit.key, folder)
                                    && is_encrypted(folder)
                            };
                            let encrypted = changed.folders.iter().filter(is_encrypted_since);
                            changed.paths.extend(encrypted.cloned());
                            let delta = watched_delta(&changed, &scope)
                                .and_then(|delta| self.with_other_names(delta, &scope));
                            if delta.is_none() {
                                return;
                            }
                            delta
                        }
                        Err(error) => {
                            warn_unmapped(&unit, &error);
                            None
                        }
                    }
                }
                false => None,
            };
            let Some(mut delta) = delta.filter(|_| self.readable(&unit)) else {
                if self.await_probe(&unit.key) {
                    log::info(&format!(
                        "{} changed while what its watch reported was read; \
                         it is scanned once a drive poll finds it",
                        unit.volume.display()
                    ));
                }
                continue;
            };
            self.encrypted.read(&unit, &mut delta);
            unsettled.extend(unsettled_by(&delta, &unit, &self.units));
            commit_delta(
                &self.shared,
                &mut self.persistence,
                delta,
                &mut [],
                &self.units,
                &unit.key,
            );
        }
        self.scan_again(unsettled);
    }

    // A change made through one name of a file is told for that name alone.
    fn with_other_names(&self, mut delta: Delta, scope: &Scope) -> Option<Delta> {
        if !delta.read().any(|entry| entry.linked) {
            return Some(delta);
        }
        let index = self.shared.read().ok()?.index_cell();
        let outdated = read_index(&index).outdated_names(delta.read());
        for path in outdated {
            if scope.cancelled() {
                return None;
            }
            read_row(Path::new(&path), false, scope, &mut delta);
        }
        Some(delta)
    }

    pub(super) fn take_in(
        &mut self,
        changes: Option<Vec<Change>>,
        journals: &mut Vec<VolumeJournal>,
        scan: &mut Option<Plan>,
    ) -> (Vec<String>, Changed) {
        if let Some(changes) = changes {
            if let Some(more) = self.follow_drives(changes, journals) {
                Plan::add(scan, more);
            }
            self.follow_mounts(journals, scan);
            self.follow_locks(scan);
            self.watches.verify();
        }
        let mut changed = Changed::default();
        let signals: Vec<WatchSignal> = self.watch_rx.try_iter().collect();
        for signal in signals {
            match signal {
                WatchSignal::Changes(from, more) => {
                    if self.watches.current(&from) {
                        changed.extend(more);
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
            let targets = watch_targets(&self.units, journals, self.ntfs_enabled);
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
        (reasons, changed)
    }
}

pub(super) struct Unsettled {
    unit: Unit,
    rebound: bool,
}

fn warn_unmapped(unit: &Unit, error: &anyhow::Error) {
    log::warn(&format!(
        "{} cannot be read as it is: {error:#}",
        unit.volume.display()
    ));
}

pub(super) fn unsettled_by(delta: &Delta, read: &Unit, units: &[Unit]) -> Vec<Unsettled> {
    let nested: Vec<&Unit> = nested_in(read, units).collect();
    if nested.is_empty() {
        return Vec::new();
    }
    let (rebound, removed) = (delta.rebound(), delta.removed());
    let over = |taken: &Covered, unit: &Unit| unit.roots.iter().any(|root| taken.covers(root));
    nested
        .into_iter()
        .filter(|unit| over(&rebound, unit) || over(&removed, unit))
        .map(|unit| Unsettled {
            unit: unit.clone(),
            rebound: over(&rebound, unit),
        })
        .collect()
}

fn by_unit(changed: &Changed, units: &[Unit]) -> BTreeMap<String, (Unit, Changed)> {
    let mut split = BTreeMap::new();
    let paths = changed.paths.iter().map(|path| (path, true));
    let folders = changed.folders.iter().map(|folder| (folder, false));
    for (path, whole) in paths.chain(folders) {
        let Some(unit) = unit_of(units, path) else {
            continue;
        };
        let (_, changed) = split
            .entry(unit.key.clone())
            .or_insert_with(|| (unit.clone(), Changed::default()));
        let to = match whole {
            true => &mut changed.paths,
            false => &mut changed.folders,
        };
        to.insert(path.clone());
    }
    split
}

fn watched_delta(changed: &Changed, scope: &Scope) -> Option<Delta> {
    let mut delta = Delta::default();
    let left_out = Covered::by(scope.exclusions);
    // It may have been read before anything said to leave it out.
    for path in changed.paths.iter().filter(|path| left_out.names(path)) {
        delta.remove(path);
    }
    for path in dedupe_paths(&changed.paths, scope.roots, &left_out) {
        if scope.cancelled() {
            return None;
        }
        // Before reading: a link may have been put above the path since the watch reported it.
        if settle_unreached(&path, scope, &mut delta) {
            continue;
        }
        match std::fs::symlink_metadata(verbatim(&path)) {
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
        replace_into(&path, scope, &mut delta);
    }
    for folder in &changed.folders {
        read_row(folder, true, scope, &mut delta);
    }
    Some(delta)
}

fn read_row(path: &Path, is_dir: bool, scope: &Scope, delta: &mut Delta) {
    if !scope.contains(path) || settle_unreached(path, scope, delta) {
        return;
    }
    let name = path.file_name().unwrap_or(path.as_os_str());
    // What took its place, or took it away, is a change of its own.
    if let Ok(entry) = entry_from_path(path, &name.to_string_lossy()) {
        if entry.is_dir == is_dir {
            delta.upsert(entry);
        }
    }
}

pub(super) fn dedupe_paths<'a>(
    paths: impl IntoIterator<Item = &'a PathBuf>,
    roots: &[PathBuf],
    left_out: &Covered,
) -> Vec<PathBuf> {
    let mut sorted: Vec<_> = paths
        .into_iter()
        .filter(|path| !left_out.covers(path) && !roots.iter().any(|root| path_eq(path, root)))
        .cloned()
        .collect();
    sorted.sort_by_key(|path| path.components().count());
    let mut kept = Covered::default();
    sorted.retain(|path| {
        let is_new = !kept.covers(path);
        if is_new {
            kept.add(path);
        }
        is_new
    });
    sorted
}
