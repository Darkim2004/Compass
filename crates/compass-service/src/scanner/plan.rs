use super::{scope_note, unit_notes, Scanner};
use crate::journal::VolumeJournal;
use crate::journal_creation::{JournalMaker, JOURNAL_DELTA, JOURNAL_MAXIMUM};
use crate::log;
use crate::persistence::UnitNotes;
use crate::platform::final_path;
use crate::scope::path_eq;
use crate::seed::{scan_units, Rebuild, APPEND_LIMIT};
use crate::units::{nested_in, unit_of, Unit};
use crate::watch::watch_targets;
use compass_windows::{create_usn_journal, mount, Mount};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Plan {
    All,
    Units(BTreeSet<String>),
}

impl Plan {
    pub(super) fn covers(&self, key: &str) -> bool {
        match self {
            Plan::All => true,
            Plan::Units(keys) => keys.contains(key),
        }
    }

    pub(super) fn reads_all(&self, units: &[Unit]) -> bool {
        units.iter().all(|unit| self.covers(&unit.key))
    }

    pub(super) fn add(plan: &mut Option<Plan>, more: Plan) {
        *plan = Some(match (plan.take(), more) {
            (Some(Plan::Units(mut keys)), Plan::Units(more)) => {
                keys.extend(more);
                Plan::Units(keys)
            }
            (None, more) => more,
            _ => Plan::All,
        });
    }
}

impl Scanner {
    pub(super) fn rebuild(
        &mut self,
        plan: Plan,
        journals: Vec<VolumeJournal>,
        reason: Option<String>,
    ) -> Option<Vec<VolumeJournal>> {
        let mut journals = self.scan_plan(plan, journals, reason)?;
        for _ in 0..self.coverage.roots.len() {
            let (again, roots) = self.unsettled_due();
            let mut follow_up = (!again.is_empty()).then_some(Plan::Units(again));
            self.hold_back(&mut follow_up);
            let Some(Plan::Units(again)) = follow_up else {
                break;
            };
            if again.is_empty() {
                break;
            }
            let reason = unsettled_reason(&roots);
            journals = self.scan_plan(Plan::Units(again), journals, Some(reason))?;
        }
        Some(journals)
    }

    pub(super) fn unsettled_due(&self) -> (BTreeSet<String>, Vec<PathBuf>) {
        let due = self.watches.due(self.watches.now());
        let units: BTreeSet<String> = self
            .units
            .iter()
            .filter(|unit| {
                !self.unverified.contains_key(&unit.key)
                    && unit
                        .roots
                        .iter()
                        .any(|root| due.iter().any(|path| path_eq(path, root)))
            })
            .map(|unit| unit.key.clone())
            .collect();
        (units, due)
    }

    fn scan_plan(
        &mut self,
        plan: Plan,
        journals: Vec<VolumeJournal>,
        reason: Option<String>,
    ) -> Option<Vec<VolumeJournal>> {
        let (scan, keep): (Vec<Unit>, Vec<Unit>) = self
            .units
            .iter()
            .cloned()
            .partition(|unit| plan.covers(&unit.key));
        self.staged.retain(|key, _| !plan.covers(key));
        let kept_journals: Vec<VolumeJournal> = journals
            .into_iter()
            .filter(|journal| {
                let key = VolumeJournal::volume_key(journal.volume());
                keep.iter().any(|unit| unit.key == key)
            })
            .collect();
        let exclusions = &self.coverage.exclusions;
        let (kept_notes, kept_recovery, last_full_scan_unix) = match self.shared.read() {
            Ok(state) => (
                unit_notes(
                    &keep,
                    &self.units,
                    exclusions,
                    self.ntfs_enabled,
                    &state,
                    &kept_journals,
                ),
                state
                    .recovery()
                    .into_iter()
                    .filter(|condition| {
                        condition.path.as_deref().is_some_and(|path| {
                            unit_of(&self.units, Path::new(path))
                                .is_some_and(|unit| !plan.covers(&unit.key))
                        })
                    })
                    .collect(),
                state.last_full_scan_unix(),
            ),
            Err(_) => (UnitNotes::new(), Vec::new(), None),
        };
        let scope_notes = scan
            .iter()
            .map(|unit| {
                (
                    unit.key.clone(),
                    scope_note(unit, &self.units, exclusions, self.ntfs_enabled),
                )
            })
            .collect();
        let during = watch_targets(&self.units, &kept_journals, self.ntfs_enabled);
        if let Ok(mut state) = self.shared.write() {
            state.begin_full_scan(scan.iter().map(|unit| unit.key.clone()).collect());
        }
        self.watches.sync(&during, &self.shared);
        let walked: Vec<PathBuf> = scan.iter().flat_map(|unit| unit.roots.clone()).collect();
        let mut walk = self.watches.begin_walk(&walked, &self.shared);
        let attached = &self.attached;
        let unconfirmed = RefCell::new(BTreeSet::new());
        let skipped = RefCell::new(BTreeSet::new());
        let encrypted = RefCell::new(BTreeMap::new());
        let watches = &self.watches;
        let verify = || watches.verify();
        let disturbed = || walk.disturbed();
        let mounted = |root: &Path| match mount(root, false) {
            Mount::Mounted(now) => Some(now),
            Mount::Absent | Mount::Unknown { .. } => None,
        };
        let create = |guid: &str, serial: u32, proceed: &dyn Fn() -> bool| {
            create_usn_journal(guid, serial, JOURNAL_MAXIMUM, JOURNAL_DELTA, proceed)
        };
        let journal_maker = self.create_journals.then_some(JournalMaker {
            mounted: &mounted,
            final_path: &final_path,
            create: &create,
        });
        let rebuild = Rebuild {
            scan: &scan,
            keep: &keep,
            journals: kept_journals,
            kept_notes,
            kept_recovery,
            scope_notes,
            last_full_scan_unix,
            missing_roots: !self.attached.missing.is_empty(),
            confirmed: &|unit: &Unit| {
                let holds = attached.holds(&unit.volume);
                if !holds {
                    unconfirmed.borrow_mut().insert(unit.key.clone());
                }
                holds
            },
            fingerprint: &|unit: &Unit| attached.fingerprint(&unit.volume),
            verify: &verify,
            disturbed: &disturbed,
            admitted: &|unit: &Unit| {
                let admitted = !watches.leaving(&unit.roots);
                if !admitted {
                    skipped.borrow_mut().insert(unit.key.clone());
                }
                admitted
            },
            encrypted: &|unit: &Unit, found| {
                encrypted.borrow_mut().insert(unit.key.clone(), found);
            },
            journal_maker,
            append_limit: APPEND_LIMIT,
        };
        let journals = scan_units(
            &self.shared,
            &mut self.persistence,
            &self.coverage.scope(),
            rebuild,
            self.ntfs_enabled,
            reason,
        )?;
        self.encrypted.scanned(encrypted.into_inner());
        let persistence = &self.persistence;
        self.unloaded.retain(|key| persistence.is_kept(key));
        let skipped = skipped.into_inner();
        self.unloaded.extend(skipped.iter().cloned());
        let mut unconfirmed = unconfirmed.into_inner();
        unconfirmed.extend(skipped);
        if !unconfirmed.is_empty() {
            let withheld: Vec<PathBuf> = scan
                .iter()
                .filter(|unit| unconfirmed.contains(&unit.key))
                .flat_map(|unit| unit.roots.clone())
                .collect();
            walk.leave_out(&withheld);
            self.held.extend(unconfirmed);
            self.next_drive_poll = Instant::now();
        }
        let targets = watch_targets(&self.units, &journals, self.ntfs_enabled);
        self.watches.sync_after(&targets, walk, &self.shared);
        Some(journals)
    }

