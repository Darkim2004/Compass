use super::config::Roots;
use super::delta::{rescan_into, settle_unreached, Delta};
use super::drives::{Attached, Change, Fingerprint, Found, Verdict, DRIVE_POLL_INTERVAL};
use super::journal::{record_journal_counts, replay_journal, Interrupted, VolumeJournal};
use super::journal_creation::{JournalMaker, JOURNAL_DELTA, JOURNAL_MAXIMUM};
use super::parked;
use super::persistence::{commit_delta, Persistence, Saved, UnitNote, UnitNotes};
use super::removal::{final_path, Phase};
use super::scope::{identity, path_eq, path_is_under, OwnedScope, Scope};
use super::seed::{scan_units, Rebuild};
use super::state::{write_index, IndexCell, SharedState, State, JOURNAL_READ_ISSUE, REPLAY_ISSUE};
use super::units::{exclusions_of, unit_of, Unit};
use super::watch::{watch_targets, WatchSet, WatchSignal};
use crate::log;
use anyhow::{Context, Result};
use compass_core::condition::code;
use compass_core::{Checkpoint, Condition};
use compass_windows::{
    create_usn_journal, mount, query_usn_cursor, query_usn_journal, unreadable, volume_identity,
    volume_root, JournalState, Mount, UsnCursor, UsnJournal, VolumeIdentity,
};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

const RESCAN_INTERVAL: Duration = Duration::from_secs(15 * 60);
const JOURNAL_POLL_INTERVAL: Duration = Duration::from_secs(2);
const MAX_JOURNAL_READS_PER_POLL: usize = 64;

pub(super) type ScanSignal = mpsc::Sender<ScanTrigger>;

#[derive(Debug)]
pub(super) enum ScanTrigger {
    Full,
}

#[allow(clippy::too_many_arguments)] // Hands the worker its channels and configuration.
pub(super) fn start_scanner(
    shared: SharedState,
    persistence: Persistence,
    scan_rx: mpsc::Receiver<ScanTrigger>,
    roots: Roots,
    exclusions: Vec<PathBuf>,
    data_directory: PathBuf,
    ntfs_enabled: bool,
    create_journals: bool,
    stop: Arc<AtomicBool>,
) -> Result<thread::JoinHandle<()>> {
    let (mut watches, watch_rx) = WatchSet::new(data_directory.clone());
    let (attached, units) = Attached::start(roots, ntfs_enabled);
    let roots: Vec<PathBuf> = units.iter().flat_map(|unit| unit.roots.clone()).collect();
    let initial_targets: Vec<PathBuf> = roots
        .iter()
        .filter(|root| {
            !ntfs_enabled
                || volume_root(root)
                    .and_then(|volume| query_usn_cursor(&volume))
                    .is_err()
        })
        .cloned()
        .collect();
    watches.sync(&initial_targets, &shared);
    if let Ok(mut state) = shared.write() {
        state.set_units(units.clone());
        state.set_missing(attached.missing_conditions());
    }
    let thread = thread::Builder::new()
        .name("compass-scanner".into())
        .spawn(move || {
            let _ = std::fs::remove_file(data_directory.join("usn-cursors.json"));
            let mut persistence = persistence;
            let Some(mut plan) = plan_start(
                &mut persistence,
                &units,
                &exclusions,
                ntfs_enabled,
                &StartProbe::of(&attached),
                &stop,
            ) else {
                return;
            };
            let stop_requested = Arc::clone(&stop);
            let fingerprints = &plan.fingerprints;
            let changed = std::cell::RefCell::new(BTreeSet::new());
            let still = |unit: &Unit| {
                let still = still_its_volume(unit, fingerprints.get(&unit.key));
                if !still {
                    changed.borrow_mut().insert(unit.key.clone());
                }
                still
            };
            if !persistence.load_into(&shared, &units, &mut plan.resuming, still, || {
                !stop_requested.load(Ordering::SeqCst)
            }) {
                return;
            }
            plan.changed = changed.into_inner();
            let coverage = OwnedScope {
                roots,
                exclusions,
                stop,
            };
            let mut scanner = Scanner {
                shared,
                persistence,
                coverage,
                units,
                data_directory,
                ntfs_enabled,
                create_journals,
                watches,
                scan_rx,
                watch_rx,
                unreadable: UnreadableRetry::default(),
                attached,
                unreachable_journals: BTreeSet::new(),
                next_drive_poll: Instant::now() + DRIVE_POLL_INTERVAL,
                parked_unit_resumed: false,
                held: BTreeSet::new(),
                being_removed: BTreeSet::new(),
                unloaded: BTreeSet::new(),
                held_back_reasons: Vec::new(),
                unverified: BTreeMap::new(),
                undecided: BTreeSet::new(),
                waiting_arrivals: Vec::new(),
                staged: BTreeMap::new(),
                caught_up: BTreeSet::new(),
            };
            let (journals, scan) = scanner.resume(plan);
            if scanner.stopping() {
                return;
            }
            scanner_loop(scanner, journals, scan);
        })
        .context("start scan worker")?;
    Ok(thread)
}

