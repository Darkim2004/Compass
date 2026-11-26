//! The indexing worker: full scans, journal polling and watcher updates.

use super::config::Roots;
use super::delta::{rescan_into, Delta};
use super::drives::{Attached, Change, DRIVE_POLL_INTERVAL};
use super::journal::{record_journal_counts, replay_journal, VolumeJournal};
use super::parked;
use super::persistence::{commit_delta, Persistence, Saved, UnitNote, UnitNotes};
use super::scope::{identity, path_eq, path_is_under, OwnedScope, Scope};
use super::seed::{scan_units, Rebuild};
use super::state::{write_index, IndexCell, SharedState, State, JOURNAL_READ_ISSUE, REPLAY_ISSUE};
use super::units::{exclusions_of, unit_of, Unit};
use super::watch::{watch_targets, WatchSet, WatchSignal};
use crate::log;
use anyhow::{Context, Result};
use compass_core::condition::code;
use compass_core::Condition;
use compass_windows::{
    file_reference_number, query_usn_cursor, query_usn_journal, unreadable, volume_identity,
    volume_root, UsnCursor,
};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

/// How often the worker asks whether a full scan is due; see
/// `Scanner::periodic_scan_is_due`.
const RESCAN_INTERVAL: Duration = Duration::from_secs(15 * 60);
const JOURNAL_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Upper bound on journal buffers (1 MiB each) drained per poll, so stop
/// requests, rebuilds and watcher events are still serviced during bursts.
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
    stop: Arc<AtomicBool>,
) -> Result<thread::JoinHandle<()>> {
    let (mut watches, watch_rx) = WatchSet::new(data_directory.clone());
    // What is mounted now decides what is indexed to begin with; the drive
    // polls follow it from there (issue #94).
    let (attached, units) = Attached::start(roots, ntfs_enabled);
    let roots: Vec<PathBuf> = units.iter().flat_map(|unit| unit.roots.clone()).collect();
    // Watch before the first scan so changes during it are not missed.
    // Journaled volumes need no watch: replay starts at a cursor taken
    // before their enumeration.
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
    watches.sync(&initial_targets, &[], &shared);
    if let Ok(mut state) = shared.write() {
        state.set_units(units.clone());
        state.set_missing(attached.missing_conditions());
    }
    let thread = thread::Builder::new()
        .name("compass-scanner".into())
        .spawn(move || {
            // Earlier versions kept the journal positions in this file;
            // they are saved with the index now.
            let _ = std::fs::remove_file(data_directory.join("usn-cursors.json"));
            // First of all, serve what the previous run left in the cache.
            let mut persistence = persistence;
            // Drives gone or back since the last run, before their entries
            // would be served (issue #94).
            settle_parked(&mut persistence, &units, &exclusions, ntfs_enabled, &stop);
            let stop_requested = Arc::clone(&stop);
            if !persistence.load_into(&shared, || !stop_requested.load(Ordering::SeqCst)) {
                return;
            }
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
                watches,
                scan_rx,
                watch_rx,
                unreadable: UnreadableRetry::default(),
                attached,
                suspended: BTreeSet::new(),
                next_drive_poll: Instant::now() + DRIVE_POLL_INTERVAL,
                resumed: false,
            };
            // Then carry on from where the previous run stopped on each
            // volume the cache allows it for, and scan the others.
            let (journals, scan) = scanner.resume();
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
    /// The roots of `coverage`, volume by volume.
    units: Vec<Unit>,
    data_directory: PathBuf,
    ntfs_enabled: bool,
    watches: WatchSet,
    scan_rx: mpsc::Receiver<ScanTrigger>,
    watch_rx: mpsc::Receiver<WatchSignal>,
    /// When to reconcile a gap made only of denied access.
    unreadable: UnreadableRetry,
    /// The drives followed, and the listed units waiting for theirs.
    attached: Attached,
    /// The units whose journal could not be read because their drive
    /// seemed to be gone: not replayed until a drive poll says whether it
    /// is (issue #94).
    suspended: BTreeSet<String>,
    next_drive_poll: Instant,
    /// A volume was resumed from where it was parked since the loop last
    /// looked: its journal is to be read at once.
    resumed: bool,
}

/// Which units a scan is to read again.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Plan {
    /// Every unit: a full scan.
    All,
    /// The units with these keys; the others are kept as they are. With
    /// none, the index is still rebuilt from them, without what belongs to
    /// no unit any more.
    Units(BTreeSet<String>),
}

impl Plan {
    fn covers(&self, key: &str) -> bool {
        match self {
            Plan::All => true,
            Plan::Units(keys) => keys.contains(key),
        }
    }

    /// Whether this is a full scan: it reads every one of `units`.
    fn reads_all(&self, units: &[Unit]) -> bool {
        units.iter().all(|unit| self.covers(&unit.key))
    }

    /// `plan` with `more` read too.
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

/// A journal batch read while its volume could not be confirmed on the
/// journal's letter: gone, unreadable or replaced (`Scanner::drain_journals`).
#[derive(Debug)]
struct Unconfirmed;

impl std::fmt::Display for Unconfirmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the journal's volume could not be confirmed on its letter")
    }
}

impl std::error::Error for Unconfirmed {}

/// When to read again each path that could not be read because access was
/// denied (issue #49). A full scan cannot read them either until someone
/// changes the permissions, and it reads the whole volume, so instead the
/// scanner rescans just those paths: the first time an hour after it saw
/// them (the permissions may have been fixed meanwhile), then once a day
/// while they stay unreadable.
#[derive(Default)]
struct UnreadableRetry {
    /// When each path is next due, by path identity key.
    paths: HashMap<String, Instant>,
}

const UNREADABLE_FIRST_RETRY: Duration = Duration::from_secs(60 * 60);
const UNREADABLE_LATER_RETRIES: Duration = Duration::from_secs(24 * 60 * 60);

impl UnreadableRetry {
    /// The paths of `unreadable` (key, path) whose retry is due at `now`.
    /// A path seen for the first time is scheduled, and one no longer
    /// unreadable is forgotten.
    fn due(&mut self, unreadable: &[(String, String)], now: Instant) -> Vec<(String, String)> {
        self.paths
            .retain(|key, _| unreadable.iter().any(|(known, _)| known == key));
        unreadable
            .iter()
            .filter(|(key, _)| {
                let at = self
                    .paths
                    .entry(key.clone())
                    .or_insert(now + UNREADABLE_FIRST_RETRY);
                now >= *at
            })
            .cloned()
            .collect()
    }

    /// `key` was retried at `now`; `still` if it is still unreadable.
    fn retried(&mut self, key: &str, still: bool, now: Instant) {
        if !still {
            self.paths.remove(key);
        } else if let Some(at) = self.paths.get_mut(key) {
            *at = now + UNREADABLE_LATER_RETRIES;
        }
    }
}

/// The time now, in seconds since the Unix epoch (0 for a clock before it),
/// for the parked volumes' departures and expiry.
fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

/// Bumped when a change to indexing means a saved index must not be
/// resumed by the new version (it is then rebuilt by a scan).
///
/// 2: replay no longer indexes NTFS's own files under `$Extend` (issue #1),
/// and a saved index may still hold some that no record will remove.
/// 3: what a saved index says about itself is kept by volume (issue #93).
const RESUME_FORMAT: u32 = 3;

/// A description of what is indexed on `unit` and how: its roots, the
/// exclusions that matter to it and the backend. A start may only resume a
/// unit whose saved note is the same, since otherwise entries would be
/// missing or left over.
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

/// The notes to save for `units` as the live state stands: a unit may be
/// resumed when it is followed through one of `journals`, every record of
/// which could be placed, and nothing is outstanding on it (`State::due`).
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
            };
            (unit.key.clone(), note)
        })
        .collect()
}

impl Scanner {
    fn stopping(&self) -> bool {
        self.coverage.scope().cancelled()
    }

    /// Whether `unit` is followed through one of `journals`.
    fn journaled(&self, unit: &Unit, journals: &[VolumeJournal]) -> bool {
        self.ntfs_enabled
            && journals
                .iter()
                .any(|journal| VolumeJournal::volume_key(journal.volume()) == unit.key)
    }

