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
mod tests;
