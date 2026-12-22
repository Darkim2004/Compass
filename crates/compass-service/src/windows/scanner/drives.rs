use super::start::{parked_note_on, parked_refusal, saved_volume_is};
use super::{now_unix, scope_note, unit_notes, Plan, Scanner, Staged};
use crate::log;
use crate::windows::drives::{Change, Fingerprint, Verdict};
use crate::windows::journal::VolumeJournal;
use crate::windows::parked;
use crate::windows::removal::Phase;
use crate::windows::scope::{identity, path_eq};
use crate::windows::state::write_index;
use crate::windows::units::{unit_of, Unit};
use crate::windows::watch::watch_targets;
use compass_core::{Checkpoint, Condition};
use compass_windows::{query_usn_journal, volume_identity, volume_root};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

impl Scanner {
    pub(super) fn follow_drives(
        &mut self,
        changes: Vec<Change>,
        journals: &mut Vec<VolumeJournal>,
    ) -> Option<Plan> {
        let mut plan = None;
        let mut arrivals = Vec::new();
        for change in changes {
            match change {
                Change::Departed(volume) => self.depart(&volume, journals),
                Change::Replaced(volume) => {
                    log::info(&format!("another volume is on {}", volume.display()));
                    self.depart(&volume, journals);
                    arrivals.push(volume);
                }
                Change::Arrived(volume) => arrivals.push(volume),
                Change::Remounted(volume) => {
                    if let Some(more) = self.remounted(&volume, journals) {
                        Plan::add(&mut plan, more);
                    }
                }
            }
        }
        self.settle_undecided();
        let mut arrivals: Vec<PathBuf> = std::mem::take(&mut self.waiting_arrivals)
            .into_iter()
            .chain(arrivals)
            .collect();
        arrivals.dedup_by(|later, earlier| path_eq(later, earlier));
        for volume in arrivals {
            if !self.attached.mounted(&volume) {
                continue;
            }
            if self.left_unsettled(&volume) {
                self.waiting_arrivals.push(volume);
            } else if let Some(more) = self.arrive(&volume, journals) {
                Plan::add(&mut plan, more);
            }
        }
        let attached = &self.attached;
        let units = &self.units;
        self.unreachable_journals.retain(|key| {
            !units
                .iter()
                .any(|unit| unit.key == *key && attached.confirms(&unit.volume))
        });
        self.recover_removals();
        let (found, waiting): (BTreeSet<String>, BTreeSet<String>) =
            std::mem::take(&mut self.held).into_iter().partition(|key| {
                self.units.iter().any(|unit| {
                    unit.key == *key
                        && self.attached.confirms(&unit.volume)
                        && !self.watches.leaving(&unit.roots)
                })
            });
        self.held = waiting;
        if !found.is_empty() {
            Plan::add(&mut plan, Plan::Units(found));
        }
        if let Some(more) = self.settle_unverified(journals) {
            Plan::add(&mut plan, more);
        }
        self.report_unreadable_drives();
        plan
    }

    fn report_unreadable_drives(&self) {
        let replays = self.staged.keys().any(|key| self.can_replay(key));
        if let Ok(mut state) = self.shared.write() {
            state.set_unreadable_drives(self.attached.unreadable_conditions());
            state.set_unopened(self.attached.unopened());
            if replays {
                state.set_replaying();
            }
        }
    }

    fn left_unsettled(&self, volume: &Path) -> bool {
        let Some(arrived) = self.attached.fingerprint(volume) else {
            return false;
        };
        let Ok(state) = self.shared.read() else {
            return false;
        };
        let key = identity(volume);
        self.units.iter().any(|unit| {
            unit.key != key
                && self.attached.missed(&unit.volume)
                && state.fingerprint(&unit.key) == Some(&arrived)
        })
    }