    /// The units no journal follows, which are watched instead.
    fn watched(&self, journals: &[VolumeJournal]) -> Option<Plan> {
        let keys: BTreeSet<String> = self
            .units
            .iter()
            .filter(|unit| !self.journaled(unit, journals))
            .map(|unit| unit.key.clone())
            .collect();
        (!keys.is_empty()).then_some(Plan::Units(keys))
    }

    /// Whether a scan by `plan` reads `path` again.
    fn reads(&self, plan: &Plan, path: &Path) -> bool {
        match plan {
            Plan::All => true,
            Plan::Units(_) => unit_of(&self.units, path).is_some_and(|unit| plan.covers(&unit.key)),
        }
    }

    /// Carry on from the state the previous run saved, volume by volume,
    /// instead of scanning: the cached index is already loaded, and each
    /// volume's saved tree and journal position let its journal be replayed
    /// from where that run stopped, which brings in everything that changed
    /// since, including while no host was running. Returns the journals
    /// resumed, and what is to be scanned: every unit that cannot be resumed
    /// (see `resume_unit`), or everything when none can.
    fn resume(&mut self) -> (Vec<VolumeJournal>, Option<Plan>) {
        if !self.ntfs_enabled {
            return (Vec::new(), Some(Plan::All));
        }
        let started = Instant::now();
        let Ok(index) = self.shared.read().map(|state| state.index_cell()) else {
            return (Vec::new(), Some(Plan::All));
        };
        // Nothing saved, or not in this format.
        let Some(saved) = self.persistence.saved() else {
            return (Vec::new(), Some(Plan::All));
        };
        let mut journals = Vec::new();
        let mut rest = BTreeSet::new();
        for unit in &self.units {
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
                Err(Some(reason)) => {
                    log::info(&format!(
                        "not resuming {} from the saved index: {reason}",
                        unit.volume.display()
                    ));
                    rest.insert(unit.key.clone());
                }
                // Stopping.
                Err(None) => return (Vec::new(), None),
            }
        }
        let departed: Vec<&String> = saved
            .units
            .keys()
            .filter(|key| !self.units.iter().any(|unit| unit.key == **key))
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
        self.watches.sync(&targets, &[], &self.shared);
        if let Ok(mut state) = self.shared.write() {
            state.resume(saved.full_scan_unix, recovery, &resumed);
        }
        let scan = (!rest.is_empty() || !departed.is_empty()).then_some(Plan::Units(rest));
        (journals, scan)
    }

    /// Scan the units `plan` covers, keeping the others as they are, and
    /// return every unit's journal (see `scan_units`), or `None` when
    /// stopping. The journals of the units scanned are dropped first: they
    /// follow the index being replaced.
    ///
    /// A unit with a root that could not be watched at some point since it
    /// was last walked, and is watched now, is then scanned again: what
    /// changed on it unwatched, during the walk or since, only a walk finds,
    /// and its condition stays until one is made with the watch armed
    /// (`WatchSet`). Again until no such root is left: a root watched at
    /// the start of a scan stays watched through it and is settled by it,
    /// so each scan settles at least one, and there are at most as many
    /// scans as roots. A root whose watch fails again keeps its condition,
    /// and the periodic check walks it (`due`).
    fn rebuild(
        &mut self,
        plan: Plan,
        journals: Vec<VolumeJournal>,
        reason: Option<String>,
    ) -> Option<Vec<VolumeJournal>> {
        let mut journals = self.scan_plan(plan, journals, reason)?;
        for _ in 0..self.coverage.roots.len() {
            let unsettled = self.watches.unsettled_but_watched();
            let again: BTreeSet<String> = self
                .units
                .iter()
                .filter(|unit| {
                    unit.roots
                        .iter()
                        .any(|root| unsettled.iter().any(|path| path_eq(path, root)))
                })
                .map(|unit| unit.key.clone())
                .collect();
            if again.is_empty() {
                break;
            }
            let roots: Vec<String> = unsettled
                .iter()
                .map(|root| root.display().to_string())
                .collect();
            let reason = format!(
                "watched again after a time it could not be: {}",
                roots.join(", ")
            );
            journals = self.scan_plan(Plan::Units(again), journals, Some(reason))?;
        }
        Some(journals)
    }

    /// One scan of `rebuild`, without the scans that may follow it.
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
        let attached = &self.attached;
        let rebuild = Rebuild {
            scan: &scan,
            keep: &keep,
            journals: kept_journals,
            kept_notes,
            kept_recovery,
            scope_notes,
            last_full_scan_unix,
            missing_roots: !self.attached.missing.is_empty(),
            confirmed: &|unit: &Unit| attached.holds(&unit.volume),
        };
        // Watched from before the scan: a unit that turns out to have no
        // usable journal any more is then followed from before its walk, so
        // nothing that changes meanwhile is missed, if its watch can be
        // armed. The sync after the scan leaves watched only what needs it,
        // and what was noticed on the others is then dropped
        // (`WatchSet::covers`); it settles the roots walked while watched.
        let during = watch_targets(&self.coverage.roots, &rebuild.journals, self.ntfs_enabled);
        let refused = self.watches.sync(&during, &[], &self.shared);
        let walked: Vec<PathBuf> = scan
            .iter()
            .flat_map(|unit| &unit.roots)
            .filter(|root| !refused.iter().any(|path| path_eq(path, root)))
            .cloned()
            .collect();
        let journals = scan_units(
            &self.shared,
            &mut self.persistence,
            &self.coverage.scope(),
            rebuild,
            self.ntfs_enabled,
            reason,
        )?;
        let targets = watch_targets(&self.coverage.roots, &journals, self.ntfs_enabled);
        self.watches.sync(&targets, &walked, &self.shared);
        Some(journals)
    }

    /// What the periodic check is to scan: the units no journal follows,
    /// since only a scan notices a change on them that a notification
    /// missed, and the units with something outstanding that a scan
    /// settles (`State::due`). When every unit is followed through its
    /// journal and nothing is outstanding a scan would find nothing new, at
    /// the price of reading the volumes again and holding back live updates
    /// meanwhile, so none is due. Paths denied to the service are not a
    /// reason: `retry_unreadable` reads them again on their own.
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

    /// Rescan the paths that could not be read because access was denied
    /// whose retry is due (`UnreadableRetry`), and only those, as an
    /// incremental update, except on units the scan `scanning` is about to
    /// read again anyway. A path that can be read now is indexed and its
    /// condition, live and saved, goes; one that cannot is tried again a
    /// day later.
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
        log::info(&format!(
            "reading again {} paths that could not be read",
            due.len()
        ));
        let scope = self.coverage.scope();
        let mut delta = Delta::default();
        for (_, path) in &due {
            if scope.cancelled() {
                return;
            }
            // Not removed first: nothing under it was read, and what the
            // journal placed there meanwhile is current.
            rescan_into(Path::new(path), &scope, &mut delta);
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
        for (key, _) in due {
            self.unreadable.retried(&key, still.contains(&key), now);
        }
    }

    /// Probe the drives and follow what changed (issue #94): a drive that
    /// went away leaves the index at once, without a scan; one that came
    /// (or another volume on a drive's letter) is to be scanned, and so is
    /// one that may have changed unseen. Returns those scans.
    fn poll_drives(&mut self, journals: &mut Vec<VolumeJournal>) -> Option<Plan> {
        let mut plan = None;
        for change in self.attached.poll() {
            let more = match change {
                Change::Departed(volume) => {
                    self.depart(&volume, journals);
                    None
                }
                Change::Replaced(volume) => {
                    log::info(&format!("another volume is on {}", volume.display()));
                    self.depart(&volume, journals);
                    self.arrive(&volume, journals)
                }
                Change::Arrived(volume) => self.arrive(&volume, journals),
                Change::Remounted(volume) => self.remounted(&volume, journals),
            };
            if let Some(more) = more {
                Plan::add(&mut plan, more);
            }
        }
        // Watching less may have let a root be watched that could not be
        // before: what changed on it meanwhile only a walk finds.
        let unsettled = self.watches.unsettled_but_watched();
        let again: BTreeSet<String> = self
            .units
            .iter()
            .filter(|unit| {
                unit.roots
                    .iter()
                    .any(|root| unsettled.iter().any(|path| path_eq(path, root)))
            })
            .map(|unit| unit.key.clone())
            .collect();
        if !again.is_empty() {
            Plan::add(&mut plan, Plan::Units(again));
        }
        // A journal that failed while its drive seemed gone, back on a drive
        // that was never missed by a poll: it is read again.
        let attached = &self.attached;
        let units = &self.units;
        self.suspended.retain(|key| {
            !units
                .iter()
                .any(|unit| unit.key == *key && attached.mounted(&unit.volume))
        });
        plan
    }

    /// The volume at `volume` (a drive root) went away: its unit leaves
    /// the index and the store, with nothing outstanding, unless its roots
    /// were listed in `config.json`, which then say they are missing.
    fn depart(&mut self, volume: &Path, journals: &mut Vec<VolumeJournal>) {
        let key = identity(volume);
        let Some(at) = self.units.iter().position(|unit| unit.key == key) else {
            return;
        };
        let unit = self.units.remove(at);
        self.coverage.roots.retain(|root| !unit.contains(root));
        self.suspended.remove(&key);
        let journal = journals
            .iter()
            .position(|journal| VolumeJournal::volume_key(journal.volume()) == key)
            .map(|at| journals.remove(at));
        let missing = self.attached.leave(&unit);
        // Kept to resume from when it comes back, if a start could resume
        // it: followed through its journal, nothing outstanding on it, and
        // no rename half read, whose origin only the journal in memory
        // knows (#96).
        let note = match (&journal, self.shared.read()) {
            (Some(journal), Ok(state)) if !journal.has_pending_rename() => unit_notes(
                std::slice::from_ref(&unit),
                &self.coverage.exclusions,
                self.ntfs_enabled,
                &state,
                std::slice::from_ref(journal),
            )
            .remove(&unit.key)
            .filter(|note| note.resumable),
            _ => None,
        };
        let started = Instant::now();
        // The store first, as for any change: if it fails, it is rewritten
        // from the live index later, which does not hold the unit either.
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
        self.watches.sync(&targets, &[], &self.shared);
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

    /// A volume is mounted at `volume` (a drive root) that is not indexed:
    /// its unit is indexed from now on, by a scan of it alone. `None` when
    /// nothing is to be indexed on it.
    fn arrive(&mut self, volume: &Path, journals: &mut Vec<VolumeJournal>) -> Option<Plan> {
        let key = identity(volume);
        if self.units.iter().any(|unit| unit.key == key) {
            // Indexed already, taken to be there when the drives could not
            // be listed: checked like a volume that may have been away.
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
                self.resumed = true;
                let targets = watch_targets(&self.coverage.roots, journals, self.ntfs_enabled);
                self.watches.sync(&targets, &[], &self.shared);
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

    /// Resume `unit`, which just came back, from where it was parked when
    /// it went away: its saved state moves back into the store and the live
    /// index, and its journal is replayed from the parked position. Only
    /// sound when it is the same volume with the same journal, which still
    /// holds every change since, and what is indexed on it is the same. An
    /// error says why it is not resumed (`None`: nothing was parked), and
    /// leaves the live state as it was; the unit is then scanned.
    fn resume_parked(&mut self, unit: &Unit) -> std::result::Result<VolumeJournal, Option<String>> {
        if !self.ntfs_enabled {
            return Err(None);
        }
        let journal = query_usn_journal(&unit.volume).map_err(|_| None)?;
        let parked = self
            .persistence
            .find_parked(&unit.key, journal.journal_id, now_unix())
            .ok_or(None)?;
        let cursor = UsnCursor {
            journal_id: parked.checkpoint.journal_id,
            next_usn: parked.checkpoint.next_usn,
        };
        if let Some(refused) = parked_refusal(unit, &parked, &journal, &self.coverage.exclusions) {
            if let Refusal::Never(_) = refused {
                parked::remove(&parked.path);
            }
            return Err(Some(refused.why().to_owned()));
        }
        let started = Instant::now();
        self.persistence
            .unpark(&parked, &unit.roots)
            .map_err(|error| Some(format!("its parked state cannot be read back: {error:#}")))?;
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
        // Indexing from here on, before any entry is searchable: the index
        // is replaying until the unit's journal has caught up.
        if let Ok(mut state) = self.shared.write() {
            state.resume_unit(unit.clone(), recovery);
        }
        let index = self.shared.read().map_err(|_| None)?.index_cell();
        // Into the live index in steps, so searches go on meanwhile.
        let mut batch = Vec::with_capacity(4096);
        let mut loaded = 0usize;
        let flush = |batch: &mut Vec<compass_core::Entry>| {
            let mut index = write_index(&index);
            for entry in batch.drain(..) {
                index.insert(entry);
            }
        };
        let finished = self.persistence.entries_under(&unit.roots, |entry| {
            batch.push(entry);
            loaded += 1;
            if batch.len() == batch.capacity() {
                flush(&mut batch);
            }
            !self.coverage.scope().cancelled()
        });
        flush(&mut batch);
        let fail = |this: &mut Self, why: String| {
            // What was loaded is taken out again; the scan brings it back.
            if let Ok(mut state) = this.shared.write() {
                state.depart(unit, None, Vec::new());
            }
            this.persistence.forget_unit(&unit.key, &unit.roots);
            Err(Some(why))
        };
        // Stopping: the store holds the unit whole, which the next start
        // resumes from.
        let stopping = || Err(Some("stopping".to_owned()));
        match finished {
            Ok(true) => {}
            Ok(false) => return stopping(),
            Err(error) => return fail(self, format!("its entries cannot be read: {error:#}")),
        }
        let volume = volume_root(&unit.volume).map_err(|_| None)?;
        let coverage = &self.coverage;
        let tree = match self.persistence.load_tree(
            &parked.checkpoint,
            Arc::clone(&index),
            volume.clone(),
            || !coverage.scope().cancelled(),
        ) {
            Ok(Some(tree)) => tree,
            Ok(None) => return stopping(),
            Err(error) => return fail(self, format!("its file names cannot be read: {error:#}")),
        };
        log::info(&format!(
            "{loaded} entries of {} back from where it was parked in {:.1?}",
            unit.volume.display(),
            started.elapsed()
        ));
        Ok(VolumeJournal::resumed(volume, cursor, tree))
    }

    /// The volume at `volume` is the one indexed, but it was missing from a
    /// poll, or its journal changed. A journal that still holds every record
    /// since its position carries on; otherwise what changed meanwhile only
    /// a scan finds. A watched volume is watched anew, since the old watch
    /// may have ended with the volume, and scanned.
    fn remounted(&mut self, volume: &Path, journals: &[VolumeJournal]) -> Option<Plan> {
        let key = identity(volume);
        let unit = self.units.iter().find(|unit| unit.key == key)?.clone();
        let scan = Some(Plan::Units(BTreeSet::from([key.clone()])));
        let journal = journals
            .iter()
            .find(|journal| VolumeJournal::volume_key(journal.volume()) == key);
        if let Some(journal) = journal {
            self.suspended.remove(&key);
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

    /// The journal at `failed` could not be read, and its volume's root
    /// cannot be opened either (the drive is probably going away), or
    /// another volume is on its letter now (two volumes swapped letters).
    /// Either way the journal is not broken: its replay is held until the
    /// drive polls say what happened (`poll_drives`), and the next poll is
    /// at once, instead of scanning what is no longer there. Returns false,
    /// changing nothing, when the volume is there.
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
        self.suspended.insert(VolumeJournal::volume_key(volume));
        self.next_drive_poll = Instant::now();
        true
    }

    /// A batch of the journal at `at` was read, but its letter does not
    /// positively hold its volume any more (gone, unreadable, or another
    /// volume), so what the batch's paths were read as may be wrong: a file
    /// taken for removed, say (issue #94). The batch was not committed, but the journal
    /// moved past it, so it is dropped, its unit is to be scanned, and the
    /// drives are polled at once, which says whether the volume moved.
    fn batch_unconfirmed(&mut self, journals: &mut Vec<VolumeJournal>, at: usize) -> Plan {
        let journal = journals.remove(at);
        let key = VolumeJournal::volume_key(journal.volume());
        log::info(&format!(
            "{} changed while its journal was read; the volume is scanned if it is still there",
            journal.volume().display()
        ));
        self.suspended.remove(&key);
        self.next_drive_poll = Instant::now();
        Plan::Units(BTreeSet::from([key]))
    }

    /// The journal at `failed` could not be read (`drain_journals`): a
    /// replaced or truncated journal invalidates its position, so it is
    /// dropped and its volume is to be scanned again, the others kept.
    /// Returns that scan and why it runs.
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
        // Shown while the scan runs; finishing it clears this.
        if let Ok(mut state) = self.shared.write() {
            state.set_issue(
                format!("{JOURNAL_READ_ISSUE}{key}"),
                Some(Condition::error(code::JOURNAL_READ_FAILED, reason.clone())),
            );
        }
        (Plan::Units(BTreeSet::from([key])), reason)
    }

    /// Drain the journals in bounded steps, one volume at a time, committing
    /// each buffer with the position its volume reached. Returns whether
    /// records remain to be read (the bound was hit). An error is the index
    /// of the journal that could not be read, which needs its volume
    /// scanned again; the others have kept what they read.
    fn drain_journals(
        &mut self,
        journals: &mut [VolumeJournal],
    ) -> std::result::Result<bool, (usize, anyhow::Error)> {
        let scope = self.coverage.scope();
        // A journal whose drive seems gone waits for the drive polls.
        let mut pending: Vec<bool> = journals
            .iter()
            .map(|journal| {
                !self
                    .suspended
                    .contains(&VolumeJournal::volume_key(journal.volume()))
            })
            .collect();
        for _ in 0..MAX_JOURNAL_READS_PER_POLL {
            if scope.cancelled() || !pending.contains(&true) {
                break;
            }
            for (at, journal) in journals.iter_mut().enumerate() {
                if !pending[at] {
                    continue;
                }
                // Read each step: a step may have read a denied folder again.
                let denied: HashSet<String> = match self.shared.read() {
                    Ok(state) => state
                        .unreadable_paths()
                        .into_iter()
                        .map(|(key, _)| key)
                        .collect(),
                    Err(_) => HashSet::new(),
                };
                let (delta, moved) =
                    replay_journal(journal, &scope, &denied).map_err(|error| (at, error))?;
                // The records are this volume's, but the paths they named
                // were read through its letter: committed only when the
                // letter positively still holds it.
                if (moved || !delta.is_empty()) && !self.attached.holds(journal.volume()) {
                    return Err((at, anyhow::Error::new(Unconfirmed)));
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
        record_journal_counts(&self.shared, journals);
        let more = pending.contains(&true);
        // A journal held while its drive may be gone has not caught up.
        if !more && self.suspended.is_empty() {
            // Caught up with everything written before this poll.
            if let Ok(mut state) = self.shared.write() {
                state.set_issue(REPLAY_ISSUE, None);
            }
        }
        Ok(more)
    }
}

/// Before the cached index is loaded (issue #94): what the store holds of
/// a volume that is not on its letter any more (gone, or another volume
/// there) is parked, so its entries are neither served nor lost, if a start
/// could resume it; and what was parked of a volume that is here again goes
/// back into the store, so the start resumes it like any other (`resume`).
/// The parked volumes past their age or the budget are deleted first, and
/// once more after parking. A parked volume goes back only when it could be
/// resumed (`parked_refusal`), or its entries would be served by this start
/// before the resume refused them. The foreground host never resumes, so it
/// parks nothing.
fn settle_parked(
    persistence: &mut Persistence,
    units: &[Unit],
    exclusions: &[PathBuf],
    ntfs_enabled: bool,
    stop: &AtomicBool,
) {
    if !ntfs_enabled {
        return;
    }
    let now = now_unix();
    persistence.prune_parked(now);
    let saved = persistence.saved();
    let on_its_letter = |volume: &Path, journal_id: u64, root_id: u64| {
        query_usn_journal(volume).is_ok_and(|journal| journal.journal_id == journal_id)
            && file_reference_number(volume).ok() == Some(root_id)
    };
    let mut kept = BTreeSet::new();
    if let Some(saved) = &saved {
        for (key, note) in &saved.units {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            let Some(checkpoint) = saved.checkpoints.iter().find(|saved| saved.volume == *key)
            else {
                continue;
            };
            if !parked::is_drive_key(key) {
                continue;
            }
            let volume = parked::volume_of(key);
            if on_its_letter(&volume, checkpoint.journal_id, checkpoint.root_id) {
                kept.insert(key.clone());
                continue;
            }
            if note.resumable
                && persistence.park_unit(key, std::slice::from_ref(&volume), note, now)
            {
                log::info(&format!(
                    "{} is not here; what was saved of it is kept to resume from",
                    volume.display()
                ));
            }
        }
    }
    for unit in units {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        if kept.contains(&unit.key) {
            continue;
        }
        let (Ok(journal), Ok(volume)) =
            (query_usn_journal(&unit.volume), volume_root(&unit.volume))
        else {
            continue;
        };
        let Some(parked) = persistence.find_parked(&unit.key, journal.journal_id, now) else {
            continue;
        };
        if let Some(refused) = parked_refusal(unit, &parked, &journal, exclusions) {
            log::info(&format!(
                "{} is back, but not resumed from where it was parked: {}",
                unit.volume.display(),
                refused.why()
            ));
            if let Refusal::Never(_) = refused {
                parked::remove(&parked.path);
            }
            continue;
        }
        // In place of everything saved under the volume's paths, so nothing
        // of another volume stays beside it.
        match persistence.unpark(&parked, std::slice::from_ref(&volume)) {
            Ok(()) => log::info(&format!(
                "{} is back; what was parked of it is resumed from",
                unit.volume.display()
            )),
            Err(error) => log::info(&format!(
                "{} is back, but what was parked of it cannot be read back: {error:#}",
                unit.volume.display()
            )),
        }
    }
    persistence.prune_parked(now);
}

/// Why a parked volume is not resumed from (`parked_refusal`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refusal {
    /// It never can be: its file is deleted.
    Never(&'static str),
    /// Not now (the volume's root could not be read): its file is kept.
    NotNow(&'static str),
}

impl Refusal {
    fn why(self) -> &'static str {
        match self {
            Refusal::Never(why) | Refusal::NotNow(why) => why,
        }
    }
}

/// Why `parked` cannot be resumed from for `unit`, whose volume's journal is
/// `journal` now, if it cannot: what is indexed on it changed, it was not
/// left complete, its journal no longer holds every change since it was
/// parked, or it is not the volume that was parked. A root that cannot be
/// read now proves nothing, and is no reason to drop the parked state.
fn parked_refusal(
    unit: &Unit,
    parked: &parked::Parked,
    journal: &compass_windows::UsnJournal,
    exclusions: &[PathBuf],
) -> Option<Refusal> {
    let cursor = UsnCursor {
        journal_id: parked.checkpoint.journal_id,
        next_usn: parked.checkpoint.next_usn,
    };
    if parked.note.scope != scope_note(unit, exclusions, true) {
        Some(Refusal::Never(
            "its roots, its exclusions or the version changed",
        ))
    } else if !parked.note.resumable {
        Some(Refusal::Never("it was not left complete"))
    } else if !journal.continues(&cursor) {
        Some(Refusal::Never(
            "its change journal no longer holds every change since it was parked",
        ))
    } else {
        match file_reference_number(&unit.volume) {
            Ok(root) if root == parked.checkpoint.root_id => None,
            Ok(_) => Some(Refusal::Never("it is not the volume that was parked")),
            Err(_) => Some(Refusal::NotNow("its root cannot be read now")),
        }
    }
}

/// Resume `unit` from the saved state, which is only sound when the saved
/// note says it may be (see `persistence::UnitNote`), when it covers
/// exactly what is to be indexed on it now (`note`), and when its volume's
/// journal still holds every record since the saved position. Its saved
/// file names are noted in `index`, the index loaded from the same store.
/// An error is why it cannot be resumed (`None` when stopping).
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
    if file_reference_number(&volume).ok() != Some(checkpoint.root_id) {
        return Err(Some("it is not the volume that was indexed"));
    }
    let tree = persistence
        .load_tree(checkpoint, Arc::clone(index), volume.clone(), || {
            !coverage.scope().cancelled()
        })
        .map_err(|_| Some("its saved file names cannot be read"))?
        // Stopping.
        .ok_or(None)?;
    Ok(VolumeJournal::resumed(volume, cursor, tree))
}

/// Run the worker. `resumed` holds the journals of the units resumed from
/// the saved index, and `scan` what is to be scanned first (everything when
/// nothing was resumed). The units that were not resumed are scanned before
/// the others are replayed: the replay then starts from a published index
/// that holds every unit, and the scan cannot be held up by a busy volume.
fn scanner_loop(mut scanner: Scanner, resumed: Vec<VolumeJournal>, scan: Option<Plan>) {
    let mut next_periodic = Instant::now() + RESCAN_INTERVAL;
    let mut next_journal_poll = Instant::now();
    let mut scan = scan;
    let mut journals = resumed;
    // While a journal has more to give than one poll reads, do not wait.
    let mut catching_up = !journals.is_empty();
    loop {
        if scanner.stopping() {
            return;
        }
        let mut rescan_reasons = Vec::new();
        let mut changed_paths = Vec::new();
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
        for signal in scanner.watch_rx.try_iter() {
            // What a watch reported after it was dropped is not about what
            // is watched now: the root's journal covers it since, or its
            // drive went away, maybe with another one on its letter now.
            match signal {
                WatchSignal::Paths(from, paths) if scanner.watches.current(&from) => {
                    changed_paths.extend(paths)
                }
                WatchSignal::Rescan(from, reason) if scanner.watches.current(&from) => {
                    if let Some(unit) = unit_of(&scanner.units, &from.root) {
                        Plan::add(&mut scan, Plan::Units(BTreeSet::from([unit.key.clone()])));
                    }
                    rescan_reasons.push(reason);
                }
                _ => {}
            }
        }
        if Instant::now() >= scanner.next_drive_poll {
            scanner.next_drive_poll = Instant::now() + DRIVE_POLL_INTERVAL;
            if let Some(more) = scanner.poll_drives(&mut journals) {
                Plan::add(&mut scan, more);
            }
            // A volume resumed from where it was parked replays at once.
            if std::mem::take(&mut scanner.resumed) {
                catching_up = true;
            }
        }
        // Nothing is to be done about a unit that left since.
        changed_paths.retain(|path| {
            !path_is_under(path, &scanner.data_directory) && unit_of(&scanner.units, path).is_some()
        });
        if let Some(Plan::Units(keys)) = &mut scan {
            let asked = !keys.is_empty();
            keys.retain(|key| scanner.units.iter().any(|unit| unit.key == *key));
            // Asked only of units that left: nothing to scan. (A plan of no
            // unit at all is a rebuild that leaves out what belongs to none.)
            if asked && keys.is_empty() {
                scan = None;
            }
        }
        if Instant::now() >= next_periodic {
            next_periodic = Instant::now() + RESCAN_INTERVAL;
            if let Some(due) = scanner.due(&journals) {
                Plan::add(&mut scan, due);
            }
            // A scan reads its own units' denied paths anyway; the others
            // keep their schedule.
            scanner.retry_unreadable(scan.as_ref());
            scanner.persistence.prune_parked(now_unix());
        }
        if let Some(plan) = scan.take() {
            // What the scan reads again needs no incremental pass; changes
            // on the units it keeps still do.
            changed_paths.retain(|path| !scanner.reads(&plan, path));
            // Only a scan of every unit puts the next check off: a scan of
            // some must not keep the others' check from coming (issue #93).
            if plan.reads_all(&scanner.units) {
                next_periodic = Instant::now() + RESCAN_INTERVAL;
            }
            let reason = (!rescan_reasons.is_empty()).then(|| rescan_reasons.join("; "));
            match scanner.rebuild(plan, std::mem::take(&mut journals), reason) {
                Some(fresh) => journals = fresh,
                None => return,
            }
            next_journal_poll = Instant::now();
        }
        if !journals.is_empty() && (catching_up || Instant::now() >= next_journal_poll) {
            next_journal_poll = Instant::now() + JOURNAL_POLL_INTERVAL;
            match scanner.drain_journals(&mut journals) {
                Ok(more) => catching_up = more,
                // Drives that come and go are not broken journals (#94).
                Err((failed, err)) if err.is::<Unconfirmed>() => {
                    let plan = scanner.batch_unconfirmed(&mut journals, failed);
                    Plan::add(&mut scan, plan);
                    catching_up = false;
                }
                Err((failed, _)) if scanner.journal_unreachable(&journals, failed) => {
                    catching_up = false;
                }
                Err((failed, err)) => {
                    let (plan, reason) = scanner.journal_failed(&mut journals, failed, &err);
                    match scanner.rebuild(plan, std::mem::take(&mut journals), Some(reason)) {
                        Some(fresh) => journals = fresh,
                        None => return,
                    }
                    // The other journals may still be catching up.
                    catching_up = !journals.is_empty();
                    next_journal_poll = Instant::now();
                }
            }
        }
        if journals.is_empty() {
            catching_up = false;
            // No journal is left to replay (a resumed volume gone again, or
            // rescanned without one): nothing is replaying.
            let replaying = scanner
                .shared
                .read()
                .is_ok_and(|state| state.is_replaying());
            if replaying {
                if let Ok(mut state) = scanner.shared.write() {
                    state.set_issue(REPLAY_ISSUE, None);
                }
            }
        }
        if !changed_paths.is_empty() {
            incremental_scan(
                &scanner.shared,
                &mut scanner.persistence,
                &changed_paths,
                &scanner.coverage.scope(),
                &scanner.units,
            );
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

fn incremental_scan(
    shared: &SharedState,
    persistence: &mut Persistence,
    changed_paths: &[PathBuf],
    scope: &Scope,
    units: &[Unit],
) {
    let mut delta = Delta::default();
    for path in dedupe_paths(changed_paths, scope.roots, scope.exclusions) {
        if scope.cancelled() {
            return;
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
    commit_delta(shared, persistence, delta, &mut [], units);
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
mod tests {
    use super::*;
    use crate::windows::state::State;
    use crate::windows::test_support::{rename_with_retry, TempDir};
    use crate::windows::units::units_of;
    use compass_core::{SearchRequest, Store};
    use std::sync::RwLock;

    #[test]
    fn each_denied_path_is_retried_an_hour_after_it_is_seen_then_daily() {
        let start = Instant::now();
        let path = |name: &str| (format!("c:/w/{name}"), format!("C:\\w\\{name}"));
        let mut retry = UnreadableRetry::default();
        assert!(retry.due(&[path("a")], start).is_empty());
        let hour = start + UNREADABLE_FIRST_RETRY;
        // `b` is seen later, and is due an hour after that.
        assert!(retry
            .due(&[path("a"), path("b")], start + Duration::from_secs(600))
            .is_empty());
        assert_eq!(retry.due(&[path("a"), path("b")], hour), [path("a")]);

        // Still denied: a day later. `b`'s first retry comes on its own.
        retry.retried(&path("a").0, true, hour);
        let b_due = start + Duration::from_secs(600) + UNREADABLE_FIRST_RETRY;
        assert_eq!(retry.due(&[path("a"), path("b")], b_due), [path("b")]);
        retry.retried(&path("b").0, false, b_due);
        assert!(retry
            .due(
                &[path("a")],
                hour + UNREADABLE_LATER_RETRIES - Duration::from_secs(1)
            )
            .is_empty());
        assert_eq!(
            retry.due(&[path("a")], hour + UNREADABLE_LATER_RETRIES),
            [path("a")]
        );

        // A path no longer unreadable is forgotten: seen again, it starts over.
        let later = hour + UNREADABLE_LATER_RETRIES * 3;
        assert!(retry.due(&[], later).is_empty());
        assert!(retry.due(&[path("a")], later).is_empty());
        assert_eq!(
            retry.due(&[path("a")], later + UNREADABLE_FIRST_RETRY),
            [path("a")]
        );
    }

    #[test]
    fn the_scope_note_tells_apart_what_is_indexed_but_not_how_it_is_spelled() {
        let unit = |roots: &[&str]| Unit {
            key: "c:/".into(),
            volume: PathBuf::from("C:\\"),
            roots: roots.iter().map(PathBuf::from).collect(),
        };
        let paths = |paths: &[&str]| -> Vec<PathBuf> { paths.iter().map(PathBuf::from).collect() };
        let note = scope_note(
            &unit(&["C:\\Users", "C:\\Data"]),
            &paths(&["C:\\Users\\Temp", "D:\\Temp"]),
            true,
        );
        // Order, case and separators do not matter, nor exclusions on
        // other volumes.
        assert_eq!(
            note,
            scope_note(
                &unit(&["c:/data/", "c:\\users"]),
                &paths(&["c:\\USERS\\temp"]),
                true
            )
        );
        for other in [
            scope_note(&unit(&["C:\\Users"]), &paths(&["C:\\Users\\Temp"]), true),
            scope_note(&unit(&["C:\\Users", "C:\\Data"]), &[], true),
            scope_note(
                &unit(&["C:\\Users", "C:\\Data"]),
                &paths(&["C:\\Users\\Temp"]),
                false,
            ),
            // A root is not an exclusion.
            scope_note(
                &unit(&["C:\\Users", "C:\\Data", "C:\\Users\\Temp"]),
                &[],
                true,
            ),
            // An exclusion that holds a root matters too.
            scope_note(
                &unit(&["C:\\Users", "C:\\Data"]),
                &paths(&["C:\\Users\\Temp", "C:\\"]),
                true,
            ),
        ] {
            assert_ne!(note, other);
        }
    }

    #[test]
    fn plans_cover_their_units_and_grow_to_everything() {
        let units = |keys: &[&str]| Plan::Units(keys.iter().map(|key| key.to_string()).collect());
        let mut plan = None;
        Plan::add(&mut plan, units(&["c:/"]));
        Plan::add(&mut plan, units(&["e:/"]));
        assert_eq!(plan, Some(units(&["c:/", "e:/"])));
        assert!(plan.as_ref().unwrap().covers("e:/") && !plan.as_ref().unwrap().covers("f:/"));
        // Only a plan that reads every unit is a full scan, which alone
        // puts off the periodic check of the others.
        let unit = |key: &str, root: &str| Unit {
            key: key.into(),
            volume: PathBuf::from(root),
            roots: vec![PathBuf::from(root)],
        };
        let indexed = [unit("c:/", "C:\\"), unit("e:/", "E:\\")];
        assert!(!units(&["c:/"]).reads_all(&indexed));
        assert!(units(&["c:/", "e:/"]).reads_all(&indexed));
        Plan::add(&mut plan, Plan::All);
        Plan::add(&mut plan, units(&["f:/"]));
        assert_eq!(plan, Some(Plan::All));
        assert!(Plan::All.covers("f:/") && Plan::All.reads_all(&indexed));
    }

    /// The whole restart path against the real journal: a scan is saved,
    /// files change while nothing is running, and a second "run" resumes
    /// from the store and replays the journal instead of scanning. The
    /// index must then match the disk.
    #[test]
    #[ignore = "requires an administrator; enumerates the temporary directory's volume"]
    fn live_resume_replays_what_changed_while_nothing_was_running() {
        use crate::windows::persistence::{Notes, UnitNote};
        use crate::windows::state::{new_index_cell, read_index, write_index};
        use crate::windows::volume::{index_snapshot, VolumeTree};
        use compass_core::SearchIndex;
        use compass_windows::enumerate_volume;
        use std::path::Path;

        let temp = TempDir::new();
        let database = TempDir::new();
        let root = std::fs::canonicalize(&temp.0).unwrap();
        let root = root.to_string_lossy();
        let root = PathBuf::from(root.strip_prefix(r"\\?\").unwrap_or(&root));
        let write = |relative: &str, text: &str| {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("keep\\a.txt", "a");
        write("gone\\b.txt", "b");
        write("dir-old\\inner\\c.txt", "c");
        write("keep\\rewritten.txt", "before");

        let coverage = OwnedScope {
            roots: vec![root.clone()],
            exclusions: Vec::new(),
            stop: Arc::new(AtomicBool::new(false)),
        };
        let units = units_of(&coverage.roots);
        let unit = &units[0];
        let note = scope_note(unit, &[], true);
        let store_path = database.0.join("index.db");
        let volume = volume_root(&root).unwrap();

        // First run: a full scan, saved as one to resume from.
        {
            let scope = coverage.scope();
            let cursor = query_usn_cursor(&volume).unwrap();
            let snapshot = enumerate_volume(&volume, &coverage.stop).unwrap();
            let root_id = snapshot.root_file_reference_number;
            let index = new_index_cell(SearchIndex::default());
            index_snapshot(
                &mut write_index(&index),
                snapshot,
                |path| scope.contains(path),
                false,
            );
            scope
                .walk_into(&coverage.roots, |entry| write_index(&index).insert(entry))
                .unwrap();
            let tree = VolumeTree::in_index(Arc::clone(&index), volume.clone(), root_id);
            let mut journals = vec![VolumeJournal::new(volume.clone(), cursor, tree)];
            let saved_units = UnitNotes::from([(
                unit.key.clone(),
                UnitNote {
                    scope: note.clone(),
                    resumable: true,
                },
            )]);
            let notes = Notes {
                units: &saved_units,
                full_scan_unix: Some(1_700_000_000),
                recovery: &[],
            };
            Persistence::at(store_path.clone())
                .replace_all(&read_index(&index), &mut journals, &notes)
                .unwrap();
        }

        // Nothing is running; the files change.
        write("new\\d.txt", "dd");
        rename_with_retry(root.join("dir-old"), root.join("dir-new")).unwrap();
        std::fs::remove_dir_all(root.join("gone")).unwrap();
        std::fs::hard_link(root.join("keep\\a.txt"), root.join("keep\\a-again.txt")).unwrap();
        write("keep\\rewritten.txt", "after, and longer");
        write("new\\short-lived.txt", "x");
        std::fs::remove_file(root.join("new\\short-lived.txt")).unwrap();

        // Second run: load, resume, replay.
        let shared = Arc::new(RwLock::new(State::loading()));
        let mut persistence = Persistence::at(store_path.clone());
        assert!(persistence.load_into(&shared, || true));
        let index = shared.read().unwrap().index_cell();
        let saved = persistence.saved().unwrap();
        assert_eq!(saved.full_scan_unix, Some(1_700_000_000));
        let journal = resume_unit(&mut persistence, &saved, &index, unit, &note, &coverage)
            .expect("the saved state resumes");
        let mut journals = vec![journal];
        let target = query_usn_cursor(&volume).unwrap().next_usn;
        let scope = coverage.scope();
        for _ in 0..4096 {
            let (delta, _) = replay_journal(&mut journals[0], &scope, &HashSet::new()).unwrap();
            commit_delta(&shared, &mut persistence, delta, &mut journals, &units);
            if journals[0].checkpoint().next_usn >= target {
                break;
            }
        }
        let describe = |path: &str, size: Option<u64>| {
            let relative = Path::new(path).strip_prefix(&root).unwrap();
            (identity(relative), size)
        };
        let mut indexed: Vec<_> = shared
            .read()
            .unwrap()
            .index()
            .active_entries()
            .map(|entry| describe(&entry.path, entry.size))
            .collect();
        let mut on_disk: Vec<_> = scope
            .walk(&coverage.roots)
            .unwrap()
            .entries
            .iter()
            .map(|entry| describe(&entry.path, entry.size))
            .collect();
        indexed.sort();
        on_disk.sort();
        assert_eq!(indexed, on_disk);
        assert!(indexed
            .iter()
            .any(|(path, size)| path.ends_with("dir-new/inner/c.txt") && *size == Some(1)));

        // The replay was saved as it went: a third run starts from its end,
        // with the same index, and has nothing left to read.
        drop(journals);
        drop(persistence);
        let again = Arc::new(RwLock::new(State::loading()));
        let mut persistence = Persistence::at(store_path);
        assert!(persistence.load_into(&again, || true));
        assert_eq!(
            again.read().unwrap().status().indexed_entries,
            indexed.len()
        );
        let index = again.read().unwrap().index_cell();
        let saved = persistence.saved().unwrap();
        let journal = resume_unit(&mut persistence, &saved, &index, unit, &note, &coverage)
            .expect("the replayed state resumes");
        assert!(journal.checkpoint().next_usn >= target);
        // Other roots, exclusions or versions do not resume from this state.
        assert_eq!(
            resume_unit(
                &mut persistence,
                &saved,
                &index,
                unit,
                "another scope",
                &coverage
            )
            .err(),
            Some(Some("its roots, its exclusions or the version changed"))
        );
    }

    /// A poll in which one volume's journal is read and committed and the
    /// next one's cannot be read keeps what the first read: its entries,
    /// names and position are in the store, and only the second volume is
    /// to be scanned again (issue #93).
    #[test]
    #[ignore = "requires an administrator; reads the temporary directory's volume's journal"]
    fn live_a_failed_journal_keeps_what_the_others_committed() {
        use crate::windows::persistence::{Notes, UnitNote};
        use crate::windows::state::{new_index_cell, read_index, write_index};
        use crate::windows::volume::{index_snapshot, VolumeTree};
        use compass_core::SearchIndex;
        use compass_windows::enumerate_volume;

        let temp = TempDir::new();
        let database = TempDir::new();
        let root = std::fs::canonicalize(&temp.0).unwrap();
        let root = root.to_string_lossy();
        let root = PathBuf::from(root.strip_prefix(r"\\?\").unwrap_or(&root));
        std::fs::write(root.join("before.txt"), "b").unwrap();
        // A drive letter no volume has: its journal cannot be read.
        let absent = ('D'..='Z')
            .rev()
            .map(|letter| PathBuf::from(format!("{letter}:\\")))
            .find(|volume| !volume.exists())
            .expect("a free drive letter");
        let roots = vec![root.clone(), absent.join("compass-test")];
        let coverage = || OwnedScope {
            roots: roots.clone(),
            exclusions: Vec::new(),
            stop: Arc::new(AtomicBool::new(false)),
        };
        let units = units_of(&roots);
        let (healthy, broken) = (units[0].clone(), units[1].clone());
        let note = scope_note(&healthy, &[], true);
        let volume = volume_root(&root).unwrap();
        let store_path = database.0.join("index.db");

        // A saved index to resume the healthy volume from.
        {
            let coverage = coverage();
            let scope = coverage.scope();
            let cursor = query_usn_cursor(&volume).unwrap();
            let snapshot = enumerate_volume(&volume, &coverage.stop).unwrap();
            let root_id = snapshot.root_file_reference_number;
            let index = new_index_cell(SearchIndex::default());
            index_snapshot(
                &mut write_index(&index),
                snapshot,
                |path| scope.contains(path),
                false,
            );
            scope
                .walk_into(std::slice::from_ref(&root), |entry| {
                    write_index(&index).insert(entry)
                })
                .unwrap();
            let tree = VolumeTree::in_index(Arc::clone(&index), volume.clone(), root_id);
            let mut journals = vec![VolumeJournal::new(volume.clone(), cursor, tree)];
            let resumable = |unit: &Unit| UnitNote {
                scope: scope_note(unit, &[], true),
                resumable: true,
            };
            let saved_units = UnitNotes::from([
                (healthy.key.clone(), resumable(&healthy)),
                (broken.key.clone(), resumable(&broken)),
            ]);
            let notes = Notes {
                units: &saved_units,
                full_scan_unix: Some(1_700_000_000),
                recovery: &[],
            };
            Persistence::at(store_path.clone())
                .replace_all(&read_index(&index), &mut journals, &notes)
                .unwrap();
        }
        std::fs::write(root.join("after.txt"), "a").unwrap();
        let target = query_usn_cursor(&volume).unwrap().next_usn;

        // Resumed: the healthy volume from the store, the other with a
        // journal that cannot be read.
        let shared = Arc::new(RwLock::new(State::loading()));
        let mut persistence = Persistence::at(store_path.clone());
        assert!(persistence.load_into(&shared, || true));
        let index = shared.read().unwrap().index_cell();
        let saved = persistence.saved().unwrap();
        let journal = resume_unit(
            &mut persistence,
            &saved,
            &index,
            &healthy,
            &note,
            &coverage(),
        )
        .expect("the saved state resumes");
        let lost = VolumeJournal::new(
            absent.clone(),
            UsnCursor {
                journal_id: 1,
                next_usn: 0,
            },
            VolumeTree::new(absent.clone(), 5),
        );
        {
            let mut state = shared.write().unwrap();
            state.set_units(units.clone());
            state.resume(
                saved.full_scan_unix,
                Vec::new(),
                &[healthy.key.clone(), broken.key.clone()],
            );
        }
        let (watches, watch_rx) = WatchSet::new(database.0.join("data"));
        let (_scan_tx, scan_rx) = mpsc::channel();
        let mut scanner = Scanner {
            shared: Arc::clone(&shared),
            persistence,
            coverage: coverage(),
            units: units.clone(),
            data_directory: database.0.join("data"),
            ntfs_enabled: true,
            watches,
            scan_rx,
            watch_rx,
            unreadable: UnreadableRetry::default(),
            attached: Attached::start(Roots::Listed(roots.clone()), false).0,
            suspended: BTreeSet::new(),
            next_drive_poll: Instant::now(),
            resumed: false,
        };
        let mut journals = vec![journal, lost];
        let (failed, err) = scanner
            .drain_journals(&mut journals)
            .expect_err("the second journal cannot be read");
        assert_eq!(failed, 1);
        let reached = journals[0].checkpoint().next_usn;
        assert!(reached >= target, "one buffer did not reach the new file");
        let (plan, _) = scanner.journal_failed(&mut journals, failed, &err);
        let only_broken = BTreeSet::from([broken.key.clone()]);
        assert_eq!(plan, Plan::Units(only_broken.clone()));
        assert_eq!(shared.read().unwrap().due().units, only_broken);
        assert_eq!(journals.len(), 1);
        drop(journals);
        drop(scanner);

        // Reopened, the store holds what the healthy volume's journal gave.
        let again = Arc::new(RwLock::new(State::loading()));
        let mut persistence = Persistence::at(store_path);
        assert!(persistence.load_into(&again, || true));
        let request = SearchRequest {
            query: Some("after.txt".into()),
            ..SearchRequest::default()
        };
        assert_eq!(
            again.read().unwrap().query(&request).unwrap().entries.len(),
            1
        );
        let saved = persistence.saved().unwrap();
        let checkpoint = saved
            .checkpoints
            .iter()
            .find(|checkpoint| checkpoint.volume == healthy.key)
            .unwrap();
        assert_eq!(checkpoint.next_usn, reached);
        let index = again.read().unwrap().index_cell();
        let resumed = resume_unit(
            &mut persistence,
            &saved,
            &index,
            &healthy,
            &note,
            &coverage(),
        )
        .expect("the replayed state resumes");
        // The test's own file, by its ID and its folder's: the volume may
        // hold other files of that name.
        let file = file_reference_number(&root.join("after.txt")).unwrap();
        let folder = file_reference_number(&root).unwrap();
        let mut named = false;
        resumed.names_in(&read_index(&index), &mut |id, parent, name, _| {
            named |= id == file && parent == folder && name == "after.txt";
        });
        assert!(named, "the new file's name was not saved");
    }

    /// A scanner of `roots` without the NTFS backend, whose watches
    /// `refuse` decides, on a state that knows nothing yet.
    fn watched_scanner(
        roots: Vec<PathBuf>,
        data: PathBuf,
        refuse: impl FnMut(&Path) -> bool + Send + 'static,
    ) -> (Scanner, SharedState) {
        let (attached, units) = Attached::start(Roots::Listed(roots.clone()), false);
        let shared: SharedState = Arc::new(RwLock::new(State::new(Vec::new())));
        shared.write().unwrap().set_units(units.clone());
        shared
            .write()
            .unwrap()
            .set_missing(attached.missing_conditions());
        let (mut watches, watch_rx) = WatchSet::new(data.clone());
        watches.refuse_with(refuse);
        let (_scan_tx, scan_rx) = mpsc::channel();
        let scanner = Scanner {
            shared: Arc::clone(&shared),
            persistence: Persistence::new(Store::in_memory().unwrap()),
            coverage: OwnedScope {
                roots: units.iter().flat_map(|unit| unit.roots.clone()).collect(),
                exclusions: Vec::new(),
                stop: Arc::new(AtomicBool::new(false)),
            },
            units,
            data_directory: data,
            ntfs_enabled: false,
            watches,
            scan_rx,
            watch_rx,
            unreadable: UnreadableRetry::default(),
            attached,
            suspended: BTreeSet::new(),
            next_drive_poll: Instant::now(),
            resumed: false,
        };
        (scanner, shared)
    }

    /// After a rebuild: how many entries are named like each of `names`,
    /// and that the index is complete with nothing outstanding.
    fn found_complete(shared: &SharedState, names: &[&str]) -> Vec<usize> {
        let state = shared.read().unwrap();
        let status = state.status();
        assert!(status.complete, "{:?}", status.conditions);
        assert!(status.conditions.is_empty(), "{:?}", status.conditions);
        names
            .iter()
            .map(|name| {
                let request = SearchRequest {
                    query: Some((*name).into()),
                    ..SearchRequest::default()
                };
                state.query(&request).unwrap().entries.len()
            })
            .collect()
    }

    /// A walk made while its root could not be watched misses what changes
    /// before the watch is armed: the root keeps its condition, and its
    /// unit is walked again once the watch is armed.
    #[test]
    fn a_walk_made_unwatched_is_made_again_once_the_watch_is_armed() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub").join("before.txt"), "x").unwrap();
        // The watch fails before the walk. The next attempt, after the walk
        // listed `sub`, succeeds, but a file is added to `sub` first.
        let late = root.join("sub").join("during.txt");
        let mut asked = 0;
        let (mut scanner, shared) =
            watched_scanner(vec![root.clone()], temp.0.join("data"), move |_| {
                asked += 1;
                if asked == 2 {
                    std::fs::write(&late, "x").unwrap();
                }
                asked == 1
            });

        assert!(scanner
            .rebuild(Plan::All, Vec::new(), None)
            .unwrap()
            .is_empty());
        assert_eq!(
            found_complete(&shared, &["before.txt", "during.txt"]),
            [1, 1]
        );
    }

    /// A unit whose drive goes away leaves the index and the store at once;
    /// listed in `config.json`, it says it is missing and asks for no scan,
    /// and when the drive is back it is scanned on its own (issue #94).
    #[test]
    fn a_unit_leaves_with_its_drive_and_is_scanned_when_it_is_back() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("here.txt"), "x").unwrap();
        let (mut scanner, shared) =
            watched_scanner(vec![root.clone()], temp.0.join("data"), |_| false);
        assert!(scanner
            .rebuild(Plan::All, Vec::new(), None)
            .unwrap()
            .is_empty());
        assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
        let volume = scanner.units[0].volume.clone();
        let stored = |scanner: &mut Scanner| {
            scanner
                .persistence
                .store()
                .unwrap()
                .load_entries()
                .unwrap()
                .len()
        };
        assert!(stored(&mut scanner) > 0);

        let mut journals = Vec::new();
        scanner.depart(&volume, &mut journals);
        assert!(scanner.units.is_empty() && scanner.coverage.roots.is_empty());
        assert_eq!(stored(&mut scanner), 0);
        {
            let state = shared.read().unwrap();
            let status = state.status();
            assert_eq!(status.indexed_entries, 0);
            assert!(!status.complete);
            let codes: Vec<&str> = status.conditions.iter().map(|c| c.code.as_str()).collect();
            assert_eq!(codes, [code::SCAN_DRIVE_MISSING]);
            assert!(state.due().is_empty());
        }
        assert_eq!(scanner.due(&journals), None);

        let plan = scanner
            .arrive(&volume, &mut journals)
            .expect("the listed root is back");
        assert_eq!(scanner.units.len(), 1);
        scanner.rebuild(plan, journals, None).unwrap();
        assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
        assert!(stored(&mut scanner) > 0);
    }

    /// With every listed root on a drive that is not connected, there is
    /// nothing to scan: the scan that drops the cached entries finds no gap
    /// of its own, and nothing is due until a drive comes (issue #94).
    #[test]
    fn listed_roots_all_missing_ask_for_no_scan() {
        let temp = TempDir::new();
        let assigned = compass_windows::logical_drives().unwrap();
        let free = ('D'..='Z')
            .rev()
            .map(|letter| PathBuf::from(format!("{letter}:\\")))
            .find(|root| !assigned.iter().any(|drive| path_eq(&drive.root, root)))
            .expect("a free drive letter");
        let (mut scanner, shared) =
            watched_scanner(vec![free.join("data")], temp.0.join("data"), |_| false);
        assert!(scanner.units.is_empty());
        scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
        let state = shared.read().unwrap();
        let status = state.status();
        let codes: Vec<&str> = status.conditions.iter().map(|c| c.code.as_str()).collect();
        assert_eq!(codes, [code::SCAN_DRIVE_MISSING]);
        assert!(!status.complete);
        assert!(state.due().is_empty());
        drop(state);
        assert_eq!(scanner.due(&[]), None);
    }

    /// A root first watched only after the second walk, while another root
    /// of its unit was what had that walk made, is walked a third time.
    #[test]
    fn a_root_watched_only_after_the_second_walk_is_walked_again() {
        let temp = TempDir::new();
        let (first, second) = (temp.0.join("a"), temp.0.join("b"));
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        // Both fail before the first walk. `a` is watched after it, which
        // has the unit walked again; `b` fails before that walk too, and is
        // watched after it, once a file has been added to it.
        let late = second.join("late.txt");
        let watched_second = second.clone();
        let (mut asked_first, mut asked_second) = (0, 0);
        let (mut scanner, shared) = watched_scanner(
            vec![first.clone(), second.clone()],
            temp.0.join("data"),
            move |path| {
                if path_eq(path, &watched_second) {
                    asked_second += 1;
                    if asked_second == 4 {
                        std::fs::write(&late, "x").unwrap();
                    }
                    asked_second < 4
                } else {
                    asked_first += 1;
                    asked_first == 1
                }
            },
        );

        assert!(scanner
            .rebuild(Plan::All, Vec::new(), None)
            .unwrap()
            .is_empty());
        assert_eq!(found_complete(&shared, &["late.txt"]), [1]);
    }

    #[test]
    fn scanner_stops_promptly_while_a_client_still_holds_a_rebuild_sender() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        for index in 0..20 {
            std::fs::write(root.join(format!("{index}.txt")), "x").unwrap();
        }
        let shared = Arc::new(RwLock::new(State::new(Vec::new())));
        let (scan_tx, scan_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let scanner = start_scanner(
            Arc::clone(&shared),
            Persistence::new(Store::in_memory().unwrap()),
            scan_rx,
            Roots::Listed(vec![root.clone()]),
            Vec::new(),
            temp.0.join("data"),
            false,
            Arc::clone(&stop),
        )
        .unwrap();
        scan_tx.send(ScanTrigger::Full).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while shared.read().unwrap().status().indexed_entries < 21 {
            assert!(Instant::now() < deadline, "initial scan never finished");
            thread::sleep(Duration::from_millis(10));
        }

        // `scan_tx` stays alive, like a pipe client thread blocked on a read.
        stop.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !scanner.is_finished() {
            assert!(
                Instant::now() < deadline,
                "scanner ignored the stop request"
            );
            thread::sleep(Duration::from_millis(10));
        }
        scanner.join().unwrap();
        drop(scan_tx);
    }
}