struct Scanner {
    shared: SharedState,
    persistence: Persistence,
    coverage: OwnedScope,
    units: Vec<Unit>,
    data_directory: PathBuf,
    ntfs_enabled: bool,
    create_journals: bool,
    watches: WatchSet,
    scan_rx: mpsc::Receiver<ScanTrigger>,
    watch_rx: mpsc::Receiver<WatchSignal>,
    unreadable: UnreadableRetry,
    attached: Attached,
    unreachable_journals: BTreeSet<String>,
    next_drive_poll: Instant,
    parked_unit_resumed: bool,
    held: BTreeSet<String>,
    being_removed: BTreeSet<String>,
    unloaded: BTreeSet<String>,
    held_back_reasons: Vec<String>,
    unverified: BTreeMap<String, Instant>,
    undecided: BTreeSet<String>,
    waiting_arrivals: Vec<PathBuf>,
    staged: BTreeMap<String, Staged>,
    caught_up: BTreeSet<String>,
}

#[derive(Clone, Debug)]
struct Staged {
    fingerprint: Option<Fingerprint>,
    saved_root_id: u64,
    parked: Option<PathBuf>,
}

const UNVERIFIED_PATIENCE: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Plan {
    All,
    Units(BTreeSet<String>),
}

impl Plan {
    fn covers(&self, key: &str) -> bool {
        match self {
            Plan::All => true,
            Plan::Units(keys) => keys.contains(key),
        }
    }

    fn reads_all(&self, units: &[Unit]) -> bool {
        units.iter().all(|unit| self.covers(&unit.key))
    }

    fn add(plan: &mut Option<Plan>, more: Plan) {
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

#[derive(Debug)]
struct Unconfirmed;

impl std::fmt::Display for Unconfirmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the journal's volume could not be confirmed on its letter")
    }
}

impl std::error::Error for Unconfirmed {}

#[derive(Default)]
struct UnreadableRetry {
    next_retry: HashMap<String, Instant>,
}

const UNREADABLE_FIRST_RETRY: Duration = Duration::from_secs(60 * 60);
const UNREADABLE_LATER_RETRIES: Duration = Duration::from_secs(24 * 60 * 60);

