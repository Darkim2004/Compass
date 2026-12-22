use super::watched::unsettled_by;
use super::{Plan, Scanner, MAX_JOURNAL_READS_PER_POLL};
use crate::log;
use crate::windows::journal::{record_journal_counts, replay_journal, Interrupted, VolumeJournal};
use crate::windows::parked::volume_of;
use crate::windows::persistence::commit_delta;
use crate::windows::state::{JOURNAL_READ_ISSUE, REPLAY_ISSUE};
use crate::windows::units::UnitScope;
use compass_core::condition::code;
use compass_core::Condition;
use compass_windows::volume_identity;
use std::collections::{BTreeSet, HashSet};
use std::time::Instant;

#[derive(Debug)]
pub(super) struct Unconfirmed;

impl std::fmt::Display for Unconfirmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the journal's volume could not be confirmed on its letter")
    }
}

impl std::error::Error for Unconfirmed {}

impl Scanner {
    pub(super) fn journal_unreachable(
        &mut self,
        journals: &[VolumeJournal],
        failed: usize,
    ) -> bool {
        let volume = journals[failed].volume();
        let why = if volume_identity(volume, false).is_err() {
            "the drive seems to be gone"
        } else if self.attached.replaced(volume) {
            "another volume is on its letter"
        } else {
            return false;
        };
        log::info(&format!(
            "the change journal of {} cannot be read: {why}",
            volume.display()
        ));
        self.unreachable_journals
            .insert(VolumeJournal::volume_key(volume));
        self.next_drive_poll = Instant::now();
        true
    }

    pub(super) fn batch_unconfirmed(&mut self, journals: &mut Vec<VolumeJournal>, at: usize) {
        let journal = journals.remove(at);
        let key = VolumeJournal::volume_key(journal.volume());
        log::info(&format!(
            "{} changed while its journal was read; the volume is scanned if it is still there",
            journal.volume().display()
        ));
        self.unreachable_journals.remove(&key);
        if let Some(unit) = self.units.iter().find(|unit| unit.key == key) {
            self.persistence.keep(unit, &self.units);
        }
        self.await_probe(&key);
    }

    pub(super) fn journal_failed(
        &self,
        journals: &mut Vec<VolumeJournal>,
        failed: usize,
        err: &anyhow::Error,
    ) -> (Plan, String) {
        let journal = journals.remove(failed);
        let key = VolumeJournal::volume_key(journal.volume());
        let reason = format!(
            "USN journal replay failed; {} rescanned: {err:#}",
            journal.volume().display()
        );
        if let Ok(mut state) = self.shared.write() {
            state.set_issue(
                format!("{JOURNAL_READ_ISSUE}{key}"),
                Some(
                    Condition::error(code::JOURNAL_READ_FAILED, reason.clone())
                        .with_path(journal.volume().display().to_string()),
                ),
            );
        }
        (Plan::Units(BTreeSet::from([key])), reason)
    }

    pub(super) fn rescan_failed(
        &mut self,
        plan: Plan,
        reason: String,
        journals: Vec<VolumeJournal>,
    ) -> Option<Vec<VolumeJournal>> {
        let mut now = Some(plan);
        self.hold_back(&mut now);
        self.held_back_reasons.push(reason);
        let Some(plan) = now else {
            return Some(journals);
        };
        let reason = std::mem::take(&mut self.held_back_reasons).join("; ");
        self.rebuild(plan, journals, Some(reason))
    }

    #[allow(clippy::type_complexity)]
    pub(super) fn drain_journals(
        &mut self,
        journals: &mut [VolumeJournal],
    ) -> std::result::Result<bool, (bool, Vec<(usize, anyhow::Error)>)> {
        let scope = self.coverage.scope();
        let mut pending: Vec<bool> = journals
            .iter()
            .map(|journal| {
                !self
                    .unreachable_journals
                    .contains(&VolumeJournal::volume_key(journal.volume()))
            })
            .collect();
        let mut failures = Vec::new();
        let mut unsettled = Vec::new();
        for _ in 0..MAX_JOURNAL_READS_PER_POLL {
            if scope.cancelled() || !pending.contains(&true) {
                break;
            }
            for (at, journal) in journals.iter_mut().enumerate() {
                if scope.cancelled() {
                    break;
                }
                if !pending[at] {
                    continue;
                }
                let denied: HashSet<String> = match self.shared.read() {
                    Ok(state) => state
                        .unreadable_paths()
                        .into_iter()
                        .map(|(key, _)| key)
                        .collect(),
                    Err(_) => HashSet::new(),
                };
                let key = VolumeJournal::volume_key(journal.volume());
                let Some(unit) = self.units.iter().find(|unit| unit.key == key) else {
                    pending[at] = false;
                    continue;
                };
                let own = UnitScope::of(unit, &self.units, &scope);
                let (delta, moved) = match replay_journal(journal, &own.scope(), &denied) {
                    Ok(read) => read,
                    Err(error) if error.is::<Interrupted>() => return Ok(true),
                    Err(error) => {
                        failures.push((at, error));
                        pending[at] = false;
                        continue;
                    }
                };
                if (moved || !delta.is_empty()) && !self.attached.holds(journal.volume()) {
                    failures.push((at, anyhow::Error::new(Unconfirmed)));
                    pending[at] = false;
                    continue;
                }
                unsettled.extend(unsettled_by(&delta, unit, &self.units));
                commit_delta(
                    &self.shared,
                    &mut self.persistence,
                    delta,
                    std::slice::from_mut(journal),
                    &self.units,
                    &unit.key,
                );
                pending[at] = moved;
            }
        }
        self.scan_again(unsettled);
        let failed: Vec<usize> = failures.iter().map(|(at, _)| *at).collect();
        self.caught_up = caught_up(
            journals
                .iter()
                .map(|journal| VolumeJournal::volume_key(journal.volume())),
            &pending,
            &failed,
            &self.unreachable_journals,
        );
        record_journal_counts(
            &self.shared,
            journals
                .iter()
                .enumerate()
                .filter(|(at, _)| !failed.contains(at))
                .map(|(_, journal)| journal),
        );
        let more = pending.contains(&true);
        if !failures.is_empty() {
            failures.sort_by_key(|(at, _)| *at);
            return Err((more, failures));
        }
        if !more {
            self.settle_replay();
        }
        Ok(more)
    }

    pub(super) fn note_caught_up(&self, began: i64) {
        let served = self
            .caught_up
            .iter()
            .filter(|key| !self.staged.contains_key(*key) && !self.held.contains(*key));
        if let Ok(mut state) = self.shared.write() {
            state.note_caught_up(served, began);
        }
    }

    pub(super) fn settle_replay(&self) {
        let waits = self
            .unreachable_journals
            .iter()
            .chain(self.staged.keys())
            .any(|key| self.can_replay(key));
        if waits {
            return;
        }
        if let Ok(mut state) = self.shared.write() {
            state.set_issue(REPLAY_ISSUE, None);
        }
    }

    pub(super) fn can_replay(&self, key: &str) -> bool {
        !self.attached.is_unreadable(&volume_of(key))
    }
}

pub(super) fn caught_up(
    keys: impl Iterator<Item = String>,
    pending: &[bool],
    failed: &[usize],
    unreachable_journals: &BTreeSet<String>,
) -> BTreeSet<String> {
    keys.zip(pending)
        .enumerate()
        .filter(|(at, (key, more))| {
            !**more && !failed.contains(at) && !unreachable_journals.contains(key)
        })
        .map(|(_, (key, _))| key)
        .collect()
}