    pub(super) fn reveal_staged(&mut self, journals: &mut Vec<VolumeJournal>) {
        if self.staged.is_empty() {
            return;
        }
        let Ok(index) = self.shared.read().map(|state| state.index_cell()) else {
            return;
        };
        let ready: Vec<String> = self
            .staged
            .keys()
            .filter(|key| self.caught_up.contains(*key))
            .cloned()
            .collect();
        for key in ready {
            let Some(staged) = self.staged.remove(&key) else {
                continue;
            };
            let Some(unit) = self.units.iter().find(|unit| unit.key == key).cloned() else {
                continue;
            };
            let holds = self.attached.holds(&unit.volume)
                && volume_identity(&unit.volume, false).is_ok_and(|now| {
                    saved_volume_is(staged.fingerprint.as_ref(), staged.saved_root_id, &now)
                        == Verdict::Same
                });
            let mut live = write_index(&index);
            if holds {
                for root in &unit.roots {
                    live.reveal(&root.to_string_lossy());
                }
                drop(live);
                if let Some(path) = &staged.parked {
                    parked::remove(path);
                }
                log::info(&format!(
                    "{} has caught up; its entries are served",
                    unit.volume.display()
                ));
                continue;
            }
            if let Some(at) = journals
                .iter()
                .position(|journal| VolumeJournal::volume_key(journal.volume()) == key)
            {
                let journal = journals.remove(at);
                self.persistence.keep(&unit, &self.units);
                live.forget_volume(journal.volume_id());
            }
            for root in &unit.roots {
                live.delete_subtree(&root.to_string_lossy());
                live.reveal(&root.to_string_lossy());
            }
            drop(live);
            log::info(&format!(
                "{} changed before its entries were served; they are dropped, and it is scanned once a probe finds its volume",
                unit.volume.display()
            ));
            if let Ok(mut state) = self.shared.write() {
                state.entries_dropped(&key);
                state.await_probe(&key);
            }
            self.held.insert(key);
            self.next_drive_poll = Instant::now();
        }
    }

    fn settle_unverified(&mut self, journals: &mut Vec<VolumeJournal>) -> Option<Plan> {
        let now = Instant::now();
        let ready: Vec<Unit> = self
            .units
            .iter()
            .filter(|unit| {
                self.unverified.get(&unit.key).is_some_and(|until| {
                    now >= *until
                        || (self.attached.confirms(&unit.volume)
                            && self.attached.fingerprint(&unit.volume).is_some())
                })
            })
            .cloned()
            .collect();
        let mut scan = BTreeSet::new();
        for unit in ready {
            self.unverified.remove(&unit.key);
            match self.resume_parked(&unit) {
                Ok(journal) => {
                    log::info(&format!(
                        "{} is its volume; resumed from where it was parked at start",
                        unit.volume.display()
                    ));
                    journals.push(journal);
                    self.parked_unit_resumed = true;
                    let targets = watch_targets(&self.units, journals, self.ntfs_enabled);
                    self.watches.sync(&targets, &self.shared);
                }
                Err(why) => {
                    log::info(&format!(
                        "{} is scanned{}",
                        unit.volume.display(),
                        why.map(|why| format!(": not resumed from where it was parked ({why})"))
                            .unwrap_or_default()
                    ));
                    scan.insert(unit.key);
                }
            }
        }
        (!scan.is_empty()).then_some(Plan::Units(scan))
    }

    fn settle_undecided(&mut self) {
        let settled: Vec<String> = self
            .undecided
            .iter()
            .filter(|key| self.attached.tells(&parked::volume_of(key)))
            .cloned()
            .collect();
        let mut parked = false;
        for key in settled {
            self.undecided.remove(&key);
            let volume = parked::volume_of(&key);
            let roots = std::slice::from_ref(&volume);
            match self.persistence.saved_note(&key).cloned() {
                Some(note) if self.persistence.park_unit(&key, roots, &note, now_unix()) => {
                    log::info(&format!(
                        "{}: what was saved of it is kept to resume from",
                        volume.display()
                    ));
                    parked = true;
                }
                Some(_) => {}
                None => self.persistence.forget_unit(&key, roots),
            }
        }
        if parked {
            self.persistence.prune_parked(now_unix());
        }
    }

