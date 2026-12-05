//! Live index state and the conditions that decide its completeness.

use super::delta::DeltaParts;
use super::drives::Fingerprint;
use super::scope::{identity, key_is_under, remove_key_subtree};
use super::units::Unit;
use crate::log;
use crate::Status;
use anyhow::Result;
use compass_core::condition::code;
use compass_core::{
    path_identity_key, Condition, Response, SearchIndex, SearchRequest, Severity, VolumeId,
};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{SystemTime, UNIX_EPOCH};

/// At most this many conditions go in a reply; the last one then stands
/// for the rest (`conditions.truncated`).
const MAX_REPLY_CONDITIONS: usize = 32;
/// At most this many conditions of one code and severity are listed; one
/// more stands for the rest, with their count.
const MAX_CONDITIONS_PER_CODE: usize = 8;

// Keys for conditions in `State::issues`.
pub(super) const WATCH_ISSUE: &str = "watch:";
pub(super) const JOURNAL_ISSUE: &str = "journal:";
/// A volume's journal could not be read; the scan of the volume that
/// follows clears it. Followed by the unit's key, as `JOURNAL_ISSUE` is.
pub(super) const JOURNAL_READ_ISSUE: &str = "journal-read:";
pub(super) const PERSIST_ISSUE: &str = "persist";
/// An unusable database was set aside; cleared once its replacement holds
/// the whole index.
pub(super) const CORRUPT_ISSUE: &str = "store-corrupt";
/// The saved index was resumed and the changes made since are still being
/// replayed from the journal.
pub(super) const REPLAY_ISSUE: &str = "replay";
/// The cached index is still being read; nothing is searchable yet.
pub(super) const LOADING_ISSUE: &str = "cache";
/// A full scan has published names whose metadata it is still reading.
const PENDING_ISSUE: &str = "metadata-pending";
pub(super) const NON_UNICODE_NOTICE: &str = "non-unicode:";
/// A configured root whose drive is not connected (`scan.drive_missing`),
/// followed by the root's identity. Not a reason to scan: nothing could be
/// read there until the drive is back (issue #94).
const MISSING_ISSUE: &str = "missing:";

pub(super) type SharedState = Arc<RwLock<State>>;

/// The search index, shared between the state that serves searches from it
/// and the journals that follow each volume's files in it by ID (see
/// `VolumeTree`). It has its own lock, taken after the state's and never
/// the other way round, so that replaying a journal record, which changes
/// what is known of the volume, does not wait for the state.
pub(super) type IndexCell = Arc<RwLock<SearchIndex>>;

pub(super) fn new_index_cell(index: SearchIndex) -> IndexCell {
    Arc::new(RwLock::new(index))
}

/// The index for reading. A panic elsewhere while it was locked does not
/// make it unusable: every change to it is complete when its call returns.
pub(super) fn read_index(cell: &IndexCell) -> RwLockReadGuard<'_, SearchIndex> {
    cell.read().unwrap_or_else(PoisonError::into_inner)
}

pub(super) fn write_index(cell: &IndexCell) -> RwLockWriteGuard<'_, SearchIndex> {
    cell.write().unwrap_or_else(PoisonError::into_inner)
}

/// What a finished scan publishes; see `State::finish_full_scan`.
pub(super) struct FullScan {
    /// The index the scan built, which its journals already refer to. It
    /// holds the units that were not scanned as they were.
    pub(super) index: IndexCell,
    /// What the scan found on each unit it scanned, by the unit's key; the
    /// empty key for what belongs to no unit (no roots at all).
    pub(super) scanned: Vec<(String, UnitScan)>,
    /// Whether every unit was scanned: a full scan, as `last_full_scan_unix`
    /// records, rather than a rebuild of some units.
    pub(super) whole: bool,
    /// The paths the scan could not read because access was denied, each
    /// a warning with its path; they become path conditions.
    pub(super) unreadable: Vec<Condition>,
    /// Recorded as the last rescan reason when present.
    pub(super) rescan_reason: Option<String>,
    /// The scanned units whose drive did not hold their volume when the
    /// scan ended: what was read of them is not published, and they wait
    /// for a drive probe (`State::await_probe`).
    pub(super) awaiting: Vec<String>,
}