impl UnreadableRetry {
    fn due(&mut self, unreadable: &[(String, String)], now: Instant) -> Vec<(String, String)> {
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

    fn retried(&mut self, key: &str, still: bool, now: Instant) {
        if !still {
            self.next_retry.remove(key);
        } else if let Some(at) = self.next_retry.get_mut(key) {
            *at = now + UNREADABLE_LATER_RETRIES;
        }
    }
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

const RESUME_FORMAT: u32 = 3;

fn scope_note(unit: &Unit, exclusions: &[PathBuf], ntfs_enabled: bool) -> String {
    let list = |paths: &mut dyn Iterator<Item = &PathBuf>| {
        let mut keys: Vec<String> = paths.map(|path| identity(path)).collect();
        keys.sort();
        keys.join("\n")
    };
    format!(
        "format {RESUME_FORMAT}\nntfs {ntfs_enabled}\nroots\n{}\nexclusions\n{}",
        list(&mut unit.roots.iter()),
        list(&mut exclusions_of(unit, exclusions).into_iter())
    )
}

fn unit_notes(
    units: &[Unit],
    exclusions: &[PathBuf],
    ntfs_enabled: bool,
    state: &State,
    journals: &[VolumeJournal],
) -> UnitNotes {
    let due = state.due();
    units
        .iter()
        .map(|unit| {
            let journaled = journals.iter().any(|journal| {
                VolumeJournal::volume_key(journal.volume()) == unit.key && !journal.has_unresolved()
            });
            let note = UnitNote {
                scope: scope_note(unit, exclusions, ntfs_enabled),
                resumable: ntfs_enabled && journaled && !due.covers(&unit.key),
                volume: state.fingerprint(&unit.key).cloned(),
            };
            (unit.key.clone(), note)
        })
        .collect()
}

impl Scanner {
    fn stopping(&self) -> bool {
        self.coverage.scope().cancelled()
    }

    fn journaled(&self, unit: &Unit, journals: &[VolumeJournal]) -> bool {
        self.ntfs_enabled
            && journals
                .iter()
                .any(|journal| VolumeJournal::volume_key(journal.volume()) == unit.key)
    }

    fn watched(&self, journals: &[VolumeJournal]) -> Option<Plan> {
        let keys: BTreeSet<String> = self
            .units
            .iter()
            .filter(|unit| !self.journaled(unit, journals))
            .map(|unit| unit.key.clone())
            .collect();
        (!keys.is_empty()).then_some(Plan::Units(keys))
    }

    fn reads(&self, plan: &Plan, path: &Path) -> bool {
        match plan {
            Plan::All => true,
            Plan::Units(_) => unit_of(&self.units, path).is_some_and(|unit| plan.covers(&unit.key)),
        }
    }

    fn resume(&mut self, plan: StartPlan) -> (Vec<VolumeJournal>, Option<Plan>) {
        let until = Instant::now() + UNVERIFIED_PATIENCE;
        self.unverified = plan
            .unverified
            .iter()
            .map(|key| (key.clone(), until))
            .collect();
        if !self.unverified.is_empty() {
            self.next_drive_poll = Instant::now();
            if let Ok(mut state) = self.shared.write() {
                for key in self.unverified.keys() {
                    state.await_probe(key);
                }
            }
        }
        let (indexed, undecided): (BTreeSet<String>, BTreeSet<String>) = self
            .persistence
            .kept()
            .cloned()
            .partition(|key| self.units.iter().any(|unit| unit.key == *key));
        self.unloaded = indexed;
        self.undecided = undecided;
        if !self.undecided.is_empty() {
            self.next_drive_poll = Instant::now();
        }
        for key in &plan.changed {
            self.hold_changed(key, plan.fingerprints.get(key));
        }
        if !self.ntfs_enabled {
            return (Vec::new(), Some(Plan::All));
        }
        let started = Instant::now();
        let Ok(index) = self.shared.read().map(|state| state.index_cell()) else {
            return (Vec::new(), Some(Plan::All));
        };
        let Some(saved) = self.persistence.saved() else {
            return (Vec::new(), Some(Plan::All));
        };
        let mut journals = Vec::new();
        let mut rest = BTreeSet::new();
        let mut failed = Vec::new();
        let mut changed = Vec::new();
        for unit in &self.units {
            if !plan.resuming.contains(&unit.key) {
                if !self.unverified.contains_key(&unit.key) && !self.held.contains(&unit.key) {
                    rest.insert(unit.key.clone());
                }
                continue;
            }
            let note = scope_note(unit, &self.coverage.exclusions, true);
            match resume_unit(
                &mut self.persistence,
                &saved,
                &index,
                unit,
                &note,
                &self.coverage,
            ) {
                Ok(journal) => journals.push(journal),
                Err(Some(_)) if !still_its_volume(unit, plan.fingerprints.get(&unit.key)) => {
                    log::info(&format!(
                        "{} changed while it was resumed; nothing saved of it is served",
                        unit.volume.display()
                    ));
                    changed.push(unit.key.clone());
                    failed.push(unit.clone());
                }
                Err(Some(reason)) => {
                    log::info(&format!(
                        "not resuming {} from the saved index: {reason}",
                        unit.volume.display()
                    ));
                    rest.insert(unit.key.clone());
                    failed.push(unit.clone());
                }
                Err(None) => return (Vec::new(), None),
            }
        }
        if !failed.is_empty() {
            let mut index = write_index(&index);
            let under_failed = |key: &str| {
                failed.iter().any(|unit| {
                    unit.roots
                        .iter()
                        .any(|root| path_is_under(Path::new(key), root))
                })
            };
            journals.retain(|journal| {
                let key = VolumeJournal::volume_key(journal.volume());
                if !under_failed(&key) {
                    return true;
                }
                index.forget_volume(journal.volume_id());
                rest.insert(key);
                false
            });
            for unit in &failed {
                for root in &unit.roots {
                    index.delete_subtree(&root.to_string_lossy());
                    index.reveal(&root.to_string_lossy());
                }
            }
        }
        for key in &changed {
            if let Some(unit) = self.units.iter().find(|unit| unit.key == *key) {
                self.persistence.keep(unit, &self.units);
            }
            self.hold_changed(key, plan.fingerprints.get(key));
        }
        let departed: Vec<&String> = saved
            .units
            .keys()
            .filter(|key| {
                !self.units.iter().any(|unit| unit.key == **key) && !self.undecided.contains(*key)
            })
            .collect();
        for key in &departed {
            log::info(&format!(
                "{key} is not indexed any more; its saved entries are dropped"
            ));
        }
        if journals.is_empty() {
            return (journals, Some(Plan::All));
        }
        let resumed: Vec<String> = journals
            .iter()
            .map(|journal| VolumeJournal::volume_key(journal.volume()))
            .collect();
        let kept: Vec<Unit> = self
            .units
            .iter()
            .filter(|unit| resumed.contains(&unit.key))
            .cloned()
            .collect();
        let recovery: Vec<Condition> = saved
            .recovery
            .into_iter()
            .filter(|condition| {
                condition
                    .path
                    .as_deref()
                    .is_some_and(|path| unit_of(&kept, Path::new(path)).is_some())
            })
            .collect();
        log::info(&format!(
            "resumed {} of {} volumes from the saved index in {:.1?}; replaying the changes since",
            journals.len(),
            self.units.len(),
            started.elapsed()
        ));
        let targets = watch_targets(&self.coverage.roots, &journals, self.ntfs_enabled);
        self.watches.sync(&targets, &self.shared);
        if let Ok(mut state) = self.shared.write() {
            state.resume(saved.full_scan_unix, recovery, &resumed);
            for key in &resumed {
                state.set_fingerprint(key, plan.fingerprints.get(key).cloned());
            }
        }
        for key in &resumed {
            let root_id = saved
                .checkpoints
                .iter()
                .find(|checkpoint| checkpoint.volume == *key)
                .map_or(0, |checkpoint| checkpoint.root_id);
            self.staged.insert(
                key.clone(),
                Staged {
                    fingerprint: plan.fingerprints.get(key).cloned(),
                    saved_root_id: root_id,
                    parked: plan.unparked.get(key).cloned(),
                },
            );
        }
        let scan = (!rest.is_empty() || !departed.is_empty()).then_some(Plan::Units(rest));
        (journals, scan)
    }

    fn hold_changed(&mut self, key: &str, fingerprint: Option<&Fingerprint>) {
        if !self.units.iter().any(|unit| unit.key == key) {
            return;
        }
        self.unloaded.insert(key.to_owned());
        self.held.insert(key.to_owned());
        if let Ok(mut state) = self.shared.write() {
            state.await_probe(key);
            state.set_fingerprint(key, fingerprint.cloned());
        }
        self.next_drive_poll = Instant::now();
    }

    fn rebuild(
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

    fn unsettled_due(&self) -> (BTreeSet<String>, Vec<PathBuf>) {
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
                unit_notes(&keep, exclusions, self.ntfs_enabled, &state, &kept_journals),
                state
                    .recovery()
                    .into_iter()
                    .filter(|condition| {
                        condition
                            .path
                            .as_deref()
                            .is_some_and(|path| unit_of(&keep, Path::new(path)).is_some())
                    })
                    .collect(),
                state.status().last_full_scan_unix,
            ),
            Err(_) => (UnitNotes::new(), Vec::new(), None),
        };
        let scope_notes = scan
            .iter()
            .map(|unit| {
                (
                    unit.key.clone(),
                    scope_note(unit, exclusions, self.ntfs_enabled),
                )
            })
            .collect();
        let during = watch_targets(&self.coverage.roots, &kept_journals, self.ntfs_enabled);
        self.watches.sync(&during, &self.shared);
        let walked: Vec<PathBuf> = scan.iter().flat_map(|unit| unit.roots.clone()).collect();
        let mut walk = self.watches.begin_walk(&walked, &self.shared);
        let attached = &self.attached;
        let unconfirmed = RefCell::new(BTreeSet::new());
        let skipped = RefCell::new(BTreeSet::new());
        let watches = &self.watches;
        let disturbed = || walk.disturbed();
        let mounted = |root: &Path| match mount(root, false) {
            Mount::Mounted(now) => Some(now),
            Mount::Absent | Mount::Unknown(_) => None,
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
            disturbed: &disturbed,
            admitted: &|unit: &Unit| {
                let admitted = !watches.leaving(&unit.roots);
                if !admitted {
                    skipped.borrow_mut().insert(unit.key.clone());
                }
                admitted
            },
            journal_maker,
        };
        let journals = scan_units(
            &self.shared,
            &mut self.persistence,
            &self.coverage.scope(),
            rebuild,
            self.ntfs_enabled,
            reason,
        )?;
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
        let targets = watch_targets(&self.coverage.roots, &journals, self.ntfs_enabled);
        self.watches.sync_after(&targets, walk, &self.shared);
        Some(journals)
    }

    fn hold_back(&mut self, scan: &mut Option<Plan>) {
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
        let Some(plan) = scan.as_ref() else {
            return;
        };
        let (waiting, rest): (Vec<&Unit>, Vec<&Unit>) = self
            .units
            .iter()
            .filter(|unit| plan.covers(&unit.key))
            .partition(|unit| {
                self.held.contains(&unit.key)
                    || self.attached.missed(&unit.volume)
                    || self.watches.leaving(&unit.roots)
            });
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

    fn due(&self, journals: &[VolumeJournal]) -> Option<Plan> {
        let mut plan = self.watched(journals);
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

    fn retry_unreadable(&mut self, scanning: Option<&Plan>) {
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

    fn apply_watched(&mut self, changed_paths: &[PathBuf]) {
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

    fn take_in(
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

    fn follow_drives(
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
        plan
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

    fn reveal_staged(&mut self, journals: &mut Vec<VolumeJournal>) {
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
                    let targets = watch_targets(&self.coverage.roots, journals, self.ntfs_enabled);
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

    fn depart(&mut self, volume: &Path, journals: &mut Vec<VolumeJournal>) {
        let key = identity(volume);
        let Some(at) = self.units.iter().position(|unit| unit.key == key) else {
            return;
        };
        let unit = self.units.remove(at);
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
        let missing = self.attached.leave(&unit);
        let note = match (&journal, self.shared.read()) {
            (Some(journal), Ok(state)) => unit_notes(
                std::slice::from_ref(&unit),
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
                    note.resumable
                        && note.scope
                            == scope_note(&unit, &self.coverage.exclusions, self.ntfs_enabled)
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
                let removed = state.depart(&unit, journal.map(|j| j.volume_id()), missing);
                self.persistence.report(&mut state);
                removed
            }
            Err(_) => 0,
        };
        let targets = watch_targets(&self.coverage.roots, journals, self.ntfs_enabled);
        self.watches.sync(&targets, &self.shared);
        log::info(&format!(
            "{} was disconnected; its {removed} entries left the index in {:.1?} \
             (the store in {stored:.1?}){}",
            volume.display(),
            started.elapsed(),
            if parked {
                "; kept to resume from if it comes back"
            } else {
                ""
            }
        ));
    }

    fn arrive(&mut self, volume: &Path, journals: &mut Vec<VolumeJournal>) -> Option<Plan> {
        let key = identity(volume);
        if self.units.iter().any(|unit| unit.key == key) {
            return self.remounted(volume, journals);
        }
        let unit = self.attached.join(volume)?;
        self.coverage.roots.extend(unit.roots.iter().cloned());
        self.units.push(unit.clone());
        match self.resume_parked(&unit) {
            Ok(journal) => {
                log::info(&format!(
                    "{} was connected; resumed from where it was parked",
                    volume.display()
                ));
                journals.push(journal);
                self.parked_unit_resumed = true;
                let targets = watch_targets(&self.coverage.roots, journals, self.ntfs_enabled);
                self.watches.sync(&targets, &self.shared);
                None
            }
            Err(why) => {
                log::info(&format!(
                    "{} was connected; it is scanned{}",
                    volume.display(),
                    why.map(|why| format!(" ({why})")).unwrap_or_default()
                ));
                if let Ok(mut state) = self.shared.write() {
                    state.arrive(unit);
                }
                Some(Plan::Units(BTreeSet::from([key])))
            }
        }
    }

    fn resume_parked(&mut self, unit: &Unit) -> std::result::Result<VolumeJournal, Option<String>> {
        if !self.ntfs_enabled {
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
        if let Some(why) = parked_refusal(unit, &parked, &journal, &now, &self.coverage.exclusions)
        {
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

    fn removal_told(&mut self, root: &Path, phase: Phase) {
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
        let key = identity(volume);
        if self.unverified.contains_key(&key) {
            return None;
        }
        let unit = self.units.iter().find(|unit| unit.key == key)?.clone();
        let scan = Some(Plan::Units(BTreeSet::from([key.clone()])));
        let journal = journals
            .iter()
            .find(|journal| VolumeJournal::volume_key(journal.volume()) == key);
        if let Some(journal) = journal {
            self.unreachable_journals.remove(&key);
            let continues =
                query_usn_journal(&unit.volume).is_ok_and(|current| journal.continued_by(&current));
            return match continues {
                true => None,
                false => {
                    log::info(&format!(
                        "{} is back, but its change journal does not hold every change \
                         since; it is scanned",
                        volume.display()
                    ));
                    scan
                }
            };
        }
        log::info(&format!(
            "{} may have been away; it is watched anew and scanned",
            volume.display()
        ));
        for root in &unit.roots {
            self.watches.rearm(root);
        }
        scan
    }

    fn journal_unreachable(&mut self, journals: &[VolumeJournal], failed: usize) -> bool {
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

    fn batch_unconfirmed(&mut self, journals: &mut Vec<VolumeJournal>, at: usize) {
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
        if let Ok(mut state) = self.shared.write() {
            state.await_probe(&key);
        }
        self.held.insert(key);
        self.next_drive_poll = Instant::now();
    }

    fn journal_failed(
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
                Some(Condition::error(code::JOURNAL_READ_FAILED, reason.clone())),
            );
        }
        (Plan::Units(BTreeSet::from([key])), reason)
    }

    fn rescan_failed(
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
    fn drain_journals(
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
                let (delta, moved) = match replay_journal(journal, &scope, &denied) {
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
                commit_delta(
                    &self.shared,
                    &mut self.persistence,
                    delta,
                    std::slice::from_mut(journal),
                    &self.units,
                );
                pending[at] = moved;
            }
        }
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
        if !more && self.unreachable_journals.is_empty() && self.staged.is_empty() {
            if let Ok(mut state) = self.shared.write() {
                state.set_issue(REPLAY_ISSUE, None);
            }
        }
        Ok(more)
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct StartPlan {
    resuming: BTreeSet<String>,
    fingerprints: BTreeMap<String, Fingerprint>,
    unverified: BTreeSet<String>,
    changed: BTreeSet<String>,
    unparked: BTreeMap<String, PathBuf>,
}

struct StartProbe<'a> {
    found: Box<dyn Fn(&Path) -> Found + 'a>,
    journal: JournalProbe<'a>,
}

type JournalProbe<'a> = Box<dyn Fn(&Path) -> Option<UsnJournal> + 'a>;

impl StartProbe<'_> {
    fn of(attached: &Attached) -> StartProbe<'_> {
        StartProbe {
            found: Box::new(|root| attached.found(root)),
            journal: Box::new(|root| query_usn_journal(root).ok()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Standing {
    Here,
    Replaced,
    Gone,
    Unknown,
}

fn standing(note: &UnitNote, checkpoint: Option<&Checkpoint>, found: &Found) -> Standing {
    let now = match found {
        Found::Mounted(now) => now,
        Found::Absent => return Standing::Gone,
        Found::Unclear => return Standing::Unknown,
    };
    match &note.volume {
        Some(saved) => match saved.verdict(now) {
            Verdict::Same => Standing::Here,
            Verdict::Other => Standing::Replaced,
            Verdict::Unknown => Standing::Unknown,
        },
        None => match (checkpoint, &now.journal) {
            (_, JournalState::Unknown(_)) => Standing::Unknown,
            (Some(saved), JournalState::Active(journal))
                if *journal == saved.journal_id && now.root_id == saved.root_id =>
            {
                Standing::Here
            }
            _ => Standing::Replaced,
        },
    }
}

fn plan_start(
    persistence: &mut Persistence,
    units: &[Unit],
    exclusions: &[PathBuf],
    ntfs_enabled: bool,
    probe: &StartProbe<'_>,
    stop: &AtomicBool,
) -> Option<StartPlan> {
    let stopping = || stop.load(Ordering::SeqCst);
    let now = now_unix();
    let mut plan = StartPlan::default();
    if ntfs_enabled {
        persistence.prune_parked(now);
    }
    let mut here = BTreeSet::new();
    if let Some(saved) = persistence.saved() {
        for (key, note) in &saved.units {
            if stopping() {
                return None;
            }
            if !parked::is_drive_key(key) {
                here.insert(key.clone());
                continue;
            }
            let volume = parked::volume_of(key);
            let checkpoint = saved.checkpoints.iter().find(|saved| saved.volume == *key);
            let standing = standing(note, checkpoint, &(probe.found)(&volume));
            if standing == Standing::Here {
                here.insert(key.clone());
                continue;
            }
            let parks = ntfs_enabled && note.resumable && checkpoint.is_some();
            let roots = std::slice::from_ref(&volume);
            let parked = parks
                && match standing {
                    Standing::Unknown => {
                        persistence.park_unit_keeping(key, roots, note, now, units)
                    }
                    _ => persistence.park_unit(key, roots, note, now),
                };
            if parks && standing == Standing::Unknown && units.iter().any(|unit| unit.key == *key) {
                plan.unverified.insert(key.clone());
            }
            if parked {
                log::info(&format!(
                    "{}: {}; what was saved of it is kept to resume from",
                    volume.display(),
                    match standing {
                        Standing::Replaced => "another volume is on its letter",
                        Standing::Gone => "it is not here",
                        _ => "who is on its letter cannot be told now",
                    }
                ));
            } else if standing == Standing::Replaced {
                persistence.forget_unit(key, std::slice::from_ref(&volume));
                log::info(&format!(
                    "another volume is on {}; what was saved of the one before is dropped",
                    volume.display()
                ));
            }
        }
    }
    for unit in units {
        if stopping() {
            return None;
        }
        if !ntfs_enabled || here.contains(&unit.key) || plan.unverified.contains(&unit.key) {
            continue;
        }
        let Found::Mounted(found) = (probe.found)(&unit.volume) else {
            continue;
        };
        let (Some(journal), Ok(volume)) =
            ((probe.journal)(&unit.volume), volume_root(&unit.volume))
        else {
            continue;
        };
        let fingerprint = Fingerprint::of(&found);
        let Some(parked) =
            persistence.find_parked(&unit.key, journal.journal_id, fingerprint.as_ref(), now)
        else {
            continue;
        };
        if let Some(why) = parked_refusal(unit, &parked, &journal, &found, exclusions) {
            log::info(&format!(
                "{} is back, but not resumed from where it was parked: {why}",
                unit.volume.display()
            ));
            continue;
        }
        let note = parked_note_on(&parked, unit);
        match persistence.unpark(&parked, std::slice::from_ref(&volume), &unit.key, &note) {
            Ok(()) => {
                log::info(&format!(
                    "{} is back{}; what was parked of it is resumed from",
                    unit.volume.display(),
                    moved_from(&parked, unit)
                ));
                here.insert(unit.key.clone());
                plan.unparked.insert(unit.key.clone(), parked.path.clone());
            }
            Err(error) => log::info(&format!(
                "{} is back, but what was parked of it cannot be read back: {error:#}",
                unit.volume.display()
            )),
        }
    }
    if ntfs_enabled {
        persistence.prune_parked(now);
    }
    let saved = persistence.saved();
    for unit in units {
        if stopping() {
            return None;
        }
        let found = (probe.found)(&unit.volume);
        let resumable = match &saved {
            _ if !ntfs_enabled => Err("the foreground host does not resume"),
            None => Err("nothing was saved that a start can carry on from"),
            _ if !here.contains(&unit.key) => {
                Err("its volume could not be told to be the one saved")
            }
            Some(saved) => start_resumable(saved, unit, exclusions, probe),
        };
        match resumable {
            Ok(()) => {
                plan.resuming.insert(unit.key.clone());
                let fingerprint = saved
                    .as_ref()
                    .and_then(|saved| saved.units.get(&unit.key)?.volume.clone())
                    .or_else(|| match &found {
                        Found::Mounted(now) => Fingerprint::of(now),
                        _ => None,
                    });
                if let Some(fingerprint) = fingerprint {
                    plan.fingerprints.insert(unit.key.clone(), fingerprint);
                }
            }
            Err(why) if !plan.unverified.contains(&unit.key) => log::info(&format!(
                "not resuming {} from the saved index: {why}; it is scanned, and nothing saved of it is served meanwhile",
                unit.volume.display()
            )),
            Err(_) => {}
        }
    }
    Some(plan)
}

fn start_resumable(
    saved: &Saved,
    unit: &Unit,
    exclusions: &[PathBuf],
    probe: &StartProbe<'_>,
) -> std::result::Result<(), &'static str> {
    let note = saved
        .units
        .get(&unit.key)
        .ok_or("it was not indexed before")?;
    if note.scope != scope_note(unit, exclusions, true) {
        return Err("its roots, its exclusions or the version changed");
    }
    if !note.resumable {
        return Err("it was not left complete, or is not followed through a change journal");
    }
    let checkpoint = saved
        .checkpoints
        .iter()
        .find(|saved| saved.volume == unit.key)
        .ok_or("it has no saved journal position")?;
    let journal = (probe.journal)(&unit.volume).ok_or("its change journal cannot be read")?;
    let cursor = UsnCursor {
        journal_id: checkpoint.journal_id,
        next_usn: checkpoint.next_usn,
    };
    if !journal.continues(&cursor) {
        return Err(
            "its change journal was replaced, or no longer holds every change since the save",
        );
    }
    Ok(())
}

fn still_its_volume(unit: &Unit, fingerprint: Option<&Fingerprint>) -> bool {
    fingerprint.is_none_or(|fingerprint| {
        volume_identity(&unit.volume, false)
            .is_ok_and(|now| fingerprint.verdict(&now) == Verdict::Same)
    })
}

fn moved_from(parked: &parked::Parked, unit: &Unit) -> String {
    if parked.checkpoint.volume == unit.key {
        String::new()
    } else {
        format!(
            ", moved from {}",
            parked::volume_of(&parked.checkpoint.volume).display()
        )
    }
}

fn parked_note_on(parked: &parked::Parked, unit: &Unit) -> UnitNote {
    UnitNote {
        scope: parked::scope_on(&parked.note.scope, &parked.checkpoint.volume, &unit.key),
        ..parked.note.clone()
    }
}

fn saved_volume_is(
    fingerprint: Option<&Fingerprint>,
    root_id: u64,
    now: &VolumeIdentity,
) -> Verdict {
    match fingerprint {
        Some(saved) => saved.verdict(now),
        None if now.root_id == root_id => Verdict::Same,
        None => Verdict::Other,
    }
}

fn parked_refusal(
    unit: &Unit,
    parked: &parked::Parked,
    journal: &UsnJournal,
    now: &VolumeIdentity,
    exclusions: &[PathBuf],
) -> Option<&'static str> {
    let cursor = UsnCursor {
        journal_id: parked.checkpoint.journal_id,
        next_usn: parked.checkpoint.next_usn,
    };
    if parked_note_on(parked, unit).scope != scope_note(unit, exclusions, true) {
        Some(if parked.checkpoint.volume == unit.key {
            "its roots, its exclusions or the version changed"
        } else {
            "what is configured on its new letter is not what was on its old one"
        })
    } else if !parked.note.resumable {
        Some("it was not left complete")
    } else if !journal.continues(&cursor) {
        Some("its change journal no longer holds every change since it was parked")
    } else {
        match saved_volume_is(parked.note.volume.as_ref(), parked.checkpoint.root_id, now) {
            Verdict::Same => None,
            Verdict::Other => Some("it is not the volume that was parked"),
            Verdict::Unknown => Some("its volume GUID cannot be read now"),
        }
    }
}

fn resume_unit(
    persistence: &mut Persistence,
    saved: &Saved,
    index: &IndexCell,
    unit: &Unit,
    note: &str,
    coverage: &OwnedScope,
) -> std::result::Result<VolumeJournal, Option<&'static str>> {
    let saved_note = saved
        .units
        .get(&unit.key)
        .ok_or(Some("it was not indexed before"))?;
    if saved_note.scope != note {
        return Err(Some("its roots, its exclusions or the version changed"));
    }
    if !saved_note.resumable {
        return Err(Some(
            "it was not left complete, or is not followed through a change journal",
        ));
    }
    let volume = volume_root(&unit.volume).map_err(|_| Some("it is not a local volume"))?;
    let checkpoint = saved
        .checkpoints
        .iter()
        .find(|saved| saved.volume == unit.key)
        .ok_or(Some("it has no saved journal position"))?;
    let cursor = UsnCursor {
        journal_id: checkpoint.journal_id,
        next_usn: checkpoint.next_usn,
    };
    let journal =
        query_usn_journal(&volume).map_err(|_| Some("its change journal cannot be read"))?;
    if !journal.continues(&cursor) {
        return Err(Some(
            "its change journal was replaced, or no longer holds every change since the save",
        ));
    }
    let now = volume_identity(&volume, false).map_err(|_| Some("its root cannot be read"))?;
    if saved_volume_is(saved_note.volume.as_ref(), checkpoint.root_id, &now) != Verdict::Same {
        return Err(Some("it is not the volume that was indexed"));
    }
    let tree = persistence
        .load_tree(checkpoint, Arc::clone(index), volume.clone(), || {
            !coverage.scope().cancelled()
        })
        .map_err(|_| Some("its saved file names cannot be read"))?
        .ok_or(None)?;
    Ok(VolumeJournal::resumed(volume, checkpoint, tree))
}

fn caught_up(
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

fn scanner_loop(mut scanner: Scanner, resumed: Vec<VolumeJournal>, scan: Option<Plan>) {
    let mut next_periodic = Instant::now() + RESCAN_INTERVAL;
    let mut next_journal_poll = Instant::now();
    let mut scan = scan;
    let mut journals = resumed;
    let mut catching_up = !journals.is_empty();
    loop {
        if scanner.stopping() {
            return;
        }
        let wait = if scan.is_some() || catching_up {
            Duration::ZERO
        } else {
            Duration::from_millis(200)
        };
        match scanner.scan_rx.recv_timeout(wait) {
            Ok(ScanTrigger::Full) => Plan::add(&mut scan, Plan::All),
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        while matches!(scanner.scan_rx.try_recv(), Ok(ScanTrigger::Full)) {
            Plan::add(&mut scan, Plan::All);
        }
        let changes = (Instant::now() >= scanner.next_drive_poll).then(|| {
            scanner.next_drive_poll = Instant::now() + DRIVE_POLL_INTERVAL;
            scanner.attached.poll()
        });
        let (rescan_reasons, mut changed_paths) =
            scanner.take_in(changes, &mut journals, &mut scan);
        if std::mem::take(&mut scanner.parked_unit_resumed) {
            catching_up = true;
        }
        changed_paths.retain(|path| {
            !path_is_under(path, &scanner.data_directory)
                && unit_of(&scanner.units, path)
                    .is_some_and(|unit| !scanner.unverified.contains_key(&unit.key))
        });
        if let Some(Plan::Units(keys)) = &mut scan {
            // Only a plan whose units all left is dropped: one asking for none is a rebuild
            // that leaves out what belongs to no unit.
            let asked = !keys.is_empty();
            keys.retain(|key| scanner.units.iter().any(|unit| unit.key == *key));
            if asked && keys.is_empty() {
                scan = None;
            }
        }
        if Instant::now() >= next_periodic {
            next_periodic = Instant::now() + RESCAN_INTERVAL;
            if let Some(due) = scanner.due(&journals) {
                Plan::add(&mut scan, due);
            }
            scanner.retry_unreadable(scan.as_ref());
            scanner.persistence.prune_parked(now_unix());
        }
        scanner.hold_back(&mut scan);
        if let Some(plan) = scan.take() {
            changed_paths.retain(|path| !scanner.reads(&plan, path));
            if plan.reads_all(&scanner.units) {
                next_periodic = Instant::now() + RESCAN_INTERVAL;
            }
            let mut rescan_reasons = rescan_reasons;
            rescan_reasons.append(&mut scanner.held_back_reasons);
            let reason = (!rescan_reasons.is_empty()).then(|| rescan_reasons.join("; "));
            match scanner.rebuild(plan, std::mem::take(&mut journals), reason) {
                Some(fresh) => journals = fresh,
                None => return,
            }
            next_journal_poll = Instant::now();
        }
        if !journals.is_empty() && (catching_up || Instant::now() >= next_journal_poll) {
            next_journal_poll = Instant::now() + JOURNAL_POLL_INTERVAL;
            let drained = scanner.drain_journals(&mut journals);
            // A buffer cut short by the stop changed the live tree uncommitted: save nothing after it.
            if scanner.stopping() {
                return;
            }
            match drained {
                Ok(more) => {
                    catching_up = more;
                    scanner.reveal_staged(&mut journals);
                    if !more && scanner.unreachable_journals.is_empty() && scanner.staged.is_empty()
                    {
                        if let Ok(mut state) = scanner.shared.write() {
                            state.set_issue(REPLAY_ISSUE, None);
                        }
                    }
                }
                Err((more, failures)) => {
                    catching_up = more;
                    let mut rescan = None;
                    let mut reasons = Vec::new();
                    // Last first: removing a journal keeps the positions of the earlier ones.
                    for (failed, err) in failures.into_iter().rev() {
                        if err.is::<Unconfirmed>() {
                            scanner.batch_unconfirmed(&mut journals, failed);
                        } else if !scanner.journal_unreachable(&journals, failed) {
                            let (plan, reason) =
                                scanner.journal_failed(&mut journals, failed, &err);
                            Plan::add(&mut rescan, plan);
                            reasons.push(reason);
                        }
                    }
                    scanner.reveal_staged(&mut journals);
                    if let Some(plan) = rescan {
                        let reason = reasons.join("; ");
                        match scanner.rescan_failed(plan, reason, std::mem::take(&mut journals)) {
                            Some(fresh) => journals = fresh,
                            None => return,
                        }
                        catching_up = !journals.is_empty();
                        next_journal_poll = Instant::now();
                    }
                }
            }
        }
        if journals.is_empty() {
            catching_up = false;
            let replaying = scanner
                .shared
                .read()
                .is_ok_and(|state| state.is_replaying());
            if replaying && scanner.staged.is_empty() {
                if let Ok(mut state) = scanner.shared.write() {
                    state.set_issue(REPLAY_ISSUE, None);
                }
            }
        }
        if !changed_paths.is_empty() {
            scanner.apply_watched(&changed_paths);
        }
        let (units, exclusions, ntfs_enabled) = (
            &scanner.units,
            &scanner.coverage.exclusions,
            scanner.ntfs_enabled,
        );
        scanner
            .persistence
            .retry_snapshot(&scanner.shared, &mut journals, |state, journals| {
                unit_notes(units, exclusions, ntfs_enabled, state, journals)
            });
    }
}

fn unsettled_reason(roots: &[PathBuf]) -> String {
    let roots: Vec<String> = roots
        .iter()
        .map(|root| root.display().to_string())
        .collect();
    format!(
        "walked again after a time its watch lost changes or could not be armed: {}",
        roots.join(", ")
    )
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

#[cfg(test)]
mod tests;
