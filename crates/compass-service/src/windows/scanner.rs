//! The indexing worker: full scans, journal polling and watcher updates.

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
    create_journals: bool,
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
    watches.sync(&initial_targets, &shared);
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
            // Drives gone, back or replaced since the last run, and which
            // units carry on, before any entry is served (issues #39, #94).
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
            // Only what is resumed (issues #39, #97).
            // Each read again before its entries are published: a drive that
            // changed since the probe waits for one (`StartPlan::changed`).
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
                suspended: BTreeSet::new(),
                next_drive_poll: Instant::now() + DRIVE_POLL_INTERVAL,
                resumed: false,
                held: BTreeSet::new(),
                removed: BTreeSet::new(),
                unloaded: BTreeSet::new(),
                deferred_reasons: Vec::new(),
                unverified: BTreeMap::new(),
                undecided: BTreeSet::new(),
                waiting_arrivals: Vec::new(),
                staged: BTreeMap::new(),
                caught_up: BTreeSet::new(),
            };
            // Then carry on from where the previous run stopped on each
            // volume the plan resumes, and scan the others.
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
    /// The roots of `coverage`, volume by volume.
    units: Vec<Unit>,
    data_directory: PathBuf,
    ntfs_enabled: bool,
    /// Whether a scan creates the change journal of a fixed NTFS volume
    /// that has none (`config.json`'s `create_journals`, issue #95).
    create_journals: bool,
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
    /// The units to scan once a drive poll positively finds their volume on
    /// its letter (`Attached::confirms`): their drive changed while they
    /// were read, or the last poll missed it. A unit that leaves meanwhile
    /// is not scanned, and neither is one resumed in its place (issue #94).
    held: BTreeSet<String>,
    /// The units a guard was told were removed (issue #104): watched again
    /// once a later poll positively finds their volume on their letter
    /// (`recover_removals`), if they have not departed by then.
    removed: BTreeSet<String>,
    /// The units kept in the store (`Persistence::keep`, issue #39) of
    /// which nothing is live: a start was to resume them, but their letter
    /// did not hold their volume any more, or a start could not tell nor
    /// park them. What the store holds of them is as the last run saved it,
    /// whatever the live state says is due. (Every save leaves a kept unit
    /// as the store holds it, so no scan waits for the polls to settle one.)
    unloaded: BTreeSet<String>,
    /// Why the scans held back were asked for (a journal that could not be
    /// read), given with the scan that runs them.
    deferred_reasons: Vec<String>,
    /// The units parked at start because who was on their letter could
    /// not be told (`StartPlan::unverified`), with until when they wait:
    /// neither scanned nor served until a poll positively finds their
    /// volume, which resumes them from where they were parked, or another
    /// one, which has them scanned. Past `UNVERIFIED_PATIENCE` they are
    /// scanned anyway, so a letter that cannot be read for good is not left
    /// unindexed, and that scan is published even if no poll read the
    /// volume's GUID: the one exception to publishing only what a letter
    /// positively holds (user decision 2026-11-29).
    unverified: BTreeMap<String, Instant>,
    /// The saved units the start could neither tell nor park
    /// (`Persistence::keep`) and does not index (a drive found
    /// automatically, when the drives could not be listed): kept in the
    /// store until a poll tells who is on their letter, however long that
    /// takes (`settle_undecided`).
    undecided: BTreeSet<String>,
    /// Drive roots where a volume arrived that is still known on a letter
    /// the last poll missed (`left_unsettled`): taken in once that letter is
    /// settled, at the next poll.
    waiting_arrivals: Vec<PathBuf>,
    /// The units resumed from saved or parked state whose entries are
    /// staged, hidden from search (user decision 2026-11-28, issue #39),
    /// until their journals have caught up and their letters are checked
    /// again (`reveal_staged`).
    staged: BTreeMap<String, Staged>,
    /// The units whose journals the last poll read to their end
    /// (`drain_journals`): a staged one among them may be served.
    caught_up: BTreeSet<String>,
}

/// What a staged unit is checked against before it is served.
#[derive(Clone, Debug)]
struct Staged {
    /// Who its volume was when it was saved or parked, if known.
    fingerprint: Option<Fingerprint>,
    /// Its saved root ID, for state saved before fingerprints were kept.
    root_id: u64,
    /// The parked file it was read back from, deleted once it is served.
    parked: Option<PathBuf>,
}