/// What the last scan of one unit found.
#[derive(Clone, Debug, Default)]
pub(super) struct UnitScan {
    /// Whether it covered everything but the paths it was denied.
    pub(super) complete: bool,
    /// What it found wrong (warnings) or skipped by policy (info).
    pub(super) conditions: Vec<Condition>,
}

/// The units a scan can settle something on (`State::due`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Due {
    /// Something belongs to no unit, or to all of them: scan everything.
    pub(super) all: bool,
    /// The keys of the units with something to settle.
    pub(super) units: BTreeSet<String>,
}

impl Due {
    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        !self.all && self.units.is_empty()
    }

    /// Whether the unit `key` is due.
    pub(super) fn covers(&self, key: &str) -> bool {
        self.all || self.units.contains(key)
    }
}

/// A path that could not be read because access was denied: saved as
/// recovery state and retried on its own (issue #49).
fn is_unreadable(condition: &Condition) -> bool {
    condition.code == code::SCAN_ACCESS_DENIED && condition.path.is_some()
}

/// Whether a condition is a gap in what the index covers. Info is not, and
/// neither is the store: a store that cannot be written leaves the index
/// right, only unsaved (user decision, issue #20).
fn is_gap(condition: &Condition) -> bool {
    condition.severity >= Severity::Warning && !condition.code.starts_with("store.")
}

/// The key of the unit holding the path whose identity key is `key`.
fn unit_of_key<'a>(units: &'a [Unit], key: &str) -> Option<&'a str> {
    units
        .iter()
        .find(|unit| {
            unit.roots
                .iter()
                .any(|root| key_is_under(key, &identity(root)))
        })
        .map(|unit| unit.key.as_str())
}

/// The key of the unit a condition in `State::issues` belongs to, by the
/// key it is filed under: a journal's (`JOURNAL_ISSUE`, `JOURNAL_READ_ISSUE`,
/// `NON_UNICODE_NOTICE`, followed by the unit's key) or a watched root's.
/// `None` for one that belongs to no unit (the store's, the cache's) or to
/// a unit that is not indexed any more.
fn issue_owner<'a>(units: &'a [Unit], key: &str) -> Option<&'a str> {
    if let Some(root) = key.strip_prefix(WATCH_ISSUE) {
        return unit_of_key(units, root);
    }
    [JOURNAL_ISSUE, JOURNAL_READ_ISSUE, NON_UNICODE_NOTICE]
        .iter()
        .find_map(|prefix| key.strip_prefix(prefix))
        .and_then(|unit| units.iter().find(|known| known.key == unit))
        .map(|unit| unit.key.as_str())
}

/// Live index plus the conditions that decide whether it is complete.
///
/// Completeness combines the last scan of each unit (each volume, see
/// `units.rs`) with unresolved conditions found since. Per-path conditions
/// clear when that path is later indexed or removed; other conditions clear
/// when their cause succeeds, and every condition but the watch and store
/// ones is reconciled by the next scan of the unit it belongs to. Info
/// conditions (such as skipped non-Unicode names) are reported but never
/// make the index incomplete: they describe policy or progress, not a
/// coverage gap.
pub(super) struct State {
    search: IndexCell,
    last_full_scan_unix: Option<i64>,
    last_update_unix: Option<i64>,
    last_rescan_reason: Option<String>,
    scan_in_progress: bool,
    /// What is indexed, unit by unit (`set_units`): which unit a condition
    /// belongs to is told by its path, or by the key it is filed under.
    units: Vec<Unit>,
    /// The last scan of each unit, by key, as `FullScan::scanned` gives
    /// them. A unit without one has not been scanned (or resumed) yet.
    scans: BTreeMap<String, UnitScan>,
    /// Keyed by path identity; warnings.
    path_issues: BTreeMap<String, Condition>,
    /// Keyed by path identity; info. Kept apart from `path_issues` because
    /// one rescan can report both for the same path.
    path_notices: BTreeMap<String, Condition>,
    /// Keyed by category (see the `*_ISSUE` and `*_NOTICE` keys), of any
    /// severity.
    issues: BTreeMap<String, Condition>,
    /// The units whose drive changed while they were read, waiting for a
    /// drive probe to say whether they left or are to be scanned again
    /// (`await_probe`): the index is still indexing them (issue #94).
    awaiting: BTreeSet<String>,
    /// Who the volume of each unit was when what the index holds of it was
    /// verified to be its (issue #39): by a resume that found the saved
    /// identity on its letter, or a scan its drive positively held. Saved
    /// with the unit's note, never taken from whatever is on the letter now.
    fingerprints: BTreeMap<String, Fingerprint>,
}