    pub(super) fn depart(&mut self, volume: &Path, journals: &mut Vec<VolumeJournal>) {
        let before = self.units.clone();
        let (links, drive): (Vec<&Unit>, Vec<&Unit>) = before
            .iter()
            .filter(|unit| unit.is_on(volume))
            .partition(|unit| !unit.is_drive());
        for unit in links.into_iter().chain(drive) {
            self.unit_departs(unit, &before, journals);
        }
        let targets = watch_targets(&self.units, journals, self.ntfs_enabled);
        self.watches.sync(&targets, &self.shared);
    }

    fn unit_departs(&mut self, unit: &Unit, before: &[Unit], journals: &mut Vec<VolumeJournal>) {
        let key = unit.key.clone();
        self.units.retain(|known| known.key != key);
        self.coverage.roots.retain(|root| !unit.contains(root));
        self.unreachable_journals.remove(&key);
        self.unverified.remove(&key);
        self.staged.remove(&key);
        self.held.remove(&key);
        self.being_removed.remove(&key);
        let kept = self.persistence.is_kept(&key);
        let as_saved = self.unloaded.remove(&key);
        let journal = journals
            .iter()
            .position(|journal| VolumeJournal::volume_key(journal.volume()) == key)
            .map(|at| journals.remove(at));
        let missing = self.attached.leave(unit);
        let note = match (&journal, self.shared.read()) {
            (Some(journal), Ok(state)) => unit_notes(
                std::slice::from_ref(unit),
                before,
                &self.coverage.exclusions,
                self.ntfs_enabled,
                &state,
                std::slice::from_ref(journal),
            )
            .remove(&unit.key)
            .filter(|note| note.resumable),
            (None, Ok(state)) if kept && (as_saved || !state.due().covers(&key)) => self
                .persistence
                .saved_note(&key)
                .filter(|note| {
                    let exclusions = &self.coverage.exclusions;
                    note.resumable
                        && note.scope == scope_note(unit, before, exclusions, self.ntfs_enabled)
                })
                .cloned(),
            _ => None,
        };
        let started = Instant::now();
        let parked = match &note {
            Some(note) => self
                .persistence
                .park_unit(&unit.key, &unit.roots, note, now_unix()),
            None => {
                self.persistence.forget_unit(&unit.key, &unit.roots);
                false
            }
        };
        if parked {
            self.persistence.prune_parked(now_unix());
        }
        let stored = started.elapsed();
        let removed = match self.shared.write() {
            Ok(mut state) => {
                let removed = state.depart(unit, journal.map(|j| j.volume_id()), missing);
                self.persistence.report(&mut state);
                removed
            }
            Err(_) => 0,
        };
        log::info(&format!(
            "{} was disconnected; its {removed} entries left the index in {:.1?} \
             (the store in {stored:.1?}){}",
            unit.volume.display(),
            started.elapsed(),
            if parked {
                "; kept to resume from if it comes back"
            } else {
                ""
            }
        ));
    }

    pub(super) fn arrive(
        &mut self,
        volume: &Path,
        journals: &mut Vec<VolumeJournal>,
    ) -> Option<Plan> {
        if self.units.iter().any(|unit| unit.is_on(volume)) {
            return self.remounted(volume, journals);
        }
        let joined = self.attached.join(volume);
        let roots = joined.iter().flat_map(|unit| unit.roots.iter().cloned());
        self.coverage.roots.extend(roots);
        self.units.extend(joined.iter().cloned());
        let mut scan = BTreeSet::new();
        for unit in &joined {
            match self.resume_parked(unit) {
                Ok(journal) => {
                    log::info(&format!(
                        "{} was connected; resumed from where it was parked",
                        unit.volume.display()
                    ));
                    journals.push(journal);
                    self.parked_unit_resumed = true;
                }
                Err(why) => {
                    log::info(&format!(
                        "{} was connected; it is scanned{}",
                        unit.volume.display(),
                        why.map(|why| format!(" ({why})")).unwrap_or_default()
                    ));
                    if let Ok(mut state) = self.shared.write() {
                        state.arrive(unit.clone());
                    }
                    scan.insert(unit.key.clone());
                }
            }
        }
        if scan.len() < joined.len() {
            let targets = watch_targets(&self.units, journals, self.ntfs_enabled);
            self.watches.sync(&targets, &self.shared);
        }
        (!scan.is_empty()).then_some(Plan::Units(scan))
    }