    pub(super) fn hold_back(&mut self, scan: &mut Option<Plan>) {
        if let (false, Some(plan)) = (self.unverified.is_empty(), scan.as_ref()) {
            let asked_nothing = *plan == Plan::Units(BTreeSet::new());
            let keys: BTreeSet<String> = self
                .units
                .iter()
                .filter(|unit| plan.covers(&unit.key) && !self.unverified.contains_key(&unit.key))
                .map(|unit| unit.key.clone())
                .collect();
            *scan = (asked_nothing || !keys.is_empty()).then_some(Plan::Units(keys));
        }
        if let Some(Plan::Units(keys)) = scan.as_mut() {
            let nested: Vec<String> = self
                .units
                .iter()
                .filter(|unit| keys.contains(&unit.key))
                .flat_map(|unit| nested_in(unit, &self.units))
                .map(|unit| unit.key.clone())
                .collect();
            keys.extend(nested);
        }
        let Some(plan) = scan.as_ref() else {
            return;
        };
        let must_wait = |unit: &Unit| {
            self.held.contains(&unit.key)
                || self.attached.missed(&unit.volume)
                || self.watches.leaving(&unit.roots)
        };
        let (waiting, rest): (Vec<&Unit>, Vec<&Unit>) = self
            .units
            .iter()
            .filter(|unit| plan.covers(&unit.key))
            .partition(|unit| must_wait(unit) || nested_in(unit, &self.units).any(must_wait));
        if !waiting.is_empty() {
            let rest: BTreeSet<String> = rest.into_iter().map(|unit| unit.key.clone()).collect();
            let waiting: Vec<String> = waiting.into_iter().map(|unit| unit.key.clone()).collect();
            let new: Vec<&String> = waiting
                .iter()
                .filter(|key| !self.held.contains(*key))
                .collect();
            if !new.is_empty() {
                log::info(&format!(
                    "the scan of {} waits for the drive polls",
                    new.iter()
                        .map(|key| key.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            self.held.extend(waiting);
            *scan = (!rest.is_empty()).then_some(Plan::Units(rest));
        }
    }

    pub(super) fn due(&self, journals: &[VolumeJournal]) -> Option<Plan> {
        let mut plan = self.unfollowed(journals);
        match self.shared.read() {
            Ok(state) => {
                let due = state.due();
                if due.all {
                    return Some(Plan::All);
                }
                if !due.units.is_empty() {
                    Plan::add(&mut plan, Plan::Units(due.units));
                }
            }
            Err(_) => return Some(Plan::All),
        }
        plan
    }
}

pub(super) fn unsettled_reason(roots: &[PathBuf]) -> String {
    let roots: Vec<String> = roots
        .iter()
        .map(|root| root.display().to_string())
        .collect();
    format!(
        "walked again after a time its watch lost changes or could not be armed: {}",
        roots.join(", ")
    )
}