impl State {
    #[cfg(test)]
    pub(super) fn new(entries: Vec<compass_core::Entry>) -> Self {
        Self::with_index(SearchIndex::new(entries))
    }

    /// The state a host starts in: no results yet, because the cached
    /// index is still being loaded. Requests are answered meanwhile, as
    /// incomplete, indexing, and with a condition that says why.
    pub(super) fn loading() -> Self {
        let mut state = Self::with_index(SearchIndex::default());
        state.issues.insert(
            LOADING_ISSUE.into(),
            Condition::info(
                code::INDEX_LOADING,
                "loading the cached index; results are not available yet",
            ),
        );
        state
    }

    /// Serve the cached index until the first scan replaces it.
    pub(super) fn publish_cached(&mut self, index: SearchIndex) {
        self.search = new_index_cell(index);
        self.issues.remove(LOADING_ISSUE);
    }

    /// What is indexed, unit by unit, for telling which unit a condition
    /// belongs to.
    pub(super) fn set_units(&mut self, units: Vec<Unit>) {
        self.units = units;
    }

    /// `unit` is no longer indexed: its volume went away (issue #94).
    /// Everything about it goes at once, so no search sees a part of it:
    /// its records, what the index knows by ID of its volume's files
    /// (`volume`, when a journal followed it), its last scan and its
    /// conditions. It leaves silently unless its roots were listed in
    /// `config.json`: `missing` then says so, one condition per root, which
    /// keeps the index incomplete but asks for no scan. Returns how many
    /// records left.
    pub(super) fn depart(
        &mut self,
        unit: &Unit,
        volume: Option<VolumeId>,
        missing: Vec<Condition>,
    ) -> usize {
        self.units.retain(|known| known.key != unit.key);
        self.scans.remove(&unit.key);
        self.fingerprints.remove(&unit.key);
        let alone = std::slice::from_ref(unit);
        let on_it = |key: &String| unit_of_key(alone, key).is_some();
        self.path_issues.retain(|key, _| !on_it(key));
        self.path_notices.retain(|key, _| !on_it(key));
        self.issues
            .retain(|key, _| issue_owner(alone, key).is_none());
        self.awaiting.remove(&unit.key);
        let removed = {
            let mut index = write_index(&self.search);
            let before = index.len();
            // Known by its root when no journal followed it any more (one
            // dropped before it left), so that a volume parked in its place
            // does not get its names (issue #94).
            let volume = volume.or_else(|| index.volume_at(&unit.volume.to_string_lossy()));
            if let Some(volume) = volume {
                index.forget_volume(volume);
            }
            for root in &unit.roots {
                index.delete_subtree(&root.to_string_lossy());
                // Nothing of it is left to stage (issue #39).
                index.reveal(&root.to_string_lossy());
            }
            before - index.len()
        };
        self.last_update_unix = now_unix();
        for condition in missing {
            let Some(path) = condition.path.clone() else {
                continue;
            };
            self.set_issue(
                format!("{MISSING_ISSUE}{}", path_identity_key(&path)),
                Some(condition),
            );
        }
        removed
    }