    fn resume_parked(&mut self, unit: &Unit) -> std::result::Result<VolumeJournal, Option<String>> {
        if !self.ntfs_enabled || !unit.is_drive() {
            return Err(None);
        }
        let journal = query_usn_journal(&unit.volume).map_err(|_| None)?;
        let now = volume_identity(&unit.volume, false).map_err(|_| None)?;
        let parked = self
            .persistence
            .find_parked(
                &unit.key,
                journal.journal_id,
                Fingerprint::of(&now).as_ref(),
                now_unix(),
            )
            .ok_or(None)?;
        let scope = scope_note(unit, &self.units, &self.coverage.exclusions, true);
        if let Some(why) = parked_refusal(unit, &parked, &journal, &now, &scope) {
            return Err(Some(why.to_owned()));
        }
        if !self.attached.holds(&unit.volume) {
            return Err(Some("its drive changed since it was found".to_owned()));
        }
        let started = Instant::now();
        let note = parked_note_on(&parked, unit);
        self.persistence
            .unpark(&parked, &unit.roots, &unit.key, &note)
            .map_err(|error| Some(format!("its parked state cannot be read back: {error:#}")))?;
        if parked.checkpoint.volume != unit.key {
            log::info(&format!(
                "{} is the volume parked from {}",
                unit.volume.display(),
                parked::volume_of(&parked.checkpoint.volume).display()
            ));
        }
        let recovery: Vec<Condition> = self
            .persistence
            .recovery()
            .unwrap_or_default()
            .into_iter()
            .filter(|condition| {
                condition
                    .path
                    .as_deref()
                    .is_some_and(|path| unit.contains(Path::new(path)))
            })
            .collect();
        if let Ok(mut state) = self.shared.write() {
            state.resume_unit(unit.clone(), recovery);
            state.set_scanned(&unit.key, note.scanned_unix);
        }
        let index = self.shared.read().map_err(|_| None)?.index_cell();
        {
            let mut live = write_index(&index);
            for root in &unit.roots {
                live.hide(&root.to_string_lossy());
            }
        }
        let mut batch = Vec::with_capacity(4096);
        let mut loaded = 0usize;
        let flush = |batch: &mut Vec<compass_core::Entry>| {
            let mut index = write_index(&index);
            for entry in batch.drain(..) {
                index.insert(entry);
            }
        };
        let attached = &self.attached;
        let coverage = &self.coverage;
        let mut moved = false;
        let finished = self.persistence.entries_under(&unit.roots, |entry| {
            batch.push(entry);
            loaded += 1;
            if batch.len() == batch.capacity() {
                if !attached.holds(&unit.volume) {
                    moved = true;
                    return false;
                }
                flush(&mut batch);
            }
            !coverage.scope().cancelled()
        });
        if !moved && !batch.is_empty() {
            moved = !attached.holds(&unit.volume);
            if !moved {
                flush(&mut batch);
            }
        }
        let fail = |this: &mut Self, why: String| {
            if let Ok(mut state) = this.shared.write() {
                state.depart(unit, None, Vec::new());
            }
            this.persistence.forget_unit(&unit.key, &unit.roots);
            Err(Some(why))
        };
        if moved {
            return fail(self, "its drive changed while it was read back".to_owned());
        }
        let stopping = || Err(Some("stopping".to_owned()));
        match finished {
            Ok(true) => {}
            Ok(false) => return stopping(),
            Err(error) => return fail(self, format!("its entries cannot be read: {error:#}")),
        }
        let volume = volume_root(&unit.volume).map_err(|_| None)?;
        let coverage = &self.coverage;
        let checkpoint = Checkpoint {
            volume: unit.key.clone(),
            ..parked.checkpoint.clone()
        };
        let tree = match self.persistence.load_tree(
            &checkpoint,
            Arc::clone(&index),
            volume.clone(),
            || !coverage.scope().cancelled(),
        ) {
            Ok(Some(tree)) => tree,
            Ok(None) => return stopping(),
            Err(error) => return fail(self, format!("its file names cannot be read: {error:#}")),
        };
        let still = self.attached.holds(&unit.volume)
            && volume_identity(&unit.volume, false).is_ok_and(|again| {
                saved_volume_is(
                    parked.note.volume.as_ref(),
                    parked.checkpoint.root_id,
                    &again,
                ) == Verdict::Same
            });
        if !still {
            return fail(self, "its drive changed while it was read back".to_owned());
        }
        self.staged.insert(
            unit.key.clone(),
            Staged {
                fingerprint: parked.note.volume.clone().or_else(|| Fingerprint::of(&now)),
                saved_root_id: parked.checkpoint.root_id,
                parked: Some(parked.path.clone()),
            },
        );
        log::info(&format!(
            "{loaded} entries of {} back from where it was parked in {:.1?}",
            unit.volume.display(),
            started.elapsed()
        ));
        let fingerprint = parked.note.volume.clone().or_else(|| Fingerprint::of(&now));
        if let Ok(mut state) = self.shared.write() {
            state.set_fingerprint(&unit.key, fingerprint);
        }
        self.persistence.release(&unit.key);
        self.unloaded.remove(&unit.key);
        Ok(VolumeJournal::resumed(volume, &checkpoint, tree))
    }