/// How long a unit whose volume could not be told at start waits for a
/// poll to tell it (`Scanner::unverified`) before it is scanned.
const UNVERIFIED_PATIENCE: Duration = Duration::from_secs(60);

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
    /// (see `resume_unit`), or everything when none can. Only the units
    /// `plan` resumes are tried: the cached entries of no other were
    /// published (`Persistence::load_into`). Those it found unverified wait
    /// for the drive polls (`unverified`).
    fn resume(&mut self, plan: StartPlan) -> (Vec<VolumeJournal>, Option<Plan>) {
        let until = Instant::now() + UNVERIFIED_PATIENCE;
        self.unverified = plan
            .unverified
            .iter()
            .map(|key| (key.clone(), until))
            .collect();
        if !self.unverified.is_empty() {
            self.next_drive_poll = Instant::now();
            // Being indexed while they wait.
            if let Ok(mut state) = self.shared.write() {
                for key in self.unverified.keys() {
                    state.await_probe(key);
                }
            }
        }
        // Kept so far: the units the start could neither tell nor park, and
        // those it found changed once their cached entries were read.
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
        // Nothing saved, or not in this format.
        let Some(saved) = self.persistence.saved() else {
            return (Vec::new(), Some(Plan::All));
        };
        let mut journals = Vec::new();
        let mut rest = BTreeSet::new();
        let mut failed = Vec::new();
        // Of `failed`, those whose letter does not hold their volume any
        // more: they wait for a probe, as for a change found by `load_into`.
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
                // A drive that cannot be confirmed again is not a journal
                // that cannot be resumed on a volume known to be there.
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
                // Stopping.
                Err(None) => return (Vec::new(), None),
            }
        }
        if !failed.is_empty() {
            // Published, but not resumed after all: not served while it is
            // scanned (issue #39), and neither is a unit resumed under it (a
            // volume mounted in one of its folders), whose entries go with
            // its subtree.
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
        // Not the kept ones: nothing says they are gone.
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
        // Staged, hidden since `load_into`, until their journals catch up.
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
                    root_id,
                    parked: plan.unparked.get(key).cloned(),
                },
            );
        }
        let scan = (!rest.is_empty() || !departed.is_empty()).then_some(Plan::Units(rest));
        (journals, scan)
    }

    /// A unit the start was to resume, `fingerprint`, whose letter did not
    /// hold its volume any more once its cached entries were read
    /// (`StartPlan::changed`) or while it was resumed, as for a journal
    /// batch that could not be confirmed (`batch_unconfirmed`): it is not
    /// scanned before a poll positively finds its volume on its letter
    /// (`held`), being indexed meanwhile, and what the store holds of it,
    /// the position the start was to carry on from, is kept as it is
    /// (`Persistence::keep`), however long the polls take, and parked if it
    /// turns out to be gone (`depart`). Who it was is known meanwhile, so
    /// that its arrival on another letter waits for its own to be settled
    /// (`left_unsettled`).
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

    /// Scan the units `plan` covers, keeping the others as they are, and
    /// return every unit's journal (see `scan_units`), or `None` when
    /// stopping. The journals of the units scanned are dropped first: they
    /// follow the index being replaced.
    ///
    /// A unit with a root that is unsettled (`WatchSet`: it could not be
    /// watched at some point since it was last walked, or its watch lost
    /// changes or ended, before the walk or during it) and is due is then
    /// scanned again: what changed on it meanwhile only a walk finds, and
    /// its condition stays until one is made with one watch whole
    /// throughout. Again while such a unit is due, at most as many times as
    /// there are roots: a root whose walk was to settle it and did not
    /// waits `RECOVERY_RETRY` before it is due again, keeping its
    /// condition, so each round either settles a root or stops one from
    /// being due.
    fn rebuild(
        &mut self,
        plan: Plan,
        journals: Vec<VolumeJournal>,
        reason: Option<String>,
    ) -> Option<Vec<VolumeJournal>> {
        let mut journals = self.scan_plan(plan, journals, reason)?;
        for _ in 0..self.coverage.roots.len() {
            let (again, roots) = self.unsettled_due();
            // Held back like any scan (issue #39): not one waiting for a
            // probe that positively finds its volume, nor one the last
            // probe missed; it is walked once that probe comes.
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

    /// The units with an unsettled root that is due to be walked again
    /// (`WatchSet::due`), and those roots. Not one waiting to be told
    /// (`unverified`), which `hold_back` keeps from every scan.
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
        // What a scan reads is served as it is read: nothing of it stays
        // staged (the kept ones stay hidden in the new index, `seed::keep`).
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
        // Watched from before the scan: a unit that turns out to have no
        // usable journal any more is then followed from before its walk, so
        // nothing that changes meanwhile is missed, if its watch can be
        // armed. The sync after the scan leaves watched only what needs it.
        let during = watch_targets(&self.coverage.roots, &kept_journals, self.ntfs_enabled);
        self.watches.sync(&during, &self.shared);
        let walked: Vec<PathBuf> = scan.iter().flat_map(|unit| unit.roots.clone()).collect();
        // What the watches of the walked roots report from here on, and
        // what they reported since the sync, is told with the scan as it is
        // published (`Walk::disturbed`), so that it is never published
        // complete with a change lost; the sync after the scan settles only
        // the roots whose watch stayed whole and quiet throughout.
        let mut walk = self.watches.begin_walk(&walked, &self.shared);
        let attached = &self.attached;
        // The units whose drive did not positively hold their volume when
        // their scan ended (`Rebuild::confirmed`).
        let unconfirmed = RefCell::new(BTreeSet::new());
        // The units not read because their drive was being removed when
        // their turn came (issue #104).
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
        // A unit whose confirmed scan replaced what was kept of it is live.
        let persistence = &self.persistence;
        self.unloaded.retain(|key| persistence.is_kept(key));
        let skipped = skipped.into_inner();
        // Nothing of one is live, and the store kept it as it was
        // (`Rebuild::admitted`): what departs then parks from that.
        self.unloaded.extend(skipped.iter().cloned());
        let mut unconfirmed = unconfirmed.into_inner();
        unconfirmed.extend(skipped);
        if !unconfirmed.is_empty() {
            // Not published (`seed::withhold`): scanned again once a poll,
            // which comes at once, positively finds the volume on its letter.
            // Its walk settles nothing.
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

    /// Hold back from `scan` what is not to be scanned yet (issue #94):
    ///
    /// - the units whose drive the last poll missed, or that wait for a
    ///   poll to find their volume (`held`): the next polls say whether it
    ///   is gone, and the unit leaves unscanned, or there, and it is
    ///   scanned then. Scanning it now would read a drive that may be going
    ///   away, which fails the scan;
    /// - the units waiting to be told at start (`unverified`).
    ///
    /// The others are scanned at once: what the store holds of a unit that
    /// may still be parked is kept through the save (`Persistence::keep`).
    fn hold_back(&mut self, scan: &mut Option<Plan>) {
        // Not scanned until the polls tell who is on their letter, or their
        // wait ends (`unverified`, issue #39).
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
    ///
    /// A path is read through its drive's letter, and what it reads is
    /// committed without a journal position, so only while the letter
    /// positively holds the unit's volume, before and after the read, and
    /// the unit waits for no drive poll (issue #94): a drive going away
    /// would have the path read as removed, a deletion no journal recorded,
    /// which a start resuming the volume would never undo. Otherwise the
    /// retry stays due.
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
            let held = || self.readable(&unit);
            if !held() {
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
                // Not removed first: nothing under it was read, and what the
                // journal placed there meanwhile is current.
                rescan_into(Path::new(path), &scope, &mut delta);
            }
            if !held() {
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

    /// Whether what is read of `unit` through its letter may be committed
    /// (issue #94), and read at all: it waits for no drive poll (`held`),
    /// the last poll did not miss it, its letter positively holds its volume
    /// now, and no guard of its roots was told the drive is being removed
    /// (issue #104).
    fn readable(&self, unit: &Unit) -> bool {
        !self.held.contains(&unit.key)
            && !self.attached.missed(&unit.volume)
            && self.attached.holds(&unit.volume)
            && !self.watches.leaving(&unit.roots)
    }

    /// Apply what the watches reported changed, unit by unit, as an
    /// incremental update, only while the unit is readable (`readable`),
    /// before the paths are read and after. A watched drive that may be
    /// going away, or that holds another volume now, would otherwise have
    /// its paths read as removed, or another volume's read into the index
    /// (issue #94). Its changes are dropped then: one that is gone leaves,
    /// and one that is still or again there is scanned once a poll finds
    /// it (`held`), which reads them too.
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
                // Changes were dropped: it is not settled until that scan.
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

    /// Take in what happened since the loop last looked: what a drive poll
    /// found changed (`changes`, when the drives were polled), then what the
    /// watches reported, adding the scans they call for to `scan`. In that
    /// order, so that a signal of a watch the poll dropped (its drive gone,
    /// or another volume on its letter) is not taken for one about what is
    /// watched now (issue #94). A root whose watch lost changes or ended
    /// says so at once (`watch.events_lost`), even while its scan waits for
    /// a probe; the units with an unsettled root that is due are scanned
    /// (`WatchSet::due`). Returns the reasons for those scans, and the
    /// paths the watches reported changed.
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
                // What a watch reported after it was dropped is not about
                // what is watched now: the root's journal covers it since,
                // or its drive went away, maybe with another one on its
                // letter now.
                WatchSignal::Paths(from, changed) => {
                    if self.watches.current(&from) {
                        paths.extend(changed);
                    }
                }
                // Only the root's guard now speaks for it (issue #104).
                WatchSignal::Removal(root, epoch) => {
                    if let Some(phase) = self.watches.removal(&root, epoch) {
                        self.removal_told(&root, phase);
                    }
                }
                // `ready_deferred`, below, says whether it lets a root be
                // armed.
                WatchSignal::Idle => {}
            }
        }
        // A root whose arm waited for its last watch to close is armed once
        // that is done (issue #104); then it is due, and walked.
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

    /// Follow what a drive poll found changed (issue #94): a drive that went
    /// away leaves the index at once, without a scan; one that came (or
    /// another volume on a drive's letter) is to be scanned, and so is one
    /// that may have changed unseen, and the units that waited for this
    /// poll (`held`) and are still indexed. Returns those scans.
    ///
    /// Every departure comes before any arrival (issue #39): a volume that
    /// left one letter for another, or two that swapped letters, is parked
    /// before its arrival looks for what was parked of it. An arrival of a
    /// volume still known on a letter that one poll missed waits until that
    /// letter is settled (`waiting_arrivals`), for the same reason.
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
        // Parked, if it can be, before its volume's arrival looks for it.
        self.settle_undecided();
        // Those that waited first, in the order they came.
        let mut arrivals: Vec<PathBuf> = std::mem::take(&mut self.waiting_arrivals)
            .into_iter()
            .chain(arrivals)
            .collect();
        arrivals.dedup_by(|later, earlier| path_eq(later, earlier));
        for volume in arrivals {
            if !self.attached.mounted(&volume) {
                // Gone again while it waited.
                continue;
            }
            if self.left_unsettled(&volume) {
                self.waiting_arrivals.push(volume);
            } else if let Some(more) = self.arrive(&volume, journals) {
                Plan::add(&mut plan, more);
            }
        }
        // Watching less may have let a root be watched that could not be
        // before: `take_in` has it walked once due (`unsettled_due`).
        // A journal that failed while its drive seemed gone is read again
        // once a poll positively finds its volume on its letter: a letter
        // that could not be read says nothing (issue #39), and reading it
        // again would only fail again.
        let attached = &self.attached;
        let units = &self.units;
        self.suspended.retain(|key| {
            !units
                .iter()
                .any(|unit| unit.key == *key && attached.confirms(&unit.volume))
        });
        // What waited for a poll that positively finds its volume on its
        // letter is scanned (`depart` took out what left). What this poll
        // could not tell about waits on: an unclear letter, or a GUID that
        // could not be read, is no evidence, and scanning on it would only
        // end unconfirmed again. Nor is a drive still being removed
        // (issue #104).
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
        // There after all: its scan replaces what the store keeps of it,
        // once it is confirmed (`seed`).
        if !found.is_empty() {
            Plan::add(&mut plan, Plan::Units(found));
        }
        if let Some(more) = self.settle_unverified(journals) {
            Plan::add(&mut plan, more);
        }
        plan
    }

    /// Whether the volume that arrived at `volume` (a drive root) is the
    /// volume of a unit on another letter that the last poll missed, not yet
    /// gone (issue #39): it moved there, and its arrival waits for its old
    /// letter's next poll, which parks what is known of it (`depart`) so the
    /// arrival can resume from it, or finds it there after all. A letter
    /// that is not there any more waits for nothing.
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

    /// The staged units whose own journals the last poll read to their end
    /// (`caught_up`, issue #39): each whose letter still holds the volume it
    /// was saved or parked as is served at once (`SearchIndex::reveal`),
    /// and the parked file it was read back from deleted. Any other has its
    /// staged entries discarded, never served, keeps its parked file, and
    /// waits, indexing, for a probe that positively finds its volume, which
    /// has it scanned (`held`). Its journal goes with its entries. A staged
    /// unit whose journal was held back or dropped waits as it is.
    fn reveal_staged(&mut self, journals: &mut Vec<VolumeJournal>) {
        if self.staged.is_empty() {
            return;
        }
        let Ok(index) = self.shared.read().map(|state| state.index_cell()) else {
            return;
        };
        // `caught_up` comes of the journals present in the poll just made.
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
                    saved_volume_is(staged.fingerprint.as_ref(), staged.root_id, &now)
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
                // What the store holds of it is still a checkpoint a start
                // could carry on from, if the volume turns out to have gone:
                // kept, and parked then, as for a batch that could not be
                // confirmed.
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

    /// The units parked at start because who was on their letter could not
    /// be told (`unverified`), once a poll positively finds a volume there,
    /// whatever changed, or their wait ends: resumed from where they were
    /// parked when it is their volume (`resume_parked`), scanned otherwise.
    /// Returns what is to be scanned.
    fn settle_unverified(&mut self, journals: &mut Vec<VolumeJournal>) -> Option<Plan> {
        let now = Instant::now();
        // Found means read in full, its GUID included: a volume whose GUID
        // cannot be read is not taken for one that has none.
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
                    self.resumed = true;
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

    /// The saved units not indexed that the start could neither tell nor
    /// park (`undecided`), once a poll tells who is on their letter: parked
    /// if they can be now, and their volume is then resumed if it is the one
    /// that arrives there; forgotten otherwise. Until then they stay in the
    /// store, however long that takes: the scans meanwhile keep them
    /// (`Persistence::keep`).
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
        // Still parked from the start: it stays parked.
        self.unverified.remove(&key);
        // Staged, never served: its parked file stays.
        self.staged.remove(&key);
        // Not scanned: it is not there. What comes on its letter is decided
        // on its own (`arrive`).
        self.held.remove(&key);
        self.removed.remove(&key);
        let kept = self.persistence.is_kept(&key);
        let as_saved = self.unloaded.remove(&key);
        let journal = journals
            .iter()
            .position(|journal| VolumeJournal::volume_key(journal.volume()) == key)
            .map(|at| journals.remove(at));
        let missing = self.attached.leave(&unit);
        // Kept to resume from when it comes back, if a start could resume
        // it: followed through its journal and nothing outstanding on it (a
        // rename half read is saved with its position, #96). A unit kept in
        // the store (`Persistence::keep`: a
        // journal batch that could not be confirmed, a unit the start could
        // not tell, or found changed) is there at a position a start could
        // carry on from, if the store still says so: as it was saved,
        // whatever is due on it live, when nothing of it is live
        // (`unloaded`).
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
        // A refusal keeps the file: the journal and the identity are read
        // apart, and what changed in between may not last. Age, the budget
        // and the volume's next parking delete it.
        if let Some(why) = parked_refusal(unit, &parked, &journal, &now, &self.coverage.exclusions)
        {
            return Err(Some(why.to_owned()));
        }
        // Read back only onto a letter that positively still holds it.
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
        // Indexing from here on, before any entry is searchable: the index
        // is replaying until the unit's journal has caught up.
        if let Ok(mut state) = self.shared.write() {
            state.resume_unit(unit.clone(), recovery);
        }
        let index = self.shared.read().map_err(|_| None)?.index_cell();
        // Staged: none of it is served until its journal has caught up and
        // its letter is checked again (issue #39, `reveal_staged`).
        {
            let mut live = write_index(&index);
            for root in &unit.roots {
                live.hide(&root.to_string_lossy());
            }
        }
        // Into the live index in steps, so searches go on meanwhile.
        let mut batch = Vec::with_capacity(4096);
        let mut loaded = 0usize;
        let flush = |batch: &mut Vec<compass_core::Entry>| {
            let mut index = write_index(&index);
            for entry in batch.drain(..) {
                index.insert(entry);
            }
        };
        // Each batch is served only while the letter still holds the volume
        // (issue #39): one that changes stops the load at the next batch.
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
        // What was loaded is taken out again, and what the store holds of
        // it forgotten; the parked file stays, to resume from later.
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
        // Its names are the unit's in the store now, under its key, wherever
        // it was parked from.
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
        // Still its volume on its letter before anything is replayed: if not
        // (it changed while it was read back), it leaves the index again,
        // and its parked file is what a later try resumes from.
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
        // Served, and its parked file deleted, once its journal has caught
        // up and its letter holds it still.
        self.staged.insert(
            unit.key.clone(),
            Staged {
                fingerprint: parked.note.volume.clone().or_else(|| Fingerprint::of(&now)),
                root_id: parked.checkpoint.root_id,
                parked: Some(parked.path.clone()),
            },
        );
        log::info(&format!(
            "{loaded} entries of {} back from where it was parked in {:.1?}",
            unit.volume.display(),
            started.elapsed()
        ));
        // Verified just now (`parked_refusal`); a file parked before
        // fingerprints were kept gets the one read.
        let fingerprint = parked.note.volume.clone().or_else(|| Fingerprint::of(&now));
        if let Ok(mut state) = self.shared.write() {
            state.set_fingerprint(&unit.key, fingerprint);
        }
        // Followed by its journal from here on: what the store holds of it
        // is the live state's, no longer kept as saved (issue #39). A batch
        // that cannot be confirmed keeps it again (`batch_unconfirmed`).
        self.persistence.release(&unit.key);
        self.unloaded.remove(&unit.key);
        Ok(VolumeJournal::resumed(volume, &checkpoint, tree))
    }

    /// The guard of the watched `root` was told of its drive's removal
    /// (issue #104), and its watch released: its unit is not read until a
    /// drive probe tells what became of it, which comes at once. The probes
    /// then have it depart, or, once its volume is positively there again
    /// and the removal failed or is over (`recover_removals`), watched and
    /// scanned again, which reads what changed meanwhile.
    fn removal_told(&mut self, root: &Path, phase: Phase) {
        let Some(unit) = unit_of(&self.units, root).cloned() else {
            return;
        };
        if phase == Phase::Gone {
            self.removed.insert(unit.key.clone());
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

    /// The units whose drive's removal failed, or that were removed
    /// (`removed`) and whose volume is back, as this poll positively finds
    /// it on their letter: their roots get new guards and watches at the
    /// next sync, and they are scanned once released from `held`. The poll
    /// came after the removal was taken in, so it is about the volume as it
    /// is since. A configured folder that is not there is then left to the
    /// usual watch and scan conditions.
    fn recover_removals(&mut self) {
        let back: Vec<Unit> = self
            .units
            .iter()
            .filter(|unit| {
                (self.removed.contains(&unit.key) || self.watches.stayed(&unit.roots))
                    && self.attached.holds(&unit.volume)
            })
            .cloned()
            .collect();
        for unit in back {
            let removed = self.removed.remove(&unit.key);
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
            // Scanned once released below, whether or not its removal's
            // signal was taken in yet: its watch was released meanwhile.
            self.held.insert(unit.key.clone());
            if let Ok(mut state) = self.shared.write() {
                state.await_probe(&unit.key);
            }
        }
    }

    /// The volume at `volume` is the one indexed, but it was missing from a
    /// poll, or its journal changed. A journal that still holds every record
    /// since its position carries on; otherwise what changed meanwhile only
    /// a scan finds. A watched volume is watched anew, since the old watch
    /// may have ended with the volume, and scanned.
    fn remounted(&mut self, volume: &Path, journals: &[VolumeJournal]) -> Option<Plan> {
        let key = identity(volume);
        // Its volume could not be told at start: `follow_drives` resumes or
        // scans it once a poll tells it.
        if self.unverified.contains_key(&key) {
            return None;
        }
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
    /// drive polls say what happened (`follow_drives`), and the next poll is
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
    /// taken for removed, say (issue #94). The batch was not committed, but
    /// the journal moved past it, so it is dropped (what the index knows by
    /// ID of the volume's files goes when it leaves or is scanned). The
    /// drives are polled at once, and the unit waits for a poll that
    /// positively finds its volume (`held`), being indexed meanwhile: if
    /// the volume is gone, it leaves unscanned, and what the store holds of
    /// it, as of its last committed batch, is kept meanwhile and parked when
    /// a start could carry on from it (`Persistence::keep`, `depart`); if it
    /// is there, it is scanned.
    fn batch_unconfirmed(&mut self, journals: &mut Vec<VolumeJournal>, at: usize) {
        let journal = journals.remove(at);
        let key = VolumeJournal::volume_key(journal.volume());
        log::info(&format!(
            "{} changed while its journal was read; the volume is scanned if it is still there",
            journal.volume().display()
        ));
        self.suspended.remove(&key);
        if let Some(unit) = self.units.iter().find(|unit| unit.key == key) {
            self.persistence.keep(unit, &self.units);
        }
        if let Ok(mut state) = self.shared.write() {
            state.await_probe(&key);
        }
        self.held.insert(key);
        self.next_drive_poll = Instant::now();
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

    /// Scan `plan`, the unit of a journal that could not be read, for
    /// `reason`, now or once it may be (`hold_back`): not while its drive
    /// waits for a poll. Returns every
    /// unit's journal, `journals` as they are when the scan waits, or `None`
    /// when stopping.
    fn rescan_failed(
        &mut self,
        plan: Plan,
        reason: String,
        journals: Vec<VolumeJournal>,
    ) -> Option<Vec<VolumeJournal>> {
        let mut now = Some(plan);
        self.hold_back(&mut now);
        self.deferred_reasons.push(reason);
        let Some(plan) = now else {
            return Some(journals);
        };
        let reason = std::mem::take(&mut self.deferred_reasons).join("; ");
        self.rebuild(plan, journals, Some(reason))
    }

    /// Drain the journals in bounded steps, one volume at a time, committing
    /// each buffer with the position its volume reached. Returns whether
    /// records remain to be read (the bound was hit). A journal that fails
    /// is read no further in this poll, and the others go on (issue #39): a
    /// journal that keeps failing must not keep a healthy one from catching
    /// up. The error says whether the others have records left, and lists,
    /// in order, the index of each journal that failed and why: one that
    /// could not be read needs its volume scanned again, one whose letter no
    /// longer holds its volume waits for the drive polls; the others have
    /// kept what they read.
    #[allow(clippy::type_complexity)]
    fn drain_journals(
        &mut self,
        journals: &mut [VolumeJournal],
    ) -> std::result::Result<bool, (bool, Vec<(usize, anyhow::Error)>)> {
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
        let mut failures = Vec::new();
        for _ in 0..MAX_JOURNAL_READS_PER_POLL {
            if scope.cancelled() || !pending.contains(&true) {
                break;
            }
            for (at, journal) in journals.iter_mut().enumerate() {
                // Between buffers: a buffer is applied whole, directories
                // read again after its records included (issue #110).
                if scope.cancelled() {
                    break;
                }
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
                let (delta, moved) = match replay_journal(journal, &scope, &denied) {
                    Ok(read) => read,
                    // Stopping: the buffer is not committed, and the caller
                    // saves nothing more (`Interrupted`).
                    Err(error) if error.is::<Interrupted>() => return Ok(true),
                    Err(error) => {
                        failures.push((at, error));
                        pending[at] = false;
                        continue;
                    }
                };
                // The records are this volume's, but the paths they named
                // were read through its letter: committed only when the
                // letter positively still holds it. The journal moved past
                // them, so it is read no further (`batch_unconfirmed`).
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
            &self.suspended,
        );
        // What the others committed is reported whatever failed; a failed
        // one's last batch was not committed.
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
        // Still replaying while anything is staged: it is served only once
        // checked (`reveal_staged`, which clears this).
        if !more && self.suspended.is_empty() && self.staged.is_empty() {
            // Caught up with everything written before this poll.
            if let Ok(mut state) = self.shared.write() {
                state.set_issue(REPLAY_ISSUE, None);
            }
        }
        Ok(more)
    }
}

/// What a start does with what the store holds, decided before any of it
/// is published (`plan_start`).
#[derive(Debug, Default, PartialEq, Eq)]
struct StartPlan {
    /// The units to resume from the store, whose cached entries are
    /// published (`Persistence::load_into`).
    resuming: BTreeSet<String>,
    /// Who the volume of each of them is, verified on its letter.
    fingerprints: BTreeMap<String, Fingerprint>,
    /// The units indexed now that were parked because who is on their letter
    /// could not be told (issue #39): resumed from where they were parked
    /// once a probe positively finds their volume, or scanned after a while
    /// (`Scanner::unverified`).
    unverified: BTreeSet<String>,
    /// The units of `resuming` whose letter no longer held their volume
    /// once their cached entries were read (`Persistence::load_into`), set
    /// after it: nothing of them was served. Each waits for a probe that
    /// positively finds its volume, which has it scanned (`Scanner::held`);
    /// if it is gone instead, what the store holds of it is parked.
    changed: BTreeSet<String>,
    /// The parked files read back into the store, by unit: deleted once the
    /// unit is resumed, and kept otherwise, to resume from later.
    unparked: BTreeMap<String, PathBuf>,
}

/// How a start reads the drives, given apart so tests can say what is on a
/// letter.
struct StartProbe<'a> {
    /// What is on the letter of a drive root (`Attached::found`).
    found: Box<dyn Fn(&Path) -> Found + 'a>,
    /// The change journal of the volume at a drive root.
    journal: JournalProbe<'a>,
}

/// How `StartProbe` reads the change journal of the volume at a drive root.
type JournalProbe<'a> = Box<dyn Fn(&Path) -> Option<UsnJournal> + 'a>;

impl StartProbe<'_> {
    /// The probe of a real start, through `attached`.
    fn of(attached: &Attached) -> StartProbe<'_> {
        StartProbe {
            found: Box::new(|root| attached.found(root)),
            journal: Box::new(|root| query_usn_journal(root).ok()),
        }
    }
}

/// Where a saved unit on a drive letter stands at a start, from what is on
/// its letter now (issue #39).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Standing {
    /// Its volume is on its letter.
    Here,
    /// Another volume is: its serial or GUID differs, or, for a note saved
    /// before identities were kept, its journal or root ID.
    Replaced,
    /// Nothing usable is on its letter.
    Gone,
    /// Nothing says either way: the letter or the GUID could not be read.
    Unknown,
}

/// Where the saved unit `note` stands with `found` on its letter. A note
/// saved before identities were kept has the checks of that time: the
/// journal and the root ID saved with its `checkpoint`.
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

/// Before the cached index is loaded: decide which units the start
/// resumes, the only ones whose cached entries it publishes (user decision,
/// 2026-11-28, issue #39), and settle what the store holds of the others.
/// `None` when stopping.
///
/// For each saved unit on a drive letter, by what is on the letter now
/// (`standing`):
///
/// - its volume (`Here`): kept, and resumed if its note allows it, its scope
///   is the same and its journal carries on; otherwise scanned, with
///   nothing of it published;
/// - another volume (`Replaced`): parked if a start could resume it,
///   otherwise forgotten, so nothing of another volume stays;
/// - none (`Gone`): parked if a start could resume it (issue #94);
///   otherwise left to `load_into`, which forgets what is not indexed now;
/// - unknown: parked if a start could resume it, and, if it is indexed now,
///   `unverified`; never forgotten for it, since a probe that fails says
///   nothing. One that could not be resumed anyway is scanned. One that
///   cannot be parked stays in the store as it is, through every save,
///   until a poll tells (`Persistence::keep`; `Scanner::undecided` when it
///   is not indexed now).
///
/// Then what was parked of a unit indexed now that is here again goes back
/// into the store, so the start resumes it like any other (`resume`), when
/// it could be resumed (`parked_refusal`). The parked volumes past their age
/// or the budget are deleted first, and once more after. The foreground
/// host never resumes, so it parks nothing.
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
                    // Kept in the store when it cannot be parked: nothing
                    // says it is gone.
                    Standing::Unknown => {
                        persistence.park_unit_keeping(key, roots, note, now, units)
                    }
                    _ => persistence.park_unit(key, roots, note, now),
                };
            // Waits for a probe to tell, whether it could be parked or not.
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
        // In place of everything saved under the volume's paths, so nothing
        // of another volume stays beside it.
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
    // What is resumed, now that the store holds what this start keeps.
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
                // A note saved before identities were kept gets the one its
                // letter's checks just verified.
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

/// Why a start cannot resume `unit`, whose volume is on its letter, from
/// `saved`, if it cannot: its note does not allow it, what is indexed on it
/// changed, or its journal does not carry on from the saved position.
/// `resume_unit` checks again, and reads the saved names.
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

/// Whether the letter of `unit` still holds the volume `fingerprint`, read
/// now (one without a fingerprint, a SUBST drive, is left to
/// `resume_unit`'s check of its root).
fn still_its_volume(unit: &Unit, fingerprint: Option<&Fingerprint>) -> bool {
    fingerprint.is_none_or(|fingerprint| {
        volume_identity(&unit.volume, false)
            .is_ok_and(|now| fingerprint.verdict(&now) == Verdict::Same)
    })
}

/// For a log line: where `parked` was parked from, when that is another
/// letter than `unit`'s.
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

/// The note of `parked` as `unit`'s: its scope moved to `unit`'s letter
/// when it was parked from another (issue #39). The configured roots and
/// exclusions are not moved: the note matches only when what is configured
/// on the new letter is what was on the old one.
fn parked_note_on(parked: &parked::Parked, unit: &Unit) -> UnitNote {
    UnitNote {
        scope: parked::scope_on(&parked.note.scope, &parked.checkpoint.volume, &unit.key),
        ..parked.note.clone()
    }
}

/// Whether `now`, read on a unit's letter, is the volume whose state was
/// saved with `fingerprint` and `root_id`: the same fingerprint (issue #39),
/// or, for state saved before fingerprints were kept, the same root ID.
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

/// Why `parked` cannot be resumed from for `unit`, whose volume is `now`
/// with the journal `journal`, if it cannot: what is configured on it is
/// not what was (its scope, moved to the unit's letter), it was not left
/// complete, its journal no longer holds every change since it was parked,
/// or it is not the volume that was parked. A refusal keeps the file: the
/// journal and the identity are read apart, so one refusal may come of a
/// drive that changed in between, and on its own letter what is configured
/// may still match. Its age, the budget and the volume's next parking delete
/// it (`parked.rs`).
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
    let now = volume_identity(&volume, false).map_err(|_| Some("its root cannot be read"))?;
    if saved_volume_is(saved_note.volume.as_ref(), checkpoint.root_id, &now) != Verdict::Same {
        return Err(Some("it is not the volume that was indexed"));
    }
    let tree = persistence
        .load_tree(checkpoint, Arc::clone(index), volume.clone(), || {
            !coverage.scope().cancelled()
        })
        .map_err(|_| Some("its saved file names cannot be read"))?
        // Stopping.
        .ok_or(None)?;
    Ok(VolumeJournal::resumed(volume, checkpoint, tree))
}

/// The volume keys of the journals (`keys`, in order) that a poll read to
/// their end (`pending` false): each has caught up on its own
/// (`Scanner::reveal_staged`), even when others failed (`failed`, their
/// positions), so that a journal that keeps failing does not keep the
/// others' units hidden. One held while its drive may be gone
/// (`suspended`), or one that failed, has not.
fn caught_up(
    keys: impl Iterator<Item = String>,
    pending: &[bool],
    failed: &[usize],
    suspended: &BTreeSet<String>,
) -> BTreeSet<String> {
    keys.zip(pending)
        .enumerate()
        .filter(|(at, (key, more))| !**more && !failed.contains(at) && !suspended.contains(key))
        .map(|(_, (key, _))| key)
        .collect()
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
        // A volume resumed from where it was parked replays at once.
        if std::mem::take(&mut scanner.resumed) {
            catching_up = true;
        }
        // Nothing is to be done about a unit that left since.
        // Nor about one waiting to be told (`unverified`): its scan or resume
        // reads it all.
        changed_paths.retain(|path| {
            !path_is_under(path, &scanner.data_directory)
                && unit_of(&scanner.units, path)
                    .is_some_and(|unit| !scanner.unverified.contains_key(&unit.key))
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
        scanner.hold_back(&mut scan);
        if let Some(plan) = scan.take() {
            // What the scan reads again needs no incremental pass; changes
            // on the units it keeps still do.
            changed_paths.retain(|path| !scanner.reads(&plan, path));
            // Only a scan of every unit puts the next check off: a scan of
            // some must not keep the others' check from coming (issue #93).
            if plan.reads_all(&scanner.units) {
                next_periodic = Instant::now() + RESCAN_INTERVAL;
            }
            let mut rescan_reasons = rescan_reasons;
            rescan_reasons.append(&mut scanner.deferred_reasons);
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
            // A buffer cut short by the stop changed the live tree without
            // being committed: nothing may be saved after it (`Interrupted`).
            if scanner.stopping() {
                return;
            }
            match drained {
                Ok(more) => {
                    catching_up = more;
                    // A unit whose journal has caught up is served once
                    // checked again (issue #39), or held for a probe.
                    scanner.reveal_staged(&mut journals);
                    if !more && scanner.suspended.is_empty() && scanner.staged.is_empty() {
                        if let Ok(mut state) = scanner.shared.write() {
                            state.set_issue(REPLAY_ISSUE, None);
                        }
                    }
                }
                Err((more, failures)) => {
                    // What the others have left is read at once; a failed
                    // one waits for the next poll, or the probe it asked for.
                    catching_up = more;
                    // The last first, so that removing one leaves the
                    // positions of the others as they were.
                    let mut rescan = None;
                    let mut reasons = Vec::new();
                    for (failed, err) in failures.into_iter().rev() {
                        // Drives that come and go are not broken journals
                        // (#94).
                        if err.is::<Unconfirmed>() {
                            scanner.batch_unconfirmed(&mut journals, failed);
                        } else if !scanner.journal_unreachable(&journals, failed) {
                            let (plan, reason) =
                                scanner.journal_failed(&mut journals, failed, &err);
                            Plan::add(&mut rescan, plan);
                            reasons.push(reason);
                        }
                    }
                    // Whatever failed, the units whose own journals have
                    // caught up are served.
                    scanner.reveal_staged(&mut journals);
                    if let Some(plan) = rescan {
                        let reason = reasons.join("; ");
                        match scanner.rescan_failed(plan, reason, std::mem::take(&mut journals)) {
                            Some(fresh) => journals = fresh,
                            None => return,
                        }
                        // The other journals may have fallen behind while
                        // it ran.
                        catching_up = !journals.is_empty();
                        next_journal_poll = Instant::now();
                    }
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
            // Still replaying while a unit is staged: it waits for a probe
            // (`batch_unconfirmed`), and its scan or departure ends it.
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

/// Why the units of the unsettled roots `roots` are walked again.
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

/// What the paths a watch reported changed are now, read again (`None`
/// when stopping).
fn watched_delta(changed_paths: &[PathBuf], scope: &Scope) -> Option<Delta> {
    let mut delta = Delta::default();
    for path in dedupe_paths(changed_paths, scope.roots, scope.exclusions) {
        if scope.cancelled() {
            return None;
        }
        // Before the path is read: a read of it goes through a link put
        // above it since the watch reported it (issue #126).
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
mod tests {
    use super::*;
    use crate::windows::drives::Probed;
    use crate::windows::state::State;
    use crate::windows::test_support::{junction, rename_with_retry, TempDir};
    use crate::windows::units::units_of;
    use crate::windows::watch::{Stage, RECOVERY_RETRY};
    use compass_core::{SearchRequest, Store};
    use compass_windows::file_reference_number;
    use std::sync::{Mutex, RwLock};

    /// The keys of `units`, as resumed.
    fn keys(units: &[Unit]) -> BTreeSet<String> {
        units.iter().map(|unit| unit.key.clone()).collect()
    }

    fn fingerprint(n: u32) -> Fingerprint {
        Fingerprint {
            guid: format!("\\\\?\\volume{{{n:08x}-0000-0000-0000-000000000000}}\\"),
            serial: n,
        }
    }

    /// The volume `fingerprint(n)`, with the journal `journal`.
    fn volume_numbered(n: u32, journal: u64) -> VolumeIdentity {
        VolumeIdentity {
            guid: Some(fingerprint(n).guid),
            serial: n,
            root_id: 5,
            journal: JournalState::Active(journal),
        }
    }

    /// What a start makes of each saved unit from what is on its letter
    /// (issue #39, user decisions 2026-11-28): only a unit verified to be
    /// its volume, whose journal carries on, is resumed, and only its
    /// entries are served. Another volume on a letter has what was saved
    /// parked, or dropped when it could not be resumed anyway; a letter that
    /// cannot be told has it parked and waits, and drops nothing.
    #[test]
    fn a_start_resumes_and_serves_only_units_verified_on_their_letter() {
        let temp = TempDir::new();
        let mut persistence = Persistence::at(temp.0.join("index.db"));
        let letters = ["e", "f", "g", "h", "i", "j", "k", "l", "m"];
        let unit = |letter: &str| units_of(&[PathBuf::from(format!("{letter}:\\"))]).remove(0);
        let number = |letter: &str| letters.iter().position(|l| *l == letter).unwrap() as u32 + 1;
        let journal_of = |letter: &str| 10 + u64::from(number(letter));
        let note = |letter: &str, resumable: bool| UnitNote {
            // `m`'s roots or exclusions changed since (issue #101).
            scope: match letter {
                "m" => "roots and exclusions of before".into(),
                _ => scope_note(&unit(letter), &[], true),
            },
            resumable,
            // `l` was saved before identities were kept.
            volume: (letter != "l").then(|| fingerprint(number(letter))),
        };
        let resumable: BTreeMap<&str, bool> = [
            ("e", true),  // here, journal carries on: resumed
            ("f", true),  // here, journal replaced: scanned
            ("g", true),  // another volume: parked
            ("h", false), // another volume: forgotten
            ("i", true),  // cannot be told: parked, waits
            ("j", false), // cannot be told: kept, scanned
            ("k", true),  // gone, not indexed now: parked
            ("l", true),  // saved before identities, checks hold: resumed
            ("m", true),  // here, but its scope changed: scanned
        ]
        .into();
        let units_saved: UnitNotes = letters
            .iter()
            .map(|letter| (unit(letter).key, note(letter, resumable[letter])))
            .collect();
        let checkpoints: Vec<Checkpoint> = letters
            .iter()
            .map(|letter| Checkpoint {
                volume: unit(letter).key,
                root_id: 5,
                journal_id: journal_of(letter),
                next_usn: 64,
                renames: Vec::new(),
            })
            .collect();
        let entries = letters
            .iter()
            .map(|letter| crate::test_support::entry(&format!("{}:\\a.txt", letter.to_uppercase())))
            .collect();
        persistence.save_for_test(entries, &checkpoints, &units_saved);

        let found = move |root: &Path| -> Found {
            let letter = root.to_string_lossy()[..1].to_lowercase();
            let n = number(&letter);
            match letter.as_str() {
                "e" | "f" | "l" | "m" => Found::Mounted(volume_numbered(n, 10 + u64::from(n))),
                "g" | "h" => Found::Mounted(volume_numbered(n + 100, 99)),
                "i" | "j" => Found::Unclear,
                _ => Found::Absent,
            }
        };
        let journal = move |root: &Path| -> Option<UsnJournal> {
            let letter = root.to_string_lossy()[..1].to_lowercase();
            let id = match letter.as_str() {
                "f" => 77,
                "g" | "h" => 99,
                "i" | "j" | "k" => return None,
                _ => 10 + u64::from(number(&letter)),
            };
            Some(UsnJournal {
                journal_id: id,
                first_usn: 0,
                next_usn: 100,
            })
        };
        let probe = StartProbe {
            found: Box::new(found),
            journal: Box::new(journal),
        };
        let indexed: Vec<Unit> = letters
            .iter()
            .filter(|letter| **letter != "k")
            .map(|letter| unit(letter))
            .collect();
        let plan = plan_start(
            &mut persistence,
            &indexed,
            &[],
            true,
            &probe,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            plan.resuming,
            BTreeSet::from([unit("e").key, unit("l").key])
        );
        assert_eq!(plan.unverified, BTreeSet::from([unit("i").key]));
        // `l`'s, from its letter's checks, which just held.
        assert_eq!(
            plan.fingerprints,
            BTreeMap::from([
                (unit("e").key, fingerprint(number("e"))),
                (unit("l").key, fingerprint(number("l"))),
            ])
        );
        let saved = persistence.saved().unwrap();
        let left: Vec<&str> = saved.units.keys().map(String::as_str).collect();
        assert_eq!(left, ["e:", "f:", "j:", "l:", "m:"]);
        let mut parked: Vec<String> = std::fs::read_dir(temp.0.join("parked"))
            .unwrap()
            .map(|file| file.unwrap().file_name().to_string_lossy()[..1].to_owned())
            .collect();
        parked.sort();
        assert_eq!(parked, ["g", "i", "k"]);

        // Only what is resumed is served.
        let shared = Arc::new(RwLock::new(State::loading()));
        assert!(persistence.load_into(
            &shared,
            &indexed,
            &mut plan.resuming.clone(),
            |_| true,
            || true
        ));
        let state = shared.read().unwrap();
        let mut served: Vec<String> = crate::windows::state::read_index(&state.index_cell())
            .active_entries()
            .map(|entry| entry.path)
            .collect();
        served.sort();
        assert_eq!(served, ["E:\\a.txt", "L:\\a.txt"]);
        // Loaded, but staged: nothing is served before their journals have
        // caught up and their letters are checked again.
        let cell = state.index_cell();
        let index = crate::windows::state::read_index(&cell);
        assert_eq!(index.hidden(), ["e:", "l:"]);
        let hits = index
            .search(&SearchRequest {
                query: Some("a.txt".into()),
                ..SearchRequest::default()
            })
            .unwrap();
        assert!(hits.is_empty(), "{hits:?}");
    }

    /// Staged entries are served once their journals have caught up only
    /// when the letter still holds the volume they were saved as (issue
    /// #39): then the parked file is deleted. Otherwise they are dropped
    /// unserved, the parked file stays, and the unit is scanned.
    #[test]
    fn staged_entries_are_served_only_once_their_volume_is_checked_again() {
        let temp = TempDir::new();
        let (mut scanner, shared, volume) = scanned_root(&temp);
        let unit = scanner.units[0].clone();
        let real = compass_windows::volume_identity(&volume, false).unwrap();
        let parked_file = temp.0.join("parked.db");
        let stage = |scanner: &mut Scanner, fingerprint: Option<Fingerprint>| {
            std::fs::write(&parked_file, "parked").unwrap();
            let index = shared.read().unwrap().index_cell();
            for root in &unit.roots {
                write_index(&index).hide(&root.to_string_lossy());
            }
            scanner.staged.insert(
                unit.key.clone(),
                Staged {
                    fingerprint,
                    root_id: real.root_id,
                    parked: Some(parked_file.clone()),
                },
            );
        };
        stage(&mut scanner, Fingerprint::of(&real));
        assert_eq!(found_complete(&shared, &["here.txt"]), [0]);
        // Its journal has not caught up (another one did): still hidden.
        scanner.caught_up = BTreeSet::from(["z:".to_owned()]);
        scanner.reveal_staged(&mut Vec::new());
        assert_eq!(found_complete(&shared, &["here.txt"]), [0]);
        assert!(scanner.staged.contains_key(&unit.key));
        // Its own has: served, and the parked file deleted.
        scanner.caught_up = BTreeSet::from([unit.key.clone()]);
        scanner.reveal_staged(&mut Vec::new());
        assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
        assert!(!parked_file.exists());

        // Another volume by then: dropped unserved, the parked file kept,
        // and the unit indexing until a probe has it scanned.
        let other = Fingerprint {
            serial: real.serial.wrapping_add(1),
            ..Fingerprint::of(&real).unwrap()
        };
        stage(&mut scanner, Some(other));
        // Its journal goes with its entries, and what the store holds of it
        // may still be parked if the volume turns out to have gone.
        let mut journals = vec![VolumeJournal::new(
            volume.clone(),
            UsnCursor {
                journal_id: 1,
                next_usn: 0,
            },
            crate::windows::volume::VolumeTree::new(volume.clone(), 5),
        )];
        scanner.reveal_staged(&mut journals);
        assert!(journals.is_empty());
        assert!(scanner.persistence.is_kept(&unit.key));
        assert!(scanner.staged.is_empty());
        assert!(scanner.held.contains(&unit.key));
        let state = shared.read().unwrap();
        assert!(state.status().indexing);
        let cell = state.index_cell();
        let index = crate::windows::state::read_index(&cell);
        assert!(index.hidden().is_empty());
        let here = temp.0.join("root").join("here.txt");
        assert!(!index.contains_path(&here.to_string_lossy()));
        drop(index);
        drop(state);
        assert!(parked_file.exists());
    }

    /// Volumes that swapped letters while no host ran resume on their new
    /// letters (issue #39): each saved one is parked, found again by its
    /// fingerprint and read back under its new letter. One moved to a free
    /// letter with an exclusion configured under its old one is not: the
    /// configuration does not follow the drive, so it is scanned.
    #[test]
    fn volumes_on_other_letters_resume_there_when_nothing_else_changed() {
        let temp = TempDir::new();
        let mut persistence = Persistence::at(temp.0.join("index.db"));
        let unit = |letter: &str| units_of(&[PathBuf::from(format!("{letter}:\\"))]).remove(0);
        let exclusions = [PathBuf::from("K:\\tmp")];
        // E: held volume 1, F: volume 2, K: volume 3.
        let saved: Vec<(&str, u32)> = vec![("e", 1), ("f", 2), ("k", 3)];
        let units_saved: UnitNotes = saved
            .iter()
            .map(|(letter, n)| {
                let note = UnitNote {
                    scope: scope_note(&unit(letter), &exclusions, true),
                    resumable: true,
                    volume: Some(fingerprint(*n)),
                };
                (unit(letter).key, note)
            })
            .collect();
        let checkpoints: Vec<Checkpoint> = saved
            .iter()
            .map(|(letter, n)| Checkpoint {
                volume: unit(letter).key,
                root_id: 5,
                journal_id: 10 + u64::from(*n),
                next_usn: 64,
                renames: Vec::new(),
            })
            .collect();
        let entries = saved
            .iter()
            .map(|(letter, _)| {
                crate::test_support::entry(&format!("{}:\\v.txt", letter.to_uppercase()))
            })
            .collect();
        persistence.save_for_test(entries, &checkpoints, &units_saved);

        // Now E: holds volume 2, F: volume 1, M: volume 3.
        let on = |letter: &str| -> Option<u32> {
            match letter {
                "e" => Some(2),
                "f" => Some(1),
                "m" => Some(3),
                _ => None,
            }
        };
        let letter = |root: &Path| root.to_string_lossy()[..1].to_lowercase();
        let probe = StartProbe {
            found: Box::new(move |root| match on(&letter(root)) {
                Some(n) => Found::Mounted(volume_numbered(n, 10 + u64::from(n))),
                None => Found::Absent,
            }),
            journal: Box::new(move |root| {
                on(&letter(root)).map(|n| UsnJournal {
                    journal_id: 10 + u64::from(n),
                    first_usn: 0,
                    next_usn: 100,
                })
            }),
        };
        let indexed = [unit("e"), unit("f"), unit("m")];
        let plan = plan_start(
            &mut persistence,
            &indexed,
            &exclusions,
            true,
            &probe,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(
            plan.resuming,
            BTreeSet::from([unit("e").key, unit("f").key])
        );
        assert_eq!(plan.fingerprints[&unit("e").key], fingerprint(2));
        assert_eq!(plan.fingerprints[&unit("f").key], fingerprint(1));
        let saved = persistence.saved().unwrap();
        let journal_of = |key: &str| {
            saved
                .checkpoints
                .iter()
                .find(|checkpoint| checkpoint.volume == key)
                .map(|checkpoint| checkpoint.journal_id)
        };
        assert_eq!(journal_of("e:"), Some(12));
        assert_eq!(journal_of("f:"), Some(11));
        assert_eq!(
            saved.units[&unit("e").key].scope,
            scope_note(&unit("e"), &exclusions, true)
        );
        // Volume 3 stays parked, for a start that finds it where it can
        // resume. The files read back stay until their resumes are
        // accepted (`Scanner::resume` deletes them).
        assert!(!saved.units.contains_key("m:"));
        let read_back: Vec<&String> = plan.unparked.keys().collect();
        assert_eq!(read_back, [&unit("e").key, &unit("f").key]);
        for path in plan.unparked.values() {
            parked::remove(path);
        }
        assert_eq!(parked::list(&temp.0.join("parked")).len(), 1);

        let shared = Arc::new(RwLock::new(State::loading()));
        assert!(persistence.load_into(
            &shared,
            &indexed,
            &mut plan.resuming.clone(),
            |_| true,
            || true
        ));
        let state = shared.read().unwrap();
        let mut served: Vec<String> = crate::windows::state::read_index(&state.index_cell())
            .active_entries()
            .map(|entry| entry.path)
            .collect();
        served.sort();
        // Each under its new letter: E:'s file was F:'s, and F:'s E:'s.
        assert_eq!(served, ["E:\\v.txt", "F:\\v.txt"]);
    }

    #[test]
    fn a_saved_unit_stands_by_its_fingerprint_or_by_the_checks_of_its_time() {
        let saved = UnitNote {
            scope: String::new(),
            resumable: true,
            volume: Some(fingerprint(1)),
        };
        let legacy = UnitNote {
            volume: None,
            ..saved.clone()
        };
        let checkpoint = Checkpoint {
            volume: "e:".into(),
            root_id: 5,
            journal_id: 11,
            next_usn: 64,
            renames: Vec::new(),
        };
        let here = Found::Mounted(volume_numbered(1, 11));
        let recreated = Found::Mounted(volume_numbered(1, 12));
        let other = Found::Mounted(volume_numbered(2, 11));
        let unread = Found::Mounted(VolumeIdentity {
            guid: None,
            ..volume_numbered(1, 11)
        });
        let stand = |note: &UnitNote, found: &Found| standing(note, Some(&checkpoint), found);
        assert_eq!(stand(&saved, &here), Standing::Here);
        // A journal created again on the same volume leaves it the same.
        assert_eq!(stand(&saved, &recreated), Standing::Here);
        assert_eq!(stand(&saved, &other), Standing::Replaced);
        assert_eq!(stand(&saved, &unread), Standing::Unknown);
        assert_eq!(stand(&saved, &Found::Unclear), Standing::Unknown);
        assert_eq!(stand(&saved, &Found::Absent), Standing::Gone);
        // Before identities were kept: its journal and root ID.
        assert_eq!(stand(&legacy, &here), Standing::Here);
        assert_eq!(stand(&legacy, &recreated), Standing::Replaced);
        let unknown_journal = Found::Mounted(VolumeIdentity {
            journal: JournalState::Unknown("access denied".into()),
            ..volume_numbered(1, 11)
        });
        assert_eq!(stand(&legacy, &unknown_journal), Standing::Unknown);
    }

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
                    volume: None,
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
        // A known directory that only gains an entry: no record names it,
        // yet its time changes (issue #110). The second's boundary is
        // crossed first, so that the change shows.
        std::thread::sleep(std::time::Duration::from_millis(1_100));
        write("keep\\added.txt", "e");

        // A run stopped while it replays: the stop cuts short the walk of
        // `dir-new` that the rename needs, so the buffer is abandoned and
        // nothing of it is saved (`Interrupted`).
        {
            use std::sync::atomic::Ordering;
            let shared = Arc::new(RwLock::new(State::loading()));
            let mut persistence = Persistence::at(store_path.clone());
            assert!(persistence.load_into(&shared, &units, &mut keys(&units), |_| true, || true));
            let index = shared.read().unwrap().index_cell();
            let saved = persistence.saved().unwrap();
            let mut journal = resume_unit(&mut persistence, &saved, &index, unit, &note, &coverage)
                .expect("the saved state resumes");
            let before = journal.checkpoint();
            coverage.stop.store(true, Ordering::SeqCst);
            let replayed = replay_journal(&mut journal, &coverage.scope(), &HashSet::new());
            coverage.stop.store(false, Ordering::SeqCst);
            let Err(error) = replayed else {
                panic!("a stopped replay returned a delta");
            };
            assert!(error.is::<Interrupted>(), "{error:#}");
            assert_eq!(journal.checkpoint(), before);
            assert_eq!(persistence.saved().unwrap().checkpoints, vec![before]);
        }

        // Second run: load, resume, replay.
        let shared = Arc::new(RwLock::new(State::loading()));
        let mut persistence = Persistence::at(store_path.clone());
        assert!(persistence.load_into(&shared, &units, &mut keys(&units), |_| true, || true));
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
        // Directories with their modification times, which a walk reads
        // from each directory itself.
        let describe = |entry: &compass_core::Entry| {
            let relative = Path::new(&entry.path).strip_prefix(&root).unwrap();
            let modified = entry.is_dir.then_some(entry.modified);
            (identity(relative), entry.size, modified)
        };
        let mut indexed: Vec<_> = shared
            .read()
            .unwrap()
            .index()
            .active_entries()
            .map(|entry| describe(&entry))
            .collect();
        let mut on_disk: Vec<_> = scope
            .walk(&coverage.roots)
            .unwrap()
            .entries
            .iter()
            .map(describe)
            .collect();
        indexed.sort();
        on_disk.sort();
        assert_eq!(indexed, on_disk);
        assert!(indexed
            .iter()
            .any(|(path, size, _)| path.ends_with("dir-new/inner/c.txt") && *size == Some(1)));

        // The replay was saved as it went: a third run starts from its end,
        // with the same index, and has nothing left to read.
        drop(journals);
        drop(persistence);
        let again = Arc::new(RwLock::new(State::loading()));
        let mut persistence = Persistence::at(store_path);
        assert!(persistence.load_into(&again, &units, &mut keys(&units), |_| true, || true));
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
                volume: None,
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
        assert!(persistence.load_into(&shared, &units, &mut keys(&units), |_| true, || true));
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
            create_journals: false,
            watches,
            scan_rx,
            watch_rx,
            unreadable: UnreadableRetry::default(),
            attached: Attached::start(Roots::Listed(roots.clone()), false).0,
            suspended: BTreeSet::new(),
            next_drive_poll: Instant::now(),
            resumed: false,
            held: BTreeSet::new(),
            removed: BTreeSet::new(),
            unloaded: BTreeSet::new(),
            deferred_reasons: Vec::new(),
            unverified: BTreeMap::new(),
            undecided: BTreeSet::new(),
            waiting_arrivals: Vec::new(),
            staged: BTreeMap::new(),
            caught_up: BTreeSet::new(),
        };
        // The broken one first: it does not keep the healthy one from being
        // read to its end in the same poll (issue #39).
        let mut journals = vec![lost, journal];
        let (more, mut failures) = scanner
            .drain_journals(&mut journals)
            .expect_err("the first journal cannot be read");
        assert!(!more, "the healthy journal was read to its end");
        assert_eq!(failures.len(), 1);
        let (failed, err) = failures.remove(0);
        assert_eq!(failed, 0);
        let reached = journals[1].checkpoint().next_usn;
        assert!(reached >= target, "one buffer did not reach the new file");
        assert_eq!(scanner.caught_up, BTreeSet::from([healthy.key.clone()]));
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
        assert!(persistence.load_into(&again, &units, &mut keys(&units), |_| true, || true));
        // Loaded (staged, so not searched: it is not served before a replay).
        let cell = again.read().unwrap().index_cell();
        let loaded = crate::windows::state::read_index(&cell)
            .active_entries()
            .filter(|entry| entry.name == "after.txt" && healthy.contains(Path::new(&entry.path)))
            .count();
        assert_eq!(loaded, 1);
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
            create_journals: false,
            watches,
            scan_rx,
            watch_rx,
            unreadable: UnreadableRetry::default(),
            attached,
            suspended: BTreeSet::new(),
            next_drive_poll: Instant::now(),
            resumed: false,
            held: BTreeSet::new(),
            removed: BTreeSet::new(),
            unloaded: BTreeSet::new(),
            deferred_reasons: Vec::new(),
            unverified: BTreeMap::new(),
            undecided: BTreeSet::new(),
            waiting_arrivals: Vec::new(),
            staged: BTreeMap::new(),
            caught_up: BTreeSet::new(),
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

    /// A unit waiting for a probe that positively finds its volume (`held`)
    /// is not walked by the follow-up of another scan because its watch can
    /// be armed now (issue #39): it is walked once that probe comes.
    #[test]
    fn a_held_unit_is_not_walked_when_its_watch_is_armed_by_another_scan() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("here.txt"), "x").unwrap();
        // Refused before the scan, armed after it.
        let mut asked = 0;
        let (mut scanner, shared) =
            watched_scanner(vec![root.clone()], temp.0.join("data"), move |_| {
                asked += 1;
                asked == 1
            });
        let key = scanner.units[0].key.clone();
        let volume = scanner.units[0].volume.clone();
        scanner.held.insert(key.clone());
        let found = |shared: &SharedState| {
            let request = SearchRequest {
                query: Some("here.txt".into()),
                ..SearchRequest::default()
            };
            shared
                .read()
                .unwrap()
                .query(&request)
                .unwrap()
                .entries
                .len()
        };
        // A scan of no unit, then the follow-up of the root watched again.
        scanner
            .rebuild(Plan::Units(BTreeSet::new()), Vec::new(), None)
            .unwrap();
        assert_eq!(found(&shared), 0, "walked while held");
        assert!(scanner.held.contains(&key));

        let changes = scanner.attached.observe(as_it_is(&volume));
        let mut scan = None;
        scanner.take_in(Some(changes), &mut Vec::new(), &mut scan);
        scanner.hold_back(&mut scan);
        assert_eq!(scan, Some(Plan::Units(BTreeSet::from([key]))));
        scanner.rebuild(scan.unwrap(), Vec::new(), None).unwrap();
        assert_eq!(found(&shared), 1);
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

    /// A probe that finds `volume` (a drive root) holding another volume.
    fn another_volume_on(volume: &Path) -> Probed {
        Probed {
            mounted: vec![(
                volume.to_path_buf(),
                compass_windows::VolumeIdentity {
                    guid: Some("\\\\?\\Volume{00000000-0000-0000-0000-0000000000ff}\\".into()),
                    serial: 0xff,
                    root_id: 1,
                    journal: compass_windows::JournalState::Absent,
                },
            )],
            unclear: Vec::new(),
        }
    }

    /// A scanner of one watched root, scanned, with the drive root it is on.
    fn scanned_root(temp: &TempDir) -> (Scanner, SharedState, PathBuf) {
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("here.txt"), "x").unwrap();
        let (mut scanner, shared) = watched_scanner(vec![root], temp.0.join("data"), |_| false);
        assert!(scanner
            .rebuild(Plan::All, Vec::new(), None)
            .unwrap()
            .is_empty());
        assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
        let volume = scanner.units[0].volume.clone();
        (scanner, shared, volume)
    }

    /// A volume that moves to a free letter shows there while its old
    /// letter has been missed only once (issue #39): its arrival waits for
    /// the poll that settles the old letter, so that what is known of it is
    /// parked first and the arrival can resume from it. Then it is taken in.
    #[test]
    fn a_volume_on_a_free_letter_arrives_once_its_old_letter_is_settled() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let free = ('D'..='Z')
            .rev()
            .map(|letter| PathBuf::from(format!("{letter}:\\")))
            .find(|root| !root.exists())
            .expect("a free drive letter");
        let (mut scanner, shared) =
            watched_scanner(vec![root, free.clone()], temp.0.join("data"), |_| false);
        assert_eq!(scanner.units.len(), 1);
        let volume = scanner.units[0].volume.clone();
        scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
        let real = compass_windows::volume_identity(&volume, false).unwrap();
        assert_eq!(
            shared.read().unwrap().fingerprint(&scanner.units[0].key),
            Fingerprint::of(&real).as_ref(),
            "a confirmed scan records who its volume is"
        );
        let moved = || Probed {
            mounted: vec![(free.clone(), real.clone())],
            unclear: Vec::new(),
        };
        let mut journals = Vec::new();
        let mut scan = None;

        // Its old letter missed once: the arrival waits.
        let changes = scanner.attached.observe(moved());
        assert_eq!(changes, [Change::Arrived(free.clone())]);
        scanner.take_in(Some(changes), &mut journals, &mut scan);
        assert_eq!(scanner.waiting_arrivals, std::slice::from_ref(&free));
        assert_eq!(scanner.units.len(), 1);

        // Gone from there: it departs, then the arrival is taken in.
        let changes = scanner.attached.observe(moved());
        assert_eq!(changes, [Change::Departed(volume)]);
        scanner.take_in(Some(changes), &mut journals, &mut scan);
        assert!(scanner.waiting_arrivals.is_empty());
        let keys: Vec<&str> = scanner.units.iter().map(|unit| unit.key.as_str()).collect();
        assert_eq!(keys, [identity(&free)]);
        assert!(scan.is_some_and(|plan| plan.covers(&identity(&free))));
    }

    /// A unit parked at start because who was on its letter could not be
    /// told is neither scanned nor resumed until a poll positively finds a
    /// volume there, without its letter changing (issue #39); past its wait
    /// it is scanned anyway.
    #[test]
    fn a_unit_unverified_at_start_waits_for_a_poll_that_tells_its_volume() {
        let temp = TempDir::new();
        let (mut scanner, _shared, volume) = scanned_root(&temp);
        let key = scanner.units[0].key.clone();
        scanner
            .unverified
            .insert(key.clone(), Instant::now() + UNVERIFIED_PATIENCE);
        let mut journals = Vec::new();

        // Held out of scans meanwhile.
        let mut scan = Some(Plan::All);
        scanner.hold_back(&mut scan);
        assert_eq!(scan, None);
        let unclear = Probed {
            mounted: Vec::new(),
            unclear: vec![volume.clone()],
        };
        let changes = scanner.attached.observe(unclear);
        let mut scan = None;
        scanner.take_in(Some(changes), &mut journals, &mut scan);
        assert!(scanner.unverified.contains_key(&key));
        assert_eq!(scan, None);

        // Positively there, with no change of letter: settled. Nothing is
        // parked of this watched unit, so it is scanned.
        let changes = scanner.attached.observe(as_it_is(&volume));
        scanner.take_in(Some(changes), &mut journals, &mut scan);
        assert!(scanner.unverified.is_empty());
        assert!(scan.is_some_and(|plan| plan.covers(&key)));

        // A wait that ends is a scan too, whatever the polls say.
        scanner.unverified.insert(key.clone(), Instant::now());
        let mut scan = None;
        let changes = scanner.attached.observe(Probed {
            mounted: Vec::new(),
            unclear: vec![volume],
        });
        scanner.take_in(Some(changes), &mut journals, &mut scan);
        assert!(scanner.unverified.is_empty());
        assert!(scan.is_some_and(|plan| plan.covers(&key)));
    }

    /// A unit the start was to resume whose letter no longer held its
    /// volume once its cached entries were read, with nothing parked of it
    /// (issue #39): neither scanned nor forgotten meanwhile, it waits,
    /// indexing, for the polls, however long they take, and what the store
    /// holds of it stays through the saves meanwhile. When its volume turns
    /// out to have moved to a free letter, that is parked before the arrival
    /// there looks for it.
    #[test]
    fn a_unit_changed_while_its_cache_was_read_is_parked_when_it_moved() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let free = ('D'..='Z')
            .rev()
            .map(|letter| PathBuf::from(format!("{letter}:\\")))
            .find(|root| !root.exists())
            .expect("a free drive letter");
        let (mut scanner, shared) = watched_scanner(
            vec![root.clone(), free.clone()],
            temp.0.join("data"),
            |_| false,
        );
        let unit = scanner.units[0].clone();
        let real = compass_windows::volume_identity(&unit.volume, false).unwrap();
        let saved = Fingerprint::of(&real).expect("a volume with a GUID");
        scanner.persistence = Persistence::at(temp.0.join("index.db"));
        scanner.persistence.save_for_test(
            vec![crate::test_support::entry(
                &root.join("a.txt").to_string_lossy(),
            )],
            &[Checkpoint {
                volume: unit.key.clone(),
                root_id: 5,
                journal_id: 1,
                next_usn: 64,
                renames: Vec::new(),
            }],
            &UnitNotes::from([(
                unit.key.clone(),
                UnitNote {
                    scope: scope_note(&unit, &[], false),
                    resumable: true,
                    volume: Some(saved.clone()),
                },
            )]),
        );
        let plan = StartPlan {
            changed: BTreeSet::from([unit.key.clone()]),
            fingerprints: BTreeMap::from([(unit.key.clone(), saved)]),
            ..StartPlan::default()
        };
        // As `load_into` does for it.
        let units = scanner.units.clone();
        scanner.persistence.keep(&unit, &units);
        let (mut journals, mut scan) = scanner.resume(plan);
        scanner.hold_back(&mut scan);
        assert_eq!(scan, None);
        assert!(scanner.held.contains(&unit.key));
        let status = shared.read().unwrap().status();
        assert!(status.indexing && !status.complete);

        // A save of the whole index meanwhile (a scan of another volume, a
        // retry after a failed write) leaves it as it is.
        let none = UnitNotes::new();
        scanner
            .persistence
            .replace_all(
                &compass_core::SearchIndex::default(),
                &mut [],
                &crate::windows::persistence::Notes {
                    units: &none,
                    full_scan_unix: None,
                    recovery: &[],
                },
            )
            .unwrap();
        let saved = scanner.persistence.saved().unwrap();
        assert!(saved.units.contains_key(&unit.key));
        assert!(saved
            .checkpoints
            .iter()
            .any(|checkpoint| checkpoint.volume == unit.key));

        // Missed on its letter, and there on a free one: the arrival waits.
        let moved = || Probed {
            mounted: vec![(free.clone(), real.clone())],
            unclear: Vec::new(),
        };
        let changes = scanner.attached.observe(moved());
        scanner.take_in(Some(changes), &mut journals, &mut scan);
        assert_eq!(scanner.waiting_arrivals, std::slice::from_ref(&free));
        assert!(scanner.persistence.saved_note(&unit.key).is_some());

        // Gone from its letter: parked, then the arrival is taken in.
        let changes = scanner.attached.observe(moved());
        assert_eq!(changes, [Change::Departed(unit.volume.clone())]);
        scanner.take_in(Some(changes), &mut journals, &mut scan);
        assert!(scanner.persistence.saved_note(&unit.key).is_none());
        let parked = std::fs::read_dir(temp.0.join("parked")).unwrap().count();
        assert_eq!(parked, 1, "what was saved of it is parked");
        let keys: Vec<&str> = scanner.units.iter().map(|unit| unit.key.as_str()).collect();
        assert_eq!(keys, [identity(&free)]);
    }

    /// A saved drive the start could neither tell nor park, and does not
    /// index (the drives could not be listed), stays in the store (issue
    /// #39): it is not forgotten as not indexed, and the scans that save the
    /// store anew keep it, for as long as no poll tells what is on its
    /// letter. Then it is parked, now that it can be.
    #[test]
    fn a_drive_that_could_not_be_told_nor_parked_is_kept_until_a_poll_tells() {
        let temp = TempDir::new();
        // A file where the parked volumes' folder goes: none can be parked.
        let in_the_way = temp.0.join("parked");
        std::fs::write(&in_the_way, "in the way").unwrap();
        let volume = volume_root(&temp.0).unwrap();
        let key = identity(&volume);
        let unit = units_of(std::slice::from_ref(&volume)).remove(0);
        let mut persistence = Persistence::at(temp.0.join("index.db"));
        persistence.save_for_test(
            vec![crate::test_support::entry(
                &volume.join("a.txt").to_string_lossy(),
            )],
            &[Checkpoint {
                volume: key.clone(),
                root_id: 5,
                journal_id: 1,
                next_usn: 64,
                renames: Vec::new(),
            }],
            &UnitNotes::from([(
                key.clone(),
                UnitNote {
                    scope: scope_note(&unit, &[], true),
                    resumable: true,
                    volume: Some(fingerprint(1)),
                },
            )]),
        );
        let probe = StartProbe {
            found: Box::new(|_| Found::Unclear),
            journal: Box::new(|_| None),
        };
        let plan = plan_start(
            &mut persistence,
            &[],
            &[],
            true,
            &probe,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(persistence.kept().collect::<Vec<_>>(), [&key]);
        let shared = Arc::new(RwLock::new(State::loading()));
        assert!(persistence.load_into(&shared, &[], &mut plan.resuming.clone(), |_| true, || true));
        assert!(persistence.saved_note(&key).is_some(), "kept at start");

        let (mut scanner, _shared) = watched_scanner(Vec::new(), temp.0.join("data"), |_| false);
        scanner.persistence = persistence;
        let (mut journals, mut scan) = scanner.resume(plan);
        assert_eq!(scanner.undecided, BTreeSet::from([key.clone()]));
        let still_saved = |scanner: &mut Scanner| {
            let saved = scanner.persistence.saved().unwrap();
            saved.units.contains_key(&key)
                && saved
                    .checkpoints
                    .iter()
                    .any(|checkpoint| checkpoint.volume == key)
        };
        // The scans do not wait for it, and keep it.
        scanner.hold_back(&mut scan);
        let plan = scan.take().expect("a scan at once");
        journals = scanner.rebuild(plan, journals, None).unwrap();
        assert!(still_saved(&mut scanner));

        // A poll that cannot read its letter says nothing, however often.
        for _ in 0..3 {
            let changes = scanner.attached.observe(Probed {
                mounted: Vec::new(),
                unclear: vec![volume.clone()],
            });
            scanner.take_in(Some(changes), &mut journals, &mut scan);
        }
        assert!(scanner.undecided.contains(&key));
        assert!(still_saved(&mut scanner));

        // Nothing on its letter: parked.
        std::fs::remove_file(&in_the_way).unwrap();
        let changes = scanner.attached.observe(Probed::default());
        scanner.take_in(Some(changes), &mut journals, &mut scan);
        assert!(scanner.undecided.is_empty());
        assert!(scanner.persistence.saved_note(&key).is_none());
        assert!(!scanner.persistence.is_kept(&key));
        assert_eq!(std::fs::read_dir(&in_the_way).unwrap().count(), 1);
    }

    /// A journal held while its drive seemed gone is read again only once a
    /// poll positively finds its volume (issue #39): a letter that cannot
    /// be read says nothing, and reading the journal again would only fail
    /// again, every poll.
    #[test]
    fn a_suspended_journal_waits_for_a_poll_that_finds_its_volume() {
        let temp = TempDir::new();
        let (mut scanner, _shared, volume) = scanned_root(&temp);
        let key = scanner.units[0].key.clone();
        scanner.attached.observe(as_it_is(&volume));
        scanner.suspended.insert(key.clone());
        let unclear = Probed {
            mounted: Vec::new(),
            unclear: vec![volume.clone()],
        };
        let changes = scanner.attached.observe(unclear);
        scanner.take_in(Some(changes), &mut Vec::new(), &mut None);
        assert!(scanner.suspended.contains(&key));
        let changes = scanner.attached.observe(as_it_is(&volume));
        scanner.take_in(Some(changes), &mut Vec::new(), &mut None);
        assert!(scanner.suspended.is_empty());
    }

    /// Each journal a poll read to its end has caught up on its own, even
    /// when another one failed in that poll (issue #39); the one that
    /// failed, one still reading and one held for the drive polls have not.
    #[test]
    fn journals_catch_up_on_their_own_whatever_another_did() {
        let keys = || ["b:", "e:", "f:", "g:"].map(String::from).into_iter();
        let suspended = BTreeSet::from(["g:".to_owned()]);
        let pending = [false, true, false, false];
        assert_eq!(
            caught_up(keys(), &pending, &[2], &suspended),
            BTreeSet::from(["b:".to_owned()])
        );
        assert_eq!(
            caught_up(keys(), &pending, &[], &suspended),
            BTreeSet::from(["b:".to_owned(), "f:".to_owned()])
        );
    }

    /// A scan asked of a unit whose drive the last poll missed waits for
    /// the next poll: gone, the unit leaves without a scan, which would
    /// have failed on the missing drive (issue #94); there, it is scanned.
    #[test]
    fn a_scan_waits_for_the_poll_that_says_whether_its_drive_is_gone() {
        let temp = TempDir::new();
        let (mut scanner, shared, volume) = scanned_root(&temp);
        let key = scanner.units[0].key.clone();
        let mut journals = Vec::new();
        let asked = || Some(Plan::Units(BTreeSet::from([key.clone()])));

        // Missed once, then gone.
        assert!(scanner.attached.observe(Probed::default()).is_empty());
        let mut scan = asked();
        scanner.hold_back(&mut scan);
        assert_eq!(scan, None);
        let gone = scanner.attached.observe(Probed::default());
        assert_eq!(gone, [Change::Departed(volume.clone())]);
        scanner.take_in(Some(gone), &mut journals, &mut scan);
        scanner.hold_back(&mut scan);
        assert_eq!(scan, None);
        assert!(scanner.units.is_empty() && scanner.held.is_empty());
        let status = shared.read().unwrap().status();
        let codes: Vec<&str> = status.conditions.iter().map(|c| c.code.as_str()).collect();
        assert_eq!(codes, [code::SCAN_DRIVE_MISSING]);

        // Missed once, then there again.
        let temp = TempDir::new();
        let (mut scanner, _shared, volume) = scanned_root(&temp);
        assert!(scanner.attached.observe(Probed::default()).is_empty());
        let mut scan = asked();
        scanner.hold_back(&mut scan);
        assert_eq!(scan, None);
        let here = Probed {
            mounted: vec![(
                volume.clone(),
                compass_windows::volume_identity(&volume, false).unwrap(),
            )],
            unclear: Vec::new(),
        };
        let back = scanner.attached.observe(here);
        assert_eq!(back, [Change::Remounted(volume)]);
        scanner.take_in(Some(back), &mut journals, &mut scan);
        scanner.hold_back(&mut scan);
        assert_eq!(scan, asked());
        assert!(scanner.held.is_empty());
    }

    /// A probe that finds `volume` (a drive root) as it really is.
    fn as_it_is(volume: &Path) -> Probed {
        Probed {
            mounted: vec![(
                volume.to_path_buf(),
                compass_windows::volume_identity(volume, false).unwrap(),
            )],
            unclear: Vec::new(),
        }
    }

    /// A unit whose drive held another volume when its scan ended: what the
    /// scan read is not published, the index is still indexing, and the
    /// unit is scanned again only once a poll positively finds its volume
    /// (issue #94). A poll that cannot tell keeps it waiting.
    #[test]
    fn a_scan_whose_drive_changed_meanwhile_is_withheld_until_a_poll_finds_the_volume() {
        let temp = TempDir::new();
        let (mut scanner, shared, volume) = scanned_root(&temp);
        let key = scanner.units[0].key.clone();
        let only = || Some(Plan::Units(BTreeSet::from([key.clone()])));
        // The polls take the letter to hold another volume than the one
        // the scan reads.
        scanner.attached.observe(another_volume_on(&volume));
        scanner.next_drive_poll = Instant::now() + DRIVE_POLL_INTERVAL;
        assert!(scanner
            .rebuild(only().unwrap(), Vec::new(), None)
            .unwrap()
            .is_empty());
        assert_eq!(scanner.held, BTreeSet::from([key.clone()]));
        assert!(scanner.next_drive_poll <= Instant::now());
        {
            let state = shared.read().unwrap();
            let status = state.status();
            assert!(status.indexing && !status.complete);
            let request = SearchRequest {
                query: Some("here.txt".into()),
                ..SearchRequest::default()
            };
            assert!(state.query(&request).unwrap().entries.is_empty());
        }
        // Asked for again meanwhile, it still waits.
        let mut scan = only();
        scanner.hold_back(&mut scan);
        assert_eq!(scan, None);

        // A letter that cannot be read says nothing.
        let unclear = Probed {
            mounted: Vec::new(),
            unclear: vec![volume.clone()],
        };
        let changes = scanner.attached.observe(unclear);
        scanner.take_in(Some(changes), &mut Vec::new(), &mut scan);
        assert_eq!(scan, None);
        assert_eq!(scanner.held, BTreeSet::from([key.clone()]));

        // Found as it is: scanned, and then searchable again.
        let changes = scanner.attached.observe(as_it_is(&volume));
        scanner.take_in(Some(changes), &mut Vec::new(), &mut scan);
        scanner.hold_back(&mut scan);
        assert_eq!(scan, only());
        assert!(scanner.held.is_empty());
        scanner.rebuild(scan.unwrap(), Vec::new(), None).unwrap();
        assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
    }

    /// A path denied to the service is read again only while its drive
    /// positively holds its volume: read while the drive is going away, it
    /// would be taken for removed (issue #94). It stays due meanwhile.
    #[test]
    fn a_denied_path_is_read_again_only_while_its_drive_is_there() {
        let temp = TempDir::new();
        let (mut scanner, shared, volume) = scanned_root(&temp);
        let root = scanner.units[0].roots[0].clone();
        let denied = root.join("denied");
        std::fs::create_dir_all(&denied).unwrap();
        std::fs::write(denied.join("inside.txt"), "x").unwrap();
        scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
        assert_eq!(found_complete(&shared, &["inside.txt"]), [1]);
        // Taken to be denied, and gone from the disk as if out of reach.
        let condition = Condition::warning(code::SCAN_ACCESS_DENIED, "access denied")
            .with_path(denied.display().to_string());
        {
            let mut state = shared.write().unwrap();
            let index = state.index_cell();
            state.finish_full_scan(crate::windows::state::FullScan {
                index,
                scanned: Vec::new(),
                whole: false,
                unreadable: vec![condition],
                rescan_reason: None,
                awaiting: Vec::new(),
            });
        }
        std::fs::remove_dir_all(&denied).unwrap();
        let key = compass_core::path_identity_key(&denied.display().to_string());
        let unreadable = || shared.read().unwrap().unreadable_paths().len();
        assert_eq!(unreadable(), 1);
        scanner.unreadable.paths.insert(key.clone(), Instant::now());
        let found = |shared: &SharedState| {
            let request = SearchRequest {
                query: Some("inside.txt".into()),
                ..SearchRequest::default()
            };
            shared
                .read()
                .unwrap()
                .query(&request)
                .unwrap()
                .entries
                .len()
        };

        // Missed by the last poll: not read again, and still due.
        scanner.attached.observe(Probed::default());
        scanner.retry_unreadable(None);
        assert_eq!(found(&shared), 1);
        assert_eq!(unreadable(), 1);
        assert!(scanner.unreadable.paths[&key] <= Instant::now());

        // There: read again, and found removed.
        scanner.attached.observe(as_it_is(&volume));
        scanner.retry_unreadable(None);
        assert_eq!(found(&shared), 0);
        assert_eq!(unreadable(), 0);
    }

    /// A scanned watched root holding `a\b\x.txt` and `here.txt`, with a
    /// folder `outside` beside it that holds `b\leak.txt`.
    fn scanned_nested_root(temp: &TempDir) -> (Scanner, SharedState, PathBuf) {
        let outside = temp.0.join("outside");
        std::fs::create_dir_all(outside.join("b")).unwrap();
        std::fs::write(outside.join("b").join("leak.txt"), "x").unwrap();
        std::fs::write(outside.join("b").join("inside.txt"), "x").unwrap();
        std::fs::write(outside.join("inside.txt"), "x").unwrap();
        let root = temp.0.join("root");
        std::fs::create_dir_all(root.join("a").join("b")).unwrap();
        std::fs::write(root.join("a").join("b").join("x.txt"), "x").unwrap();
        let (scanner, shared, volume) = scanned_root(temp);
        assert_eq!(found_complete(&shared, &["x.txt", "leak.txt"]), [1, 0]);
        (scanner, shared, volume)
    }

    /// Replace `root\a` by a junction to `target`, the real folder kept
    /// aside as `moved`.
    fn replace_a_with_a_junction(temp: &TempDir, target: &Path) {
        let a = temp.0.join("root").join("a");
        rename_with_retry(&a, temp.0.join("moved")).unwrap();
        junction(&a, target);
    }

    /// Fake that `denied` was found unreadable and is due for a retry.
    fn due_as_denied(scanner: &mut Scanner, shared: &SharedState, denied: &Path) {
        let condition = Condition::warning(code::SCAN_ACCESS_DENIED, "access denied")
            .with_path(denied.display().to_string());
        {
            let mut state = shared.write().unwrap();
            let index = state.index_cell();
            state.finish_full_scan(crate::windows::state::FullScan {
                index,
                scanned: Vec::new(),
                whole: false,
                unreadable: vec![condition],
                rescan_reason: None,
                awaiting: Vec::new(),
            });
        }
        assert_eq!(shared.read().unwrap().unreadable_paths().len(), 1);
        let key = compass_core::path_identity_key(&denied.display().to_string());
        scanner.unreadable.paths.insert(key, Instant::now());
    }

    /// A link a watch reports below a watched root is indexed as the entry
    /// it is, as a full scan lists it, and not walked into: what its
    /// target holds is out of scope (issue #126).
    #[test]
    fn a_link_reported_by_a_watch_is_indexed_without_its_target() {
        let temp = TempDir::new();
        let (mut scanner, shared, _volume) = scanned_root(&temp);
        let root = scanner.units[0].roots[0].clone();
        let outside = temp.0.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("insidejunction.txt"), "x").unwrap();
        let link = root.join("linkjunction");
        junction(&link, &outside);

        scanner.apply_watched(std::slice::from_ref(&link));
        assert_eq!(
            found_complete(&shared, &["linkjunction", "insidejunction.txt"]),
            [1, 0]
        );
    }

    /// A path a watch reported before a folder above it became a link is
    /// not in the root any more: it is removed, and nothing is read through
    /// the link (issue #126).
    #[test]
    fn a_path_reported_below_a_folder_that_became_a_link_is_removed() {
        let temp = TempDir::new();
        let (mut scanner, shared, _volume) = scanned_nested_root(&temp);
        let reported = scanner.units[0].roots[0].join("a").join("b");
        replace_a_with_a_junction(&temp, &temp.0.join("outside"));

        scanner.apply_watched(std::slice::from_ref(&reported));
        assert_eq!(found_complete(&shared, &["leak.txt", "x.txt"]), [0, 0]);
    }

    /// The link above the reported path is ruled out before the path is
    /// read: here the read fails with something other than not found, which
    /// would otherwise be a condition on the path (issue #126).
    #[test]
    fn a_link_above_a_path_is_ruled_out_before_the_path_is_read() {
        let temp = TempDir::new();
        let (mut scanner, shared, _volume) = scanned_nested_root(&temp);
        let a = scanner.units[0].roots[0].join("a");
        let reported = a.join("b");
        // A junction to itself: reading what is below it cannot be resolved.
        let moved = temp.0.join("moved");
        rename_with_retry(&a, &moved).unwrap();
        junction(&a, &a);
        let error = std::fs::symlink_metadata(&reported).unwrap_err();
        assert_ne!(error.kind(), std::io::ErrorKind::NotFound, "{error:?}");
        assert!(std::fs::symlink_metadata(&a).is_ok());

        scanner.apply_watched(std::slice::from_ref(&reported));
        assert_eq!(found_complete(&shared, &["x.txt"]), [0]);
    }

    /// A path denied to the service and replaced by a link is read again as
    /// the link it is, not followed, and no longer denied; what the index
    /// held below it from before goes, as a walk of the root lists the link
    /// alone (issue #126).
    #[test]
    fn a_denied_path_replaced_by_a_link_is_indexed_without_its_target() {
        let temp = TempDir::new();
        let (mut scanner, shared, volume) = scanned_nested_root(&temp);
        let root = scanner.units[0].roots[0].clone();
        let denied = root.join("denied");
        std::fs::create_dir_all(&denied).unwrap();
        std::fs::write(denied.join("earlier.txt"), "x").unwrap();
        scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
        assert_eq!(found_complete(&shared, &["earlier.txt"]), [1]);
        due_as_denied(&mut scanner, &shared, &denied);
        std::fs::remove_dir_all(&denied).unwrap();
        junction(&denied, &temp.0.join("outside"));

        scanner.attached.observe(as_it_is(&volume));
        scanner.retry_unreadable(None);
        assert!(shared.read().unwrap().unreadable_paths().is_empty());
        assert_eq!(
            found_complete(&shared, &["denied", "inside.txt", "earlier.txt"]),
            [1, 0, 0]
        );
    }

    /// The same when the folder above the denied path became the link
    /// (issue #126).
    #[test]
    fn a_denied_path_below_a_folder_that_became_a_link_is_settled_unread() {
        let temp = TempDir::new();
        let (mut scanner, shared, volume) = scanned_nested_root(&temp);
        let denied = scanner.units[0].roots[0].join("a").join("b");
        due_as_denied(&mut scanner, &shared, &denied);
        replace_a_with_a_junction(&temp, &temp.0.join("outside"));

        scanner.attached.observe(as_it_is(&volume));
        scanner.retry_unreadable(None);
        assert!(shared.read().unwrap().unreadable_paths().is_empty());
        assert_eq!(found_complete(&shared, &["inside.txt", "x.txt"]), [0, 0]);
    }

    /// A unit kept in the store while a probe has yet to tell what happened
    /// to its volume (issue #39) does not hold up the scans: a scan of the
    /// others, which saves the whole index, leaves what the store holds of
    /// it as it is. A confirmed scan of the unit itself replaces it.
    #[test]
    fn scans_keep_what_the_store_holds_of_a_unit_not_told_yet() {
        let temp = TempDir::new();
        let (mut scanner, _shared, _volume) = scanned_root(&temp);
        let elsewhere = Unit {
            key: "z:".into(),
            volume: PathBuf::from("Z:\\"),
            roots: vec![PathBuf::from("Z:\\")],
        };
        let note = UnitNote {
            scope: "z".into(),
            resumable: true,
            volume: Some(fingerprint(7)),
        };
        let mut notes = scanner.persistence.saved().unwrap().units;
        notes.insert(elsewhere.key.clone(), note.clone());
        let checkpoint = Checkpoint {
            volume: elsewhere.key.clone(),
            root_id: 5,
            journal_id: 3,
            next_usn: 96,
            renames: Vec::new(),
        };
        scanner
            .persistence
            .store()
            .unwrap()
            .apply_checkpointed(
                &[crate::test_support::entry("Z:\\kept.txt")],
                &[],
                &[compass_core::VolumeChange {
                    checkpoint: checkpoint.clone(),
                    files: Vec::new(),
                }],
                &[("units", &serde_json::to_string(&notes).unwrap())],
            )
            .unwrap();
        // Read back, as a start reads the notes.
        assert!(scanner.persistence.saved().is_some());
        let units = scanner.units.clone();
        scanner.persistence.keep(&elsewhere, &units);
        let stored = |scanner: &mut Scanner| -> Vec<String> {
            let mut paths: Vec<String> = scanner
                .persistence
                .store()
                .unwrap()
                .load_entries()
                .unwrap()
                .into_iter()
                .map(|entry| entry.path)
                .collect();
            paths.sort();
            paths
        };
        let root = scanner.units[0].roots[0].clone();
        std::fs::write(root.join("later.txt"), "x").unwrap();

        // No scan waits for it, and the save keeps it.
        let mut scan = Some(Plan::All);
        scanner.hold_back(&mut scan);
        assert_eq!(scan, Some(Plan::All));
        scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
        let saved = scanner.persistence.saved().unwrap();
        assert_eq!(saved.units.get(&elsewhere.key), Some(&note));
        assert!(saved.checkpoints.contains(&checkpoint));
        let paths = stored(&mut scanner);
        assert!(paths.contains(&"Z:\\kept.txt".to_owned()), "{paths:?}");
        assert!(paths.iter().any(|path| path.ends_with("later.txt")));
        assert!(scanner.persistence.is_kept(&elsewhere.key));

        // A unit scanned, its drive confirmed, is not kept any more.
        let own = scanner.units[0].clone();
        scanner.persistence.keep(&own, &units);
        std::fs::remove_file(root.join("later.txt")).unwrap();
        let plan = Plan::Units(BTreeSet::from([own.key.clone()]));
        scanner.rebuild(plan, Vec::new(), None).unwrap();
        assert!(!scanner.persistence.is_kept(&own.key));
        assert!(!stored(&mut scanner)
            .iter()
            .any(|path| path.ends_with("later.txt")));
        assert!(scanner.persistence.is_kept(&elsewhere.key));
    }

    /// What a watch reports of a unit whose drive the last poll missed is
    /// not read through its letter: the unit is scanned once a poll finds
    /// its volume instead (issue #94).
    #[test]
    fn watched_changes_wait_while_the_drive_may_be_going_away() {
        let temp = TempDir::new();
        let (mut scanner, shared, volume) = scanned_root(&temp);
        let key = scanner.units[0].key.clone();
        let root = scanner.units[0].roots[0].clone();
        let gone = root.join("here.txt");
        std::fs::remove_file(&gone).unwrap();
        scanner.attached.observe(Probed::default());
        scanner.apply_watched(std::slice::from_ref(&gone));
        let found = |name: &str| {
            let request = SearchRequest {
                query: Some(name.into()),
                ..SearchRequest::default()
            };
            shared
                .read()
                .unwrap()
                .query(&request)
                .unwrap()
                .entries
                .len()
        };
        assert_eq!(found("here.txt"), 1, "read as removed while it may be away");
        assert_eq!(scanner.held, BTreeSet::from([key.clone()]));
        let status = shared.read().unwrap().status();
        assert!(status.indexing && !status.complete);

        let changes = scanner.attached.observe(as_it_is(&volume));
        let mut scan = None;
        scanner.take_in(Some(changes), &mut Vec::new(), &mut scan);
        scanner.hold_back(&mut scan);
        assert_eq!(scan, Some(Plan::Units(BTreeSet::from([key]))));
        scanner.rebuild(scan.unwrap(), Vec::new(), None).unwrap();
        assert_eq!(found("here.txt"), 0);
    }

    /// The codes of the conditions outstanding, and whether the index is
    /// complete.
    fn outstanding(shared: &SharedState) -> (Vec<String>, bool) {
        let status = shared.read().unwrap().status();
        let codes = status.conditions.into_iter().map(|c| c.code).collect();
        (codes, status.complete)
    }

    /// What the state said as each scan was published (`outstanding`).
    type Publications = Arc<Mutex<Vec<(Vec<String>, bool)>>>;

    /// Have the scanner's watches count the scans published, and note what
    /// the state says as each is: before the sync after it settles
    /// anything.
    fn note_publications(scanner: &mut Scanner) -> Publications {
        let published = Arc::new(Mutex::new(Vec::new()));
        let notes = Arc::clone(&published);
        scanner.watches.hook_with(move |stage, _, shared| {
            if stage == Stage::Published {
                notes.lock().unwrap().push(outstanding(shared));
            }
        });
        published
    }

    /// A watch that ends while nothing is scanned (issue #99) says so at
    /// once: the index is not complete. Its unit is scanned, which watches
    /// the root anew, and is complete again once walked with the new watch.
    #[test]
    fn a_watch_that_ends_says_so_at_once_and_its_root_is_watched_and_walked_again() {
        let temp = TempDir::new();
        let (mut scanner, shared, _volume) = scanned_root(&temp);
        let root = scanner.units[0].roots[0].clone();
        let key = scanner.units[0].key.clone();
        scanner.watches.disturb(&root, true);

        let mut scan = None;
        let (reasons, _) = scanner.take_in(None, &mut Vec::new(), &mut scan);
        assert_eq!(reasons.len(), 1, "{reasons:?}");
        assert_eq!(scan, Some(Plan::Units(BTreeSet::from([key]))));
        assert_eq!(
            outstanding(&shared),
            (vec![code::WATCH_EVENTS_LOST.to_owned()], false)
        );

        scanner.rebuild(scan.unwrap(), Vec::new(), None).unwrap();
        assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
        std::fs::write(root.join("after.txt"), "x").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let tag = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match scanner.watch_rx.recv_timeout(left) {
                Ok(WatchSignal::Paths(tag, paths))
                    if paths.iter().any(|path| path.ends_with("after.txt")) =>
                {
                    break tag
                }
                Ok(_) => {}
                Err(error) => panic!("the new watch reported nothing: {error}"),
            }
        };
        assert!(scanner.watches.current(&tag));
        let mut scan = None;
        scanner.take_in(None, &mut Vec::new(), &mut scan);
        assert_eq!(scan, None, "nothing more to walk");
    }

    /// A loss taken in while the unit's drive was missed by the last probe
    /// says so although its scan waits for the next probe (issue #39): the
    /// index is not complete meanwhile.
    #[test]
    fn a_lost_watch_says_so_while_its_scan_waits_for_a_probe() {
        let temp = TempDir::new();
        let (mut scanner, shared, volume) = scanned_root(&temp);
        let root = scanner.units[0].roots[0].clone();
        let key = scanner.units[0].key.clone();
        let missed = scanner.attached.observe(Probed::default());
        assert!(missed.is_empty());
        scanner.watches.disturb(&root, false);

        let mut scan = None;
        scanner.take_in(Some(missed), &mut Vec::new(), &mut scan);
        scanner.hold_back(&mut scan);
        assert_eq!(scan, None);
        assert!(scanner.held.contains(&key));
        assert_eq!(
            outstanding(&shared),
            (vec![code::WATCH_EVENTS_LOST.to_owned()], false)
        );

        let back = scanner.attached.observe(as_it_is(&volume));
        let mut scan = None;
        scanner.take_in(Some(back), &mut Vec::new(), &mut scan);
        scanner.hold_back(&mut scan);
        assert_eq!(scan, Some(Plan::Units(BTreeSet::from([key]))));
        scanner.rebuild(scan.unwrap(), Vec::new(), None).unwrap();
        assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
    }

    /// A scan is never published complete while the watch of a root it
    /// walked lost changes or ended, whether that came between the watches'
    /// sync before the walk and the walk, or during the walk (issue #99).
    /// The root is walked again at once, and the second walk settles it.
    #[test]
    fn a_scan_is_not_published_complete_when_a_walked_watch_lost_changes() {
        for when in [Stage::Synced, Stage::Walking] {
            let temp = TempDir::new();
            let (mut scanner, shared, _volume) = scanned_root(&temp);
            let root = scanner.units[0].roots[0].clone();
            let published = Arc::new(Mutex::new(Vec::new()));
            let (notes, armed) = (Arc::clone(&published), Arc::new(Mutex::new(true)));
            scanner.watches.hook_with(move |stage, watches, shared| {
                if stage == when && std::mem::take(&mut *armed.lock().unwrap()) {
                    watches.disturb(&root, when == Stage::Synced);
                }
                if stage == Stage::Published {
                    notes.lock().unwrap().push(outstanding(shared));
                }
            });

            scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
            // The second walk's publication still shows the loss: the sync
            // right after it settles the root.
            let lost = (vec![code::WATCH_EVENTS_LOST.to_owned()], false);
            assert_eq!(*published.lock().unwrap(), [lost.clone(), lost], "{when:?}");
            assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
        }
    }

    /// A watch that ends while another unit, or none, is scanned keeps that
    /// scan from being published complete, though the root is not walked by
    /// it; the scan's sync arms the root anew, and the root keeps what its
    /// old watch reported: it is walked again, and only then complete.
    #[test]
    fn a_watch_replaced_during_the_scan_of_another_unit_keeps_its_loss() {
        let temp = TempDir::new();
        let (mut scanner, shared, _volume) = scanned_root(&temp);
        let root = scanner.units[0].roots[0].clone();
        let published = Arc::new(Mutex::new(Vec::new()));
        let (notes, armed) = (Arc::clone(&published), Arc::new(Mutex::new(true)));
        scanner.watches.hook_with(move |stage, watches, shared| {
            if stage == Stage::Walking && std::mem::take(&mut *armed.lock().unwrap()) {
                watches.disturb(&root, true);
            }
            if stage == Stage::Published {
                notes.lock().unwrap().push(outstanding(shared));
            }
        });

        scanner
            .rebuild(Plan::Units(BTreeSet::new()), Vec::new(), None)
            .unwrap();
        let published = published.lock().unwrap();
        assert_eq!(published.len(), 2, "a follow-up walked the root");
        assert_eq!(
            published[0],
            (vec![code::WATCH_EVENTS_LOST.to_owned()], false)
        );
        assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
    }

    /// A root whose watch loses changes in every walk is walked again once,
    /// then waits `RECOVERY_RETRY` with its condition kept, while another
    /// root that could not be watched at first is still settled; drive
    /// polls and later passes ask for nothing before the wait is over.
    #[test]
    fn a_root_that_keeps_losing_changes_is_walked_again_once_then_waits() {
        let temp = TempDir::new();
        let (troubled, other) = (temp.0.join("troubled"), temp.0.join("other"));
        std::fs::create_dir_all(&troubled).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let refused_once = other.clone();
        let mut asked = 0;
        let (mut scanner, shared) = watched_scanner(
            vec![troubled.clone(), other.clone()],
            temp.0.join("data"),
            move |path| {
                if !path_eq(path, &refused_once) {
                    return false;
                }
                asked += 1;
                asked == 1
            },
        );
        let walks = Arc::new(Mutex::new(0));
        let counted = Arc::clone(&walks);
        let disturbed = troubled.clone();
        scanner.watches.hook_with(move |stage, watches, _| {
            if stage == Stage::Walking {
                *counted.lock().unwrap() += 1;
                watches.disturb(&disturbed, false);
            }
        });

        scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
        assert_eq!(*walks.lock().unwrap(), 2, "one walk again, not more");
        assert_eq!(
            outstanding(&shared),
            (vec![code::WATCH_EVENTS_LOST.to_owned()], false)
        );
        let status = shared.read().unwrap().status();
        assert_eq!(
            status.conditions[0].path.as_deref(),
            Some(troubled.display().to_string().as_str()),
            "the other root is settled"
        );
        drop(status);
        for _ in 0..3 {
            let mut scan = None;
            scanner.take_in(Some(Vec::new()), &mut Vec::new(), &mut scan);
            assert_eq!(scan, None);
        }

        scanner.watches.pass_time(RECOVERY_RETRY);
        let mut scan = None;
        scanner.take_in(None, &mut Vec::new(), &mut scan);
        assert_eq!(
            scan,
            Some(Plan::Units(BTreeSet::from([scanner.units[0].key.clone()])))
        );
    }

    /// A watched folder removed ends its watch (issue #99): its unit is
    /// scanned once, which cannot watch it, and nothing more is asked while
    /// it is missing. Once it is back, the next sync watches it, and it is
    /// walked again at once and complete.
    #[test]
    fn a_removed_watched_folder_is_tried_once_then_walked_once_back() {
        let temp = TempDir::new();
        let (gone, other) = (temp.0.join("gone"), temp.0.join("other"));
        std::fs::create_dir_all(&gone).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("here.txt"), "x").unwrap();
        let (mut scanner, shared) = watched_scanner(
            vec![gone.clone(), other.clone()],
            temp.0.join("data"),
            |_| false,
        );
        scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
        assert_eq!(found_complete(&shared, &["here.txt"]), [1]);

        std::fs::remove_dir_all(&gone).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let scan = loop {
            let mut scan = None;
            scanner.take_in(None, &mut Vec::new(), &mut scan);
            if scan.is_some() {
                break scan;
            }
            assert!(Instant::now() < deadline, "the removal was not reported");
            std::thread::sleep(Duration::from_millis(20));
        };
        let walks = note_publications(&mut scanner);
        scanner.rebuild(scan.unwrap(), Vec::new(), None).unwrap();
        assert_eq!(walks.lock().unwrap().len(), 1, "tried once");
        assert_eq!(
            outstanding(&shared),
            (
                vec![
                    code::SCAN_FAILED.to_owned(),
                    code::WATCH_UNAVAILABLE.to_owned()
                ],
                false
            )
        );
        for _ in 0..3 {
            let mut scan = None;
            scanner.take_in(Some(Vec::new()), &mut Vec::new(), &mut scan);
            assert_eq!(scan, None);
        }

        // Back: a scan of no unit syncs the watches, which watch it, and the
        // follow-up walks it.
        std::fs::create_dir_all(&gone).unwrap();
        scanner
            .rebuild(Plan::Units(BTreeSet::new()), Vec::new(), None)
            .unwrap();
        assert_eq!(walks.lock().unwrap().len(), 3);
        assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
    }

    /// What a watch that the drive poll then drops reported, because
    /// another volume is on its letter, is not about the volume there now:
    /// its paths and its lost changes are ignored, so they cannot undo what
    /// the poll did (issue #94).
    #[test]
    fn a_signal_of_a_watch_the_poll_drops_is_ignored() {
        let temp = TempDir::new();
        let (mut scanner, shared, volume) = scanned_root(&temp);
        let root = scanner.units[0].roots[0].clone();
        std::fs::write(root.join("later.txt"), "x").unwrap();
        let tag = loop {
            if let WatchSignal::Paths(tag, _) = scanner
                .watch_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("the watch reported something")
            {
                break tag;
            }
        };
        assert!(scanner.watches.current(&tag));
        let (signals, watch_rx) = mpsc::channel();
        scanner.watch_rx = watch_rx;
        signals
            .send(WatchSignal::Paths(tag, vec![root.join("later.txt")]))
            .unwrap();
        scanner.watches.disturb(&root, false);

        let replaced = scanner.attached.observe(another_volume_on(&volume));
        assert_eq!(replaced, [Change::Replaced(volume)]);
        let mut scan = None;
        let (reasons, paths) = scanner.take_in(Some(replaced), &mut Vec::new(), &mut scan);
        assert!(reasons.is_empty(), "{reasons:?}");
        assert!(paths.is_empty());
        let status = shared.read().unwrap().status();
        assert!(
            !status
                .conditions
                .iter()
                .any(|condition| condition.code == code::WATCH_EVENTS_LOST),
            "{:?}",
            status.conditions
        );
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

    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_NOTIFY_ACTION_DEVICEQUERYREMOVE, CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED,
        CM_NOTIFY_ACTION_DEVICEREMOVECOMPLETE,
    };

    fn entries_named(shared: &SharedState, name: &str) -> usize {
        let request = SearchRequest {
            query: Some(name.into()),
            ..SearchRequest::default()
        };
        shared
            .read()
            .unwrap()
            .query(&request)
            .unwrap()
            .entries
            .len()
    }

    fn stored_entries(scanner: &mut Scanner) -> usize {
        scanner
            .persistence
            .store()
            .unwrap()
            .load_entries()
            .unwrap()
            .len()
    }

    /// A watched drive about to be removed (issue #104): its unit is held,
    /// nothing reads it (a scan asked of it waits), and once the polls miss
    /// it twice it departs as any drive that leaves.
    #[test]
    fn a_drive_being_removed_is_held_unread_and_departs() {
        let temp = TempDir::new();
        let (mut scanner, shared, volume) = scanned_root(&temp);
        let key = scanner.units[0].key.clone();
        let root = scanner.units[0].roots[0].clone();
        let mut journals = Vec::new();
        let mut scan = None;

        scanner
            .watches
            .notify_removal(&root, CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
        scanner.take_in(None, &mut journals, &mut scan);
        assert!(scanner.held.contains(&key));
        assert!(!scanner.watches.is_watched(&root));
        let (codes, complete) = outstanding(&shared);
        assert_eq!(codes, [code::WATCH_EVENTS_LOST]);
        assert!(!complete);
        let mut asked = Some(Plan::Units(BTreeSet::from([key.clone()])));
        scanner.hold_back(&mut asked);
        assert_eq!(asked, None, "not scanned while it leaves");

        scanner
            .watches
            .notify_removal(&root, CM_NOTIFY_ACTION_DEVICEREMOVECOMPLETE);
        scanner.take_in(None, &mut journals, &mut scan);
        assert!(scanner.removed.contains(&key));
        assert!(scanner.attached.observe(Probed::default()).is_empty());
        let gone = scanner.attached.observe(Probed::default());
        assert_eq!(gone, [Change::Departed(volume)]);
        scanner.take_in(Some(gone), &mut journals, &mut scan);
        assert_eq!(scan, None);
        assert!(scanner.units.is_empty() && scanner.removed.is_empty());
        let (codes, _) = outstanding(&shared);
        assert_eq!(codes, [code::SCAN_DRIVE_MISSING]);
    }

    /// A removal that fails (another program holds the drive): once a poll
    /// positively finds the volume, the root is watched again and the unit
    /// scanned once, which reads what changed while it was not watched.
    #[test]
    fn a_removal_that_fails_has_the_drive_watched_again_and_scanned() {
        // The signals taken in before the poll that finds the volume, or
        // both actions before the scanner looks, with a poll due: then the
        // poll comes first.
        for signals_first in [true, false] {
            failed_removal(signals_first);
        }
    }

    fn failed_removal(signals_first: bool) {
        let temp = TempDir::new();
        let (mut scanner, shared, volume) = scanned_root(&temp);
        let key = scanner.units[0].key.clone();
        let root = scanner.units[0].roots[0].clone();
        let mut journals = Vec::new();
        let mut scan = None;
        scanner
            .watches
            .notify_removal(&root, CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
        std::fs::write(root.join("meanwhile.txt"), "x").unwrap();
        scanner
            .watches
            .notify_removal(&root, CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED);
        if signals_first {
            scanner.take_in(None, &mut journals, &mut scan);
            assert_eq!(scan, None);
            assert!(scanner.held.contains(&key));
        }
        let changes = scanner.attached.observe(as_it_is(&volume));
        scanner.take_in(Some(changes), &mut journals, &mut scan);
        assert_eq!(scan, Some(Plan::Units(BTreeSet::from([key.clone()]))));
        assert!(!scanner.watches.leaving(std::slice::from_ref(&root)));
        let (codes, complete) = outstanding(&shared);
        assert_eq!(codes, [code::WATCH_EVENTS_LOST], "the gap is told");
        assert!(!complete);
        scanner.hold_back(&mut scan);
        scanner
            .rebuild(scan.take().unwrap(), journals, None)
            .unwrap();
        assert!(scanner.watches.is_watched(&root));
        assert_eq!(
            found_complete(&shared, &["here.txt", "meanwhile.txt"]),
            [1, 1]
        );
    }

    /// A volume removed and back on its letter before any poll missed it
    /// (issue #104): a poll after the removal was taken in that positively
    /// finds it has its roots watched again, and the unit scanned; a
    /// configured folder missing by then only says so, and holds back
    /// nothing else.
    #[test]
    fn a_volume_back_before_a_poll_missed_it_is_watched_again_whatever_folder_is_missing() {
        let temp = TempDir::new();
        let (keep, archive) = (temp.0.join("keep"), temp.0.join("archive"));
        std::fs::create_dir_all(&keep).unwrap();
        std::fs::create_dir_all(&archive).unwrap();
        std::fs::write(keep.join("kept.txt"), "x").unwrap();
        let (mut scanner, shared) = watched_scanner(
            vec![keep.clone(), archive.clone()],
            temp.0.join("data"),
            |_| false,
        );
        scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
        let key = scanner.units[0].key.clone();
        let volume = scanner.units[0].volume.clone();
        let mut journals = Vec::new();
        let mut scan = None;
        for root in [&keep, &archive] {
            scanner
                .watches
                .notify_removal(root, CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
            scanner
                .watches
                .notify_removal(root, CM_NOTIFY_ACTION_DEVICEREMOVECOMPLETE);
        }
        scanner.take_in(None, &mut journals, &mut scan);
        assert!(scanner.removed.contains(&key));
        std::fs::remove_dir_all(&archive).unwrap();

        let changes = scanner.attached.observe(as_it_is(&volume));
        assert!(changes.is_empty(), "no poll missed it");
        scanner.take_in(Some(changes), &mut journals, &mut scan);
        assert!(scanner.removed.is_empty());
        assert_eq!(scan, Some(Plan::Units(BTreeSet::from([key]))));
        scanner
            .rebuild(scan.take().unwrap(), journals, None)
            .unwrap();
        assert!(scanner.watches.is_watched(&keep));
        assert!(!scanner.watches.is_watched(&archive));
        assert!(scanner.held.is_empty());
        assert_eq!(entries_named(&shared, "kept.txt"), 1);
        let (codes, _) = outstanding(&shared);
        assert!(
            codes.contains(&code::WATCH_UNAVAILABLE.to_owned()),
            "{codes:?}"
        );
    }

    /// A removal that comes after the scan was planned, during the sync
    /// before its walk: the unit is not read when its turn comes, nothing
    /// of it is published, what the store holds of it is kept (to be parked
    /// if it leaves), and it waits for a poll.
    #[test]
    fn a_unit_whose_drive_leaves_before_its_walk_is_not_read_and_its_store_is_kept() {
        let temp = TempDir::new();
        let (mut scanner, shared, _volume) = scanned_root(&temp);
        let key = scanner.units[0].key.clone();
        let root = scanner.units[0].roots[0].clone();
        let before = stored_entries(&mut scanner);
        assert!(before > 0);
        let armed = Arc::new(Mutex::new(false));
        let arm = Arc::clone(&armed);
        let leaving = root.clone();
        scanner.watches.hook_with(move |stage, watches, _| {
            if stage == Stage::Synced && std::mem::take(&mut *arm.lock().unwrap()) {
                watches.notify_removal(&leaving, CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
            }
        });
        *armed.lock().unwrap() = true;
        let mut scan = Some(Plan::Units(BTreeSet::from([key.clone()])));
        scanner.hold_back(&mut scan);
        assert!(scan.is_some(), "planned before the removal");
        scanner.rebuild(scan.unwrap(), Vec::new(), None).unwrap();
        assert!(scanner.held.contains(&key));
        assert!(scanner.unloaded.contains(&key));
        assert!(scanner.persistence.is_kept(&key));
        assert_eq!(stored_entries(&mut scanner), before, "the store kept it");
        assert_eq!(entries_named(&shared, "here.txt"), 0, "nothing published");
        assert!(!outstanding(&shared).1);
    }

    /// Paths a watch reported, read after the drive began to be removed:
    /// nothing is read, and the unit waits for a poll.
    #[test]
    fn changes_reported_on_a_drive_being_removed_are_not_read() {
        let temp = TempDir::new();
        let (mut scanner, shared, _volume) = scanned_root(&temp);
        let key = scanner.units[0].key.clone();
        let root = scanner.units[0].roots[0].clone();
        std::fs::write(root.join("late.txt"), "x").unwrap();
        scanner
            .watches
            .notify_removal(&root, CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
        scanner.apply_watched(&[root.join("late.txt")]);
        assert_eq!(entries_named(&shared, "late.txt"), 0);
        assert!(scanner.held.contains(&key));
    }

    /// A root dropped from the targets while its watch cannot close, then
    /// scanned again (issue #104): the scan walks it unwatched, saying so;
    /// once the old watch has closed, the scanner loop alone arms it and
    /// has it walked once, at once, which settles it.
    #[test]
    fn a_root_whose_old_watch_was_closing_is_armed_and_walked_once_it_is_closed() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("here.txt"), "x").unwrap();
        let (mut scanner, shared) =
            watched_scanner(vec![root.clone()], temp.0.join("data"), |_| false);
        let gate = scanner.watches.gate();
        scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
        let key = scanner.units[0].key.clone();
        // An event its watch's thread is held in: its close waits for it.
        std::fs::write(root.join("held.txt"), "x").unwrap();
        thread::sleep(Duration::from_millis(200));
        scanner.watches.sync(&[], &shared);

        scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
        assert!(!scanner.watches.is_watched(&root));
        let (codes, complete) = outstanding(&shared);
        assert_eq!(codes, [code::WATCH_UNAVAILABLE]);
        assert!(!complete);

        gate.open();
        let mut journals = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut scan = None;
        while scan.is_none() {
            assert!(Instant::now() < deadline, "never armed again");
            thread::sleep(Duration::from_millis(10));
            scanner.take_in(None, &mut journals, &mut scan);
        }
        assert_eq!(scan, Some(Plan::Units(BTreeSet::from([key]))));
        assert!(scanner.watches.is_watched(&root));
        scanner
            .rebuild(scan.take().unwrap(), journals, None)
            .unwrap();
        assert_eq!(found_complete(&shared, &["here.txt", "held.txt"]), [1, 1]);
        let mut again = None;
        scanner.take_in(None, &mut Vec::new(), &mut again);
        assert_eq!(again, None, "walked once");
    }
}