    /// `unit` is indexed from now on (a drive arrived), and is to be scanned
    /// or resumed: its roots are not missing any more.
    pub(super) fn arrive(&mut self, unit: Unit) {
        for root in &unit.roots {
            self.set_issue(format!("{MISSING_ISSUE}{}", identity(root)), None);
        }
        self.units.retain(|known| known.key != unit.key);
        self.units.push(unit);
    }

    /// `unit` came back and is resumed from where it was parked (issue
    /// #94), not scanned: it counts as scanned, gets back the paths it
    /// could not read (`recovery`, its saved recovery state), and the index
    /// is replaying until its journal has caught up.
    pub(super) fn resume_unit(&mut self, unit: Unit, recovery: Vec<Condition>) {
        let key = unit.key.clone();
        self.arrive(unit);
        // Waited for a probe to find its volume, which it did.
        self.awaiting.remove(&key);
        self.scans.insert(
            key,
            UnitScan {
                complete: true,
                conditions: Vec::new(),
            },
        );
        self.issues.insert(
            REPLAY_ISSUE.into(),
            Condition::info(
                code::INDEX_REPLAYING,
                "replaying the changes made since Compass last ran",
            ),
        );
        let restored = self.add_path_issues(recovery);
        if !restored.is_empty() {
            log::info(&format!(
                "restored {} unreadable paths of the volume",
                restored.len()
            ));
        }
        self.last_update_unix = now_unix();
    }

    /// Who the volume of the unit `key` was when what the index holds of it
    /// was last verified (see `State::fingerprints`).
    pub(super) fn fingerprint(&self, key: &str) -> Option<&Fingerprint> {
        self.fingerprints.get(key)
    }

    /// Record who the volume of the unit `key` is, now that what the index
    /// holds of it was verified to be its; `None` forgets it.
    pub(super) fn set_fingerprint(&mut self, key: &str, fingerprint: Option<Fingerprint>) {
        match fingerprint {
            Some(fingerprint) => self.fingerprints.insert(key.to_owned(), fingerprint),
            None => self.fingerprints.remove(key),
        };
    }

    /// The drive of the unit `key` changed while it was read (issue #94):
    /// until a drive probe says whether it left (`depart`) or a scan of it
    /// is published (`finish_full_scan`), it is being indexed, so the index
    /// is not complete.
    pub(super) fn await_probe(&mut self, key: &str) {
        self.awaiting.insert(key.to_owned());
    }

    /// Whether a resumed index is still said to be replaying its journals.
    pub(super) fn is_replaying(&self) -> bool {
        self.issues.contains_key(REPLAY_ISSUE)
    }

    /// Roots listed in `config.json` whose drives are not connected at
    /// start: each condition says so (see `depart`).
    pub(super) fn set_missing(&mut self, missing: Vec<Condition>) {
        for condition in missing {
            if let Some(path) = condition.path.clone() {
                self.set_issue(
                    format!("{MISSING_ISSUE}{}", path_identity_key(&path)),
                    Some(condition),
                );
            }
        }
    }

    /// Carry on from an index a previous run left resumable (already
    /// published by `publish_cached`) on the units `resumed`: they count as
    /// scanned, as of that run's last full scan, but stay incomplete until
    /// their journals have been replayed up to now. `recovery` is the saved
    /// recovery state of those units (`Store::recovery`): the paths they
    /// could not cover, restored as the path conditions they were, so they
    /// are exactly as incomplete as they were and the paths are retried
    /// (issue #49).
    pub(super) fn resume(
        &mut self,
        last_full_scan_unix: Option<i64>,
        recovery: Vec<Condition>,
        resumed: &[String],
    ) {
        for unit in resumed {
            self.scans.insert(
                unit.clone(),
                UnitScan {
                    complete: true,
                    conditions: Vec::new(),
                },
            );
        }
        self.last_full_scan_unix = last_full_scan_unix;
        self.issues.insert(
            REPLAY_ISSUE.into(),
            Condition::info(
                code::INDEX_REPLAYING,
                "replaying the changes made since Compass last ran",
            ),
        );
        let restored = self.add_path_issues(recovery);
        if !restored.is_empty() {
            log::info(&format!(
                "restored {} unreadable paths from the saved index",
                restored.len()
            ));
            for condition in aggregated(restored.iter().collect()) {
                log::condition(&condition);
            }
        }
    }