    pub(super) fn removal_told(&mut self, root: &Path, phase: Phase) {
        let Some(unit) = unit_of(&self.units, root).cloned() else {
            return;
        };
        if phase == Phase::Gone {
            self.being_removed.insert(unit.key.clone());
        }
        if self.held.insert(unit.key.clone()) {
            log::info(&format!(
                "{} is being removed; it is not read until the drive polls tell what became of it",
                unit.volume.display()
            ));
        }
        if let Ok(mut state) = self.shared.write() {
            state.await_probe(&unit.key);
        }
        self.next_drive_poll = Instant::now();
    }

    fn recover_removals(&mut self) {
        let back: Vec<Unit> = self
            .units
            .iter()
            .filter(|unit| {
                (self.being_removed.contains(&unit.key) || self.watches.stayed(&unit.roots))
                    && self.attached.holds(&unit.volume)
            })
            .cloned()
            .collect();
        for unit in back {
            let removed = self.being_removed.remove(&unit.key);
            log::info(&format!(
                "{} {}; it is watched again and scanned",
                unit.volume.display(),
                if removed {
                    "is back"
                } else {
                    "was not removed after all"
                }
            ));
            self.watches.renew(&unit.roots, &self.shared);
            self.held.insert(unit.key.clone());
            if let Ok(mut state) = self.shared.write() {
                state.await_probe(&unit.key);
            }
        }
    }

    fn remounted(&mut self, volume: &Path, journals: &[VolumeJournal]) -> Option<Plan> {
        let back: Vec<Unit> = self
            .units
            .iter()
            .filter(|unit| unit.is_on(volume) && !self.unverified.contains_key(&unit.key))
            .cloned()
            .collect();
        let scan: BTreeSet<String> = back
            .into_iter()
            .filter(|unit| self.has_to_be_scanned(unit, journals))
            .map(|unit| unit.key)
            .collect();
        (!scan.is_empty()).then_some(Plan::Units(scan))
    }

    fn has_to_be_scanned(&mut self, unit: &Unit, journals: &[VolumeJournal]) -> bool {
        let journal = journals
            .iter()
            .find(|journal| VolumeJournal::volume_key(journal.volume()) == unit.key);
        if let Some(journal) = journal {
            self.unreachable_journals.remove(&unit.key);
            let continues =
                query_usn_journal(&unit.volume).is_ok_and(|current| journal.continued_by(&current));
            if !continues {
                log::info(&format!(
                    "{} is back, but its change journal does not hold every change \
                     since; it is scanned",
                    unit.volume.display()
                ));
            }
            return !continues;
        }
        log::info(&format!(
            "{} may have been away; it is watched anew and scanned",
            unit.volume.display()
        ));
        for root in &unit.roots {
            self.watches.rearm(root);
        }
        true
    }
}