    /// The units the scanner should reconcile with a scan: the last scan
    /// of the unit did not finish its coverage (or there was none), a path
    /// on it could not be read for a reason other than denied access, its
    /// journal records could not be placed or its journal read, or one of
    /// its roots cannot be watched. Neither the store (retried on its own)
    /// nor anything of severity info counts. What belongs to no known unit
    /// makes every unit due.
    ///
    /// Paths that could not be read because access was denied do not count
    /// either: a scan cannot read them until someone changes the
    /// permissions, they are saved as recovery state (`recovery`), and the
    /// scanner retries just them (`Scanner::retry_unreadable`). So this is
    /// also what keeps a saved unit from being resumed from, which is
    /// apart from whether its results are complete (`complete`): an index
    /// whose only gaps are denied paths is incomplete, and resumable
    /// (issue #49).
    pub(super) fn due(&self) -> Due {
        // Without units to name, nothing scanned yet means everything,
        // unless the roots are all on drives that are not connected: then
        // there is nothing to scan.
        let missing = self.issues.keys().any(|key| key.starts_with(MISSING_ISSUE));
        let mut due = Due {
            all: self.scans.is_empty() && self.units.is_empty() && !missing,
            ..Due::default()
        };
        let settled = |scan: &UnitScan| scan.complete && !scan.conditions.iter().any(is_gap);
        for unit in &self.units {
            if !self.scans.get(&unit.key).is_some_and(settled) {
                due.units.insert(unit.key.clone());
            }
        }
        for (key, scan) in &self.scans {
            let known = self.units.iter().any(|unit| unit.key == *key);
            if !known && !settled(scan) {
                due.all = true;
            }
        }
        let mut owner = |unit: Option<&str>| match unit {
            Some(unit) => {
                due.units.insert(unit.to_owned());
            }
            None => due.all = true,
        };
        for (key, condition) in &self.path_issues {
            if !is_unreadable(condition) {
                owner(unit_of_key(&self.units, key));
            }
        }
        for (key, condition) in &self.issues {
            // A missing drive is a gap no scan closes.
            if is_gap(condition) && !key.starts_with(MISSING_ISSUE) {
                owner(issue_owner(&self.units, key));
            }
        }
        due
    }

    /// Whether anything at all is due (`due`).
    #[cfg(test)]
    pub(super) fn needs_full_scan(&self) -> bool {
        !self.due().is_empty()
    }

    /// The recovery state: the path conditions of paths that could not be
    /// read because access was denied, saved with the index.
    pub(super) fn recovery(&self) -> Vec<Condition> {
        self.path_issues
            .values()
            .filter(|condition| is_unreadable(condition))
            .cloned()
            .collect()
    }

    /// The paths of `recovery`, by identity key, to retry.
    pub(super) fn unreadable_paths(&self) -> Vec<(String, String)> {
        self.path_issues
            .iter()
            .filter(|(_, condition)| is_unreadable(condition))
            .filter_map(|(key, condition)| Some((key.clone(), condition.path.clone()?)))
            .collect()
    }

    /// Add path conditions, keyed by their paths' identity; returns those
    /// added (those without a path are not path conditions).
    fn add_path_issues(&mut self, conditions: Vec<Condition>) -> Vec<Condition> {
        let mut added = Vec::new();
        for condition in conditions {
            let Some(path) = &condition.path else {
                continue;
            };
            self.path_issues
                .insert(path_identity_key(path), condition.clone());
            added.push(condition);
        }
        added
    }

    /// State serving `search` until the first scan.
    pub(super) fn with_index(search: SearchIndex) -> Self {
        Self {
            search: new_index_cell(search),
            last_full_scan_unix: None,
            last_update_unix: None,
            last_rescan_reason: None,
            scan_in_progress: false,
            units: Vec::new(),
            scans: BTreeMap::new(),
            path_issues: BTreeMap::new(),
            path_notices: BTreeMap::new(),
            issues: BTreeMap::new(),
            awaiting: BTreeSet::new(),
            fingerprints: BTreeMap::new(),
        }
    }

    /// The live index, for reading.
    pub(super) fn index(&self) -> RwLockReadGuard<'_, SearchIndex> {
        read_index(&self.search)
    }

    /// The live index itself, for whoever follows a volume's files in it.
    pub(super) fn index_cell(&self) -> IndexCell {
        Arc::clone(&self.search)
    }

    /// Run a search, reporting the index's current completeness with it.
    pub(super) fn query(&self, request: &SearchRequest) -> Result<Response> {
        let conditions = self.conditions();
        Ok(Response {
            entries: self.index().search(request)?,
            complete: self.complete(),
            warnings: messages(&conditions),
            indexing: self.indexing(),
            conditions,
        })
    }

    /// Whether the index is still changing on its own: a full scan, the
    /// cached index loading, or the replay after a restart. What is left
    /// incomplete once none of these runs is a lasting gap, which clients
    /// need not keep asking about (issue #5).
    fn indexing(&self) -> bool {
        self.scan_in_progress
            || !self.awaiting.is_empty()
            || self.issues.contains_key(LOADING_ISSUE)
            || self.issues.contains_key(REPLAY_ISSUE)
    }

    /// Not indexing, the last scan of every unit complete, and no gap
    /// (`is_gap`) left.
    fn complete(&self) -> bool {
        !self.indexing()
            && !self.scans.is_empty()
            && self.scans.values().all(|scan| scan.complete)
            && self
                .units
                .iter()
                .all(|unit| self.scans.contains_key(&unit.key))
            && !self
                .scan_conditions()
                .chain(self.issues.values())
                .chain(self.path_issues.values())
                .any(is_gap)
    }

    /// What the last scans found, unit by unit.
    fn scan_conditions(&self) -> impl Iterator<Item = &Condition> {
        self.scans.values().flat_map(|scan| &scan.conditions)
    }

    /// Every condition, most severe first, bounded for a reply.
    fn conditions(&self) -> Vec<Condition> {
        let mut all: Vec<&Condition> = self
            .scan_conditions()
            .chain(self.issues.values())
            .chain(self.path_issues.values())
            .chain(self.path_notices.values())
            .collect();
        // Stable: within a severity, the order of the sources is kept.
        all.sort_by_key(|condition| Reverse(condition.severity));
        bounded(aggregated(all))
    }

    pub(super) fn status(&self) -> Status {
        let conditions = self.conditions();
        Status {
            indexed_entries: self.index().len(),
            complete: self.complete(),
            last_full_scan_unix: self.last_full_scan_unix,
            last_update_unix: self.last_update_unix,
            scan_in_progress: self.scan_in_progress,
            warnings: messages(&conditions),
            last_rescan_reason: self.last_rescan_reason.clone(),
            indexing: self.indexing(),
            conditions,
        }
    }

    /// Set (`Some`) or clear (`None`) the condition under `key`, logging
    /// only actual changes.
    pub(super) fn set_issue(&mut self, key: impl Into<String>, condition: Option<Condition>) {
        let key = key.into();
        match condition {
            Some(condition) => {
                if self.issues.get(&key) != Some(&condition) {
                    log::condition(&condition);
                    self.issues.insert(key, condition);
                }
            }
            None => {
                if self.issues.remove(&key).is_some() {
                    log::info(&format!("resolved: {key}"));
                }
            }
        }
    }

    /// Replace the watch conditions with `updates`, one per watched root,
    /// except those filed under `kept`, which stay as they are. Conditions
    /// of roots that are no longer watched are dropped.
    pub(super) fn replace_watch_issues(
        &mut self,
        updates: Vec<(String, Option<Condition>)>,
        kept: &[String],
    ) {
        self.issues.retain(|key, _| {
            !key.starts_with(WATCH_ISSUE)
                || kept.contains(key)
                || updates.iter().any(|(watched, _)| watched == key)
        });
        for (key, condition) in updates {
            self.set_issue(key, condition);
        }
    }

    pub(super) fn begin_full_scan(&mut self) {
        self.scan_in_progress = true;
    }

    /// Make one volume's names searchable before its metadata is known,
    /// during a full scan.
    pub(super) fn publish_partial(&mut self, index: SearchIndex) {
        self.search = new_index_cell(index);
        self.last_update_unix = now_unix();
        self.scan_in_progress = true;
        self.issues.insert(
            PENDING_ISSUE.into(),
            Condition::info(
                code::INDEX_METADATA_PENDING,
                "NTFS names loaded; metadata scan is in progress",
            ),
        );
    }

    /// Publish a finished scan of the units in `scan.scanned` (of every
    /// unit when `scan.whole`).
    pub(super) fn finish_full_scan(&mut self, scan: FullScan) {
        self.search = scan.index;
        let now = now_unix();
        if scan.whole {
            self.last_full_scan_unix = now;
        }
        self.last_update_unix = now;
        if scan.rescan_reason.is_some() {
            self.last_rescan_reason = scan.rescan_reason;
        }
        // What the scan found, as clients will be told it: aggregated, so a
        // volume of unreadable folders is a few lines and a count.
        // (A created journal was logged when it was created: issue #95.)
        let found: Vec<&Condition> = scan
            .scanned
            .iter()
            .flat_map(|(_, scanned)| &scanned.conditions)
            .filter(|condition| condition.code != code::SCAN_JOURNAL_CREATED)
            .collect();
        for condition in aggregated(found)
            .iter()
            .chain(&aggregated(scan.unreadable.iter().collect()))
        {
            log::condition(condition);
        }
        self.scan_in_progress = false;
        // A scan reconciles every per-path and journal condition of the
        // units it scanned; what it could not read is what is left. Watch
        // conditions are re-evaluated by the caller's watch sync, and the
        // store's by `Persistence::report`.
        if scan.whole {
            self.scans.clear();
            self.path_issues.clear();
            self.path_notices.clear();
            // A missing drive is not something a scan can settle.
            self.issues.retain(|key, _| {
                key.starts_with(WATCH_ISSUE)
                    || key.starts_with(MISSING_ISSUE)
                    || key == PERSIST_ISSUE
                    || key == CORRUPT_ISSUE
            });
        } else {
            let scanned: BTreeSet<&str> =
                scan.scanned.iter().map(|(key, _)| key.as_str()).collect();
            let units = &self.units;
            let settled =
                |key: &String| unit_of_key(units, key).is_some_and(|unit| scanned.contains(unit));
            self.path_issues.retain(|key, _| !settled(key));
            self.path_notices.retain(|key, _| !settled(key));
            self.issues.retain(|key, _| {
                key != PENDING_ISSUE
                    && (key.starts_with(WATCH_ISSUE)
                        || !issue_owner(units, key).is_some_and(|unit| scanned.contains(unit)))
            });
        }
        for (key, scanned) in scan.scanned {
            self.awaiting.remove(&key);
            self.scans.insert(key, scanned);
        }
        // A unit whose scan ended unconfirmed waits for a probe again.
        for key in scan.awaiting {
            self.awaiting.insert(key);
        }
        self.add_path_issues(scan.unreadable);
    }

    /// Apply an incremental update and record it as the latest one.
    /// Path conditions are settled as `Delta` describes: by a removal or a
    /// rescan at or above their path, or a file's upsert.
    pub(super) fn apply_delta(&mut self, delta: DeltaParts) {
        let unreadable_before = self.unreadable_paths();
        let removed: Vec<String> = delta
            .removals
            .iter()
            .map(|path| path_identity_key(path))
            .collect();
        let rescanned: Vec<String> = delta
            .rescanned
            .iter()
            .map(|path| path_identity_key(path))
            .collect();
        for key in removed.iter().chain(&rescanned) {
            remove_key_subtree(&mut self.path_issues, key);
            remove_key_subtree(&mut self.path_notices, key);
        }
        for entry in delta.upserts.iter().filter(|entry| !entry.is_dir) {
            let key = path_identity_key(&entry.path);
            self.path_issues.remove(&key);
            self.path_notices.remove(&key);
        }
        {
            let mut index = write_index(&self.search);
            // Records travel with a directory that moves; those are
            // dropped here and indexed again from the disk by the upserts.
            if !delta.moved.is_empty() {
                index.clear_records_under(&delta.moved);
            }
            index.apply_changes(delta.upserts, &delta.removals);
        }
        for (key, condition) in delta.path_issues {
            if self.path_issues.get(&key) != Some(&condition) {
                log::condition(&condition);
            }
            self.path_issues.insert(key, condition);
        }
        self.path_notices.extend(delta.path_notices);
        self.last_update_unix = now_unix();
        // A denied path that is settled says so: nothing else would, since
        // only what is still wrong is reported.
        for (key, path) in unreadable_before {
            if self.path_issues.contains_key(&key) {
                continue;
            }
            let under = |roots: &[String]| roots.iter().any(|root| key_is_under(&key, root));
            if under(&removed) && !under(&rescanned) {
                log::info(&format!("{path} no longer exists"));
            } else {
                log::info(&format!("{path} can be read again"));
            }
        }
    }
}

fn now_unix() -> Option<i64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
}

/// The messages of `conditions`, for clients that predate them.
fn messages(conditions: &[Condition]) -> Vec<String> {
    conditions
        .iter()
        .map(|condition| condition.message.clone())
        .collect()
}

/// `conditions`, with each code and severity listed at most
/// `MAX_CONDITIONS_PER_CODE` times: one more condition of that code and
/// severity stands for the rest, with their count, where the first of them
/// was. Thousands of unreadable folders become a few paths and a count, and
/// what each code says about completeness is kept.
fn aggregated(conditions: Vec<&Condition>) -> Vec<Condition> {
    // (code, severity) -> (listed, index of the stand-in in `kept`).
    let mut groups: Vec<(&str, Severity, usize, Option<usize>)> = Vec::new();
    let mut kept: Vec<Condition> = Vec::new();
    for condition in conditions {
        let group = match groups.iter().position(|(code, severity, ..)| {
            *code == condition.code && *severity == condition.severity
        }) {
            Some(group) => group,
            None => {
                groups.push((&condition.code, condition.severity, 0, None));
                groups.len() - 1
            }
        };
        let (_, _, listed, rest) = &mut groups[group];
        if *listed < MAX_CONDITIONS_PER_CODE {
            *listed += 1;
            kept.push(condition.clone());
            continue;
        }
        match rest {
            Some(index) => {
                let stand_in = &mut kept[*index];
                stand_in.count = stand_in.count.saturating_add(condition.count);
                stand_in.message = format!("{} more of this kind omitted", stand_in.count);
            }
            None => {
                *rest = Some(kept.len());
                kept.push(Condition {
                    severity: condition.severity,
                    code: condition.code.clone(),
                    message: format!("{} more of this kind omitted", condition.count),
                    path: None,
                    count: condition.count,
                });
            }
        }
    }
    kept
}

/// At most `MAX_REPLY_CONDITIONS` conditions: past it, the last one is a
/// `conditions.truncated` that counts the rest, as severe as the worst of
/// them.
fn bounded(mut conditions: Vec<Condition>) -> Vec<Condition> {
    if conditions.len() <= MAX_REPLY_CONDITIONS {
        return conditions;
    }
    let rest = conditions.split_off(MAX_REPLY_CONDITIONS - 1);
    let severity = rest
        .iter()
        .map(|condition| condition.severity)
        .max()
        .unwrap_or(Severity::Info);
    let count = rest
        .iter()
        .fold(0u32, |sum, condition| sum.saturating_add(condition.count));
    conditions.push(
        Condition::new(
            severity,
            code::CONDITIONS_TRUNCATED,
            format!("{} additional warnings omitted", rest.len()),
        )
        .with_count(count),
    );
    conditions
}

#[cfg(test)]
mod tests;
