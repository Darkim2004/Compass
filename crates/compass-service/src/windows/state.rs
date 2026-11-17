//! Live index state and the conditions that decide its completeness.

use super::delta::DeltaParts;
use super::scope::{key_is_under, remove_key_subtree};
use crate::log;
use crate::Status;
use anyhow::Result;
use compass_core::condition::code;
use compass_core::{path_identity_key, Condition, Response, SearchIndex, SearchRequest, Severity};
use std::cmp::Reverse;
use std::collections::BTreeMap;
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
/// A journal could not be read; the full scan that follows clears it.
pub(super) const JOURNAL_READ_ISSUE: &str = "journal-read";
pub(super) const PERSIST_ISSUE: &str = "persist";
/// An unusable database was set aside; cleared once its replacement holds
/// the whole index.
pub(super) const CORRUPT_ISSUE: &str = "store-corrupt";
/// The saved index was resumed and the changes made since are still being
/// replayed from the journal.
pub(super) const REPLAY_ISSUE: &str = "replay";
/// The cached index is still being read; nothing is searchable yet.
pub(super) const LOADING_ISSUE: &str = "cache";
pub(super) const NON_UNICODE_NOTICE: &str = "non-unicode:";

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

/// What a finished full scan publishes; see `State::finish_full_scan`.
pub(super) struct FullScan {
    /// The index the scan built, which its journals already refer to.
    pub(super) index: IndexCell,
    /// What the scan found wrong (warnings) or skipped by policy (info).
    pub(super) conditions: Vec<Condition>,
    /// Whether the scan covered everything but `unreadable`.
    pub(super) complete: bool,
    /// The paths the scan could not read because access was denied, each
    /// a warning with its path; they become path conditions.
    pub(super) unreadable: Vec<Condition>,
    /// Recorded as the last rescan reason when present.
    pub(super) rescan_reason: Option<String>,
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

/// Live index plus the conditions that decide whether it is complete.
///
/// Completeness combines the last full scan with unresolved conditions
/// found since. Per-path conditions clear when that path is later indexed
/// or removed; other conditions clear when their cause succeeds, and every
/// condition but the watch and store ones is reconciled by the next full
/// scan. Info conditions (such as skipped non-Unicode names) are reported
/// but never make the index incomplete: they describe policy or progress,
/// not a coverage gap.
pub(super) struct State {
    search: IndexCell,
    last_full_scan_unix: Option<i64>,
    last_update_unix: Option<i64>,
    last_rescan_reason: Option<String>,
    scan_in_progress: bool,
    scan_complete: bool,
    /// From the last full scan (or the one under way), aggregated.
    scan_conditions: Vec<Condition>,
    /// Keyed by path identity; warnings.
    path_issues: BTreeMap<String, Condition>,
    /// Keyed by path identity; info. Kept apart from `path_issues` because
    /// one rescan can report both for the same path.
    path_notices: BTreeMap<String, Condition>,
    /// Keyed by category (see the `*_ISSUE` and `*_NOTICE` keys), of any
    /// severity.
    issues: BTreeMap<String, Condition>,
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

    /// Carry on from an index a previous run left resumable (already
    /// published by `publish_cached`): it counts as fully scanned, as of
    /// that run's last full scan, but stays incomplete until the journal
    /// has been replayed up to now. `recovery` is the saved recovery state
    /// (`Store::recovery`): the paths that index could not cover, restored
    /// as the path conditions they were, so it is exactly as incomplete as
    /// it was and they are retried (issue #49).
    pub(super) fn resume(&mut self, last_full_scan_unix: Option<i64>, recovery: Vec<Condition>) {
        self.scan_complete = true;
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

    /// Whether the scanner should reconcile with a full scan: the last scan
    /// did not finish its coverage, a path could not be read for a reason
    /// other than denied access, journal records could not be placed, or a
    /// root cannot be watched. Neither the store (retried on its own) nor
    /// anything of severity info counts.
    ///
    /// Paths that could not be read because access was denied do not count
    /// either: a scan cannot read them until someone changes the
    /// permissions, they are saved as recovery state (`recovery`), and the
    /// scanner retries just them (`Scanner::retry_unreadable`). So this is
    /// also what keeps a saved index from being resumed from, which is
    /// apart from whether its results are complete (`complete`): an index
    /// whose only gaps are denied paths is incomplete, and resumable
    /// (issue #49).
    pub(super) fn needs_full_scan(&self) -> bool {
        !self.scan_complete
            || self
                .path_issues
                .values()
                .any(|condition| !is_unreadable(condition))
            || self.issues.values().any(is_gap)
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
            scan_complete: false,
            scan_conditions: Vec::new(),
            path_issues: BTreeMap::new(),
            path_notices: BTreeMap::new(),
            issues: BTreeMap::new(),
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
            || self.issues.contains_key(LOADING_ISSUE)
            || self.issues.contains_key(REPLAY_ISSUE)
    }

    /// Not indexing, the last scan complete, and no gap (`is_gap`) left.
    fn complete(&self) -> bool {
        !self.indexing()
            && self.scan_complete
            && !self
                .scan_conditions
                .iter()
                .chain(self.issues.values())
                .chain(self.path_issues.values())
                .any(is_gap)
    }

    /// Every condition, most severe first, bounded for a reply.
    fn conditions(&self) -> Vec<Condition> {
        let mut all: Vec<&Condition> = self
            .scan_conditions
            .iter()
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

    /// Replace the watch conditions with `updates`, one per watched root.
    /// Conditions of roots that are no longer watched are dropped.
    pub(super) fn replace_watch_issues(&mut self, updates: Vec<(String, Option<Condition>)>) {
        self.issues.retain(|key, _| {
            !key.starts_with(WATCH_ISSUE) || updates.iter().any(|(watched, _)| watched == key)
        });
        for (key, condition) in updates {
            self.set_issue(key, condition);
        }
    }

    pub(super) fn begin_full_scan(&mut self) {
        self.scan_in_progress = true;
    }

    /// Make one volume's names searchable before its metadata is known.
    pub(super) fn publish_partial(&mut self, index: SearchIndex) {
        self.search = new_index_cell(index);
        self.last_update_unix = now_unix();
        self.scan_in_progress = true;
        self.scan_conditions = vec![Condition::info(
            code::INDEX_METADATA_PENDING,
            "NTFS names loaded; metadata scan is in progress",
        )];
    }

    pub(super) fn finish_full_scan(&mut self, scan: FullScan) {
        self.search = scan.index;
        self.last_full_scan_unix = now_unix();
        self.last_update_unix = self.last_full_scan_unix;
        if scan.rescan_reason.is_some() {
            self.last_rescan_reason = scan.rescan_reason;
        }
        self.scan_conditions = aggregated(scan.conditions.iter().collect());
        // What the scan found, as clients will be told it: aggregated, so a
        // volume of unreadable folders is a few lines and a count.
        for condition in self
            .scan_conditions
            .iter()
            .chain(&aggregated(scan.unreadable.iter().collect()))
        {
            log::condition(condition);
        }
        self.scan_in_progress = false;
        self.scan_complete = scan.complete;
        // A full scan reconciles every per-path and journal condition; what
        // it could not read is what is left. Watch conditions are
        // re-evaluated by the caller's watch sync, and the store's by
        // `Persistence::report`.
        self.path_issues.clear();
        self.path_notices.clear();
        self.add_path_issues(scan.unreadable);
        self.issues.retain(|key, _| {
            key.starts_with(WATCH_ISSUE) || key == PERSIST_ISSUE || key == CORRUPT_ISSUE
        });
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
mod tests {
    use super::*;
    use crate::test_support::entry;
    use crate::windows::delta::Delta;
    use compass_core::Entry;
    use std::path::Path;

    fn denied(path: &str) -> Condition {
        Condition::warning(
            code::SCAN_ACCESS_DENIED,
            format!("cannot scan {path}: Access is denied"),
        )
        .with_path(path)
    }

    fn finished(complete: bool, conditions: Vec<Condition>) -> FullScan {
        FullScan {
            index: new_index_cell(SearchIndex::new(vec![entry("C:\\w\\a.txt")])),
            conditions,
            complete,
            unreadable: Vec::new(),
            rescan_reason: None,
        }
    }

    /// A scan that covered everything but `unreadable`.
    fn denied_to(unreadable: Vec<Condition>) -> FullScan {
        FullScan {
            unreadable,
            ..finished(true, Vec::new())
        }
    }

    fn codes(conditions: &[Condition]) -> Vec<&str> {
        conditions
            .iter()
            .map(|condition| condition.code.as_str())
            .collect()
    }

    #[test]
    fn path_issues_clear_when_the_path_is_indexed_or_removed() {
        let mut state = State::new(vec![entry("C:\\w\\a.txt"), entry("C:\\w\\b.txt")]);
        state.scan_complete = true;
        assert!(state.complete());

        let mut delta = Delta::default();
        delta.issue(Path::new("C:\\w\\a.txt"), denied("C:\\w\\a.txt"));
        delta.issue(Path::new("C:\\w\\b.txt"), denied("C:\\w\\b.txt"));
        state.apply_delta(delta.finish());
        assert!(!state.complete());
        assert_eq!(state.conditions().len(), 2);

        let mut delta = Delta::default();
        delta.upsert(entry("C:\\W\\A.TXT"));
        state.apply_delta(delta.finish());
        assert_eq!(state.conditions(), vec![denied("C:\\w\\b.txt")]);

        let mut delta = Delta::default();
        delta.remove(Path::new("C:\\w"));
        state.apply_delta(delta.finish());
        assert!(state.complete());
        assert_eq!(state.index().len(), 0);
    }

    #[test]
    fn only_reading_a_denied_folder_again_settles_it() {
        // Issue #51: a journal record about the folder reads its own
        // metadata, not what is in it.
        let folder = Entry {
            is_dir: true,
            ..entry("C:\\w\\private")
        };
        let mut state = State::new(vec![entry("C:\\w\\a.txt"), folder.clone()]);
        state.finish_full_scan(denied_to(vec![
            denied("C:\\w\\private"),
            denied("C:\\w\\private\\deeper"),
        ]));
        let mut delta = Delta::default();
        delta.upsert(folder.clone());
        state.apply_delta(delta.finish());
        assert!(!state.complete());
        assert_eq!(state.recovery().len(), 2);

        // Read again in full: everything under it is settled, and what is
        // still wrong is reported again.
        let mut delta = Delta::default();
        delta.rescanned(Path::new("C:\\w\\private"));
        delta.upsert(folder);
        delta.issue(Path::new("C:\\w\\private"), denied("C:\\w\\private"));
        state.apply_delta(delta.finish());
        assert_eq!(state.recovery(), [denied("C:\\w\\private")]);

        let mut delta = Delta::default();
        delta.rescanned(Path::new("C:\\w\\private"));
        state.apply_delta(delta.finish());
        assert!(state.complete());
    }

    #[test]
    fn a_resumed_index_gets_its_unreadable_paths_back() {
        let mut state = State::loading();
        state.publish_cached(SearchIndex::new(vec![entry("C:\\w\\a.txt")]));
        state.resume(
            Some(42),
            vec![
                denied("C:\\w\\private"),
                // Not a path condition: dropped.
                Condition::warning(code::SCAN_ACCESS_DENIED, "no path"),
            ],
        );
        state.set_issue(REPLAY_ISSUE, None);
        let response = state.query(&SearchRequest::default()).unwrap();
        // As incomplete as it was saved, but not indexing, and resumable.
        assert!(!response.complete && !response.indexing);
        assert_eq!(response.conditions, [denied("C:\\w\\private")]);
        assert!(!state.needs_full_scan());
        assert_eq!(state.recovery(), [denied("C:\\w\\private")]);
    }

    #[test]
    fn a_loading_state_answers_as_incomplete_until_the_cache_is_published() {
        let mut state = State::loading();
        let response = state.query(&SearchRequest::default()).unwrap();
        assert!(response.entries.is_empty() && !response.complete && response.indexing);
        assert_eq!(codes(&response.conditions), [code::INDEX_LOADING]);
        assert_eq!(response.conditions[0].severity, Severity::Info);
        assert!(response.warnings[0].contains("loading the cached index"));

        state.publish_cached(SearchIndex::new(vec![entry("C:\\w\\a.txt")]));
        let response = state.query(&SearchRequest::default()).unwrap();
        assert_eq!(response.entries.len(), 1);
        // Still incomplete: no scan has confirmed the cache yet.
        assert!(!response.complete);
        assert!(response.warnings.is_empty() && response.conditions.is_empty());
    }

    #[test]
    fn replies_are_indexing_while_the_index_changes_on_its_own_and_not_for_a_lasting_gap() {
        let indexing = |state: &State| state.query(&SearchRequest::default()).unwrap().indexing;
        let mut state = State::loading();
        assert!(indexing(&state));
        state.publish_cached(SearchIndex::new(vec![entry("C:\\w\\a.txt")]));
        state.resume(None, Vec::new());
        assert!(indexing(&state));
        state.set_issue(REPLAY_ISSUE, None);
        assert!(!indexing(&state));

        state.begin_full_scan();
        assert!(indexing(&state));
        state.finish_full_scan(denied_to(vec![denied("C:\\w\\private")]));
        // A folder that cannot be read: incomplete, but nothing is under way.
        let response = state.query(&SearchRequest::default()).unwrap();
        assert!(!response.complete && !response.indexing);
        assert_eq!(codes(&response.conditions), [code::SCAN_ACCESS_DENIED]);

        state.publish_partial(SearchIndex::new(Vec::new()));
        assert!(indexing(&state));
    }

    /// `complete` is: not indexing, the last scan complete, and no
    /// condition of severity warning or above that is not the store's.
    #[test]
    fn completeness_is_derived_from_indexing_the_scan_and_the_conditions() {
        let path_issue = |state: &mut State| {
            let mut delta = Delta::default();
            delta.issue(Path::new("C:\\w\\x"), denied("C:\\w\\x"));
            state.apply_delta(delta.finish());
        };
        let notice = |state: &mut State| {
            state.set_issue(
                format!("{NON_UNICODE_NOTICE}c:"),
                Some(Condition::info(code::SCAN_NON_UNICODE, "skipped 2 entries")),
            );
        };
        for scanning in [false, true] {
            for loading in [false, true] {
                for replaying in [false, true] {
                    for with_path_issue in [false, true] {
                        for with_notice in [false, true] {
                            let mut state = State::new(vec![entry("C:\\w\\a.txt")]);
                            state.finish_full_scan(finished(true, Vec::new()));
                            if scanning {
                                state.begin_full_scan();
                            }
                            if loading {
                                state.issues.insert(
                                    LOADING_ISSUE.into(),
                                    Condition::info(code::INDEX_LOADING, "loading"),
                                );
                            }
                            if replaying {
                                state.resume(None, Vec::new());
                            }
                            if with_path_issue {
                                path_issue(&mut state);
                            }
                            if with_notice {
                                notice(&mut state);
                            }
                            let response = state.query(&SearchRequest::default()).unwrap();
                            let indexing = scanning || loading || replaying;
                            let case = format!(
                                "scanning {scanning}, loading {loading}, replaying {replaying}, \
                                 path issue {with_path_issue}, notice {with_notice}"
                            );
                            assert_eq!(response.indexing, indexing, "{case}");
                            assert_eq!(response.complete, !indexing && !with_path_issue, "{case}");
                            // The relation, from the list itself.
                            let gap = response.conditions.iter().any(is_gap);
                            assert_eq!(response.complete, !indexing && !gap, "{case}");
                            assert_eq!(state.status().complete, response.complete, "{case}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_failing_store_is_reported_but_leaves_the_index_complete() {
        let mut state = State::new(vec![entry("C:\\w\\a.txt")]);
        state.finish_full_scan(finished(true, Vec::new()));
        state.set_issue(
            PERSIST_ISSUE,
            Some(Condition::error(code::STORE_WRITE_FAILED, "cannot persist")),
        );
        state.set_issue(
            CORRUPT_ISSUE,
            Some(Condition::warning(code::STORE_CORRUPT, "set aside")),
        );
        let response = state.query(&SearchRequest::default()).unwrap();
        assert!(response.complete);
        assert_eq!(
            codes(&response.conditions),
            [code::STORE_WRITE_FAILED, code::STORE_CORRUPT]
        );
        assert!(!state.needs_full_scan());
        // A full scan does not settle the store's conditions.
        state.finish_full_scan(finished(true, Vec::new()));
        assert_eq!(state.conditions().len(), 2);
    }

    #[test]
    fn only_conditions_a_scan_can_settle_ask_for_reconciliation() {
        let mut state = State::new(vec![entry("C:\\w\\a.txt")]);
        // No full scan has completed yet.
        assert!(state.needs_full_scan());
        state.scan_complete = true;
        assert!(!state.needs_full_scan());

        // The store is retried on its own, and a replay is under way.
        state.set_issue(
            PERSIST_ISSUE,
            Some(Condition::warning(
                code::STORE_WRITE_FAILED,
                "cannot persist",
            )),
        );
        state.set_issue(
            REPLAY_ISSUE,
            Some(Condition::info(code::INDEX_REPLAYING, "replaying")),
        );
        assert!(!state.complete());
        assert!(!state.needs_full_scan());
        // Notices describe policy, not a gap.
        state.set_issue(
            "non-unicode:c:",
            Some(Condition::info(code::SCAN_NON_UNICODE, "skipped 2 entries")),
        );
        assert!(!state.needs_full_scan());

        state.set_issue(
            format!("{JOURNAL_ISSUE}c:"),
            Some(Condition::warning(code::JOURNAL_UNPLACEABLE, "3 unplaced")),
        );
        assert!(state.needs_full_scan());
        state.set_issue(format!("{JOURNAL_ISSUE}c:"), None);
        state.set_issue(
            format!("{WATCH_ISSUE}d:/data"),
            Some(Condition::warning(code::WATCH_UNAVAILABLE, "cannot watch")),
        );
        assert!(state.needs_full_scan());
        state.set_issue(format!("{WATCH_ISSUE}d:/data"), None);

        let mut delta = Delta::default();
        delta.issue(
            Path::new("C:\\w\\b.txt"),
            Condition::warning(code::SCAN_FAILED, "metadata unavailable"),
        );
        state.apply_delta(delta.finish());
        assert!(state.needs_full_scan());
    }

    #[test]
    fn denied_paths_leave_the_index_incomplete_but_resumable() {
        // A scan that could read everything but folders it was denied:
        // incomplete for searches, no reason to scan again, and the paths
        // are its recovery state.
        let mut state = State::new(Vec::new());
        state.finish_full_scan(FullScan {
            conditions: vec![Condition::info(code::SCAN_NON_UNICODE, "skipped")],
            ..denied_to(vec![denied("C:\\w\\private"), denied("C:\\w\\b\\locked")])
        });
        assert!(!state.complete() && !state.indexing());
        assert!(!state.needs_full_scan());
        assert_eq!(
            state.recovery(),
            [denied("C:\\w\\b\\locked"), denied("C:\\w\\private")]
        );
        assert_eq!(
            state.unreadable_paths(),
            [
                ("c:/w/b/locked".to_owned(), "C:\\w\\b\\locked".to_owned()),
                ("c:/w/private".to_owned(), "C:\\w\\private".to_owned()),
            ]
        );

        // The same from a delta, after a complete scan; reading the path
        // later settles it.
        let mut state = State::new(Vec::new());
        state.finish_full_scan(finished(true, Vec::new()));
        let mut delta = Delta::default();
        delta.issue(Path::new("C:\\w\\x"), denied("C:\\w\\x"));
        state.apply_delta(delta.finish());
        assert!(!state.complete() && !state.needs_full_scan());
        let mut delta = Delta::default();
        delta.upsert(entry("C:\\w\\x"));
        state.apply_delta(delta.finish());
        assert!(state.complete() && state.recovery().is_empty());

        // Anything else outstanding asks for a scan as before.
        let mut delta = Delta::default();
        delta.issue(Path::new("C:\\w\\y"), denied("C:\\w\\y"));
        state.apply_delta(delta.finish());
        state.set_issue(
            format!("{JOURNAL_ISSUE}c:"),
            Some(Condition::warning(code::JOURNAL_UNPLACEABLE, "3 unplaced")),
        );
        assert!(state.needs_full_scan());

        let mut state = State::new(Vec::new());
        state.finish_full_scan(FullScan {
            conditions: vec![Condition::warning(
                code::SCAN_FAILED,
                "cannot scan C:\\w\\busy",
            )],
            ..denied_to(vec![denied("C:\\w\\private")])
        });
        state.scan_complete = false;
        assert!(state.needs_full_scan());

        // An interrupted scan, or none yet, names no cause: due at once.
        let mut state = State::new(Vec::new());
        state.finish_full_scan(finished(false, Vec::new()));
        assert!(state.needs_full_scan());
    }

    #[test]
    fn deltas_update_the_index_time_but_not_the_full_scan_time() {
        let mut state = State::new(Vec::new());
        assert_eq!(state.status().last_full_scan_unix, None);
        assert_eq!(state.status().last_update_unix, None);

        let mut delta = Delta::default();
        delta.upsert(entry("C:\\w\\a.txt"));
        state.apply_delta(delta.finish());
        assert_eq!(state.status().last_full_scan_unix, None);
        assert!(state.status().last_update_unix.is_some());

        state.finish_full_scan(finished(true, Vec::new()));
        let status = state.status();
        assert!(status.last_full_scan_unix.is_some());
        assert_eq!(status.last_update_unix, status.last_full_scan_unix);
    }

    #[test]
    fn notices_are_reported_without_making_the_index_incomplete() {
        let mut state = State::new(vec![entry("C:\\w\\a.txt")]);
        state.finish_full_scan(finished(
            true,
            vec![Condition::info(
                code::SCAN_NON_UNICODE,
                "skipped 1 entry with a non-Unicode name",
            )],
        ));
        state.set_issue(
            "non-unicode:c:",
            Some(Condition::info(
                code::SCAN_NON_UNICODE,
                "skipped 2 changed entries",
            )),
        );
        let mut delta = Delta::default();
        delta.notice(
            Path::new("C:\\w"),
            Condition::info(code::SCAN_NON_UNICODE, "skipped an entry under C:\\w"),
        );
        state.apply_delta(delta.finish());
        assert!(state.complete());
        let status = state.status();
        assert_eq!(status.warnings.len(), 3);
        assert!(status
            .conditions
            .iter()
            .all(|condition| condition.severity == Severity::Info));
    }

    #[test]
    fn many_conditions_of_one_code_become_a_few_paths_and_a_count() {
        let many: Vec<Condition> = (0..1000).map(|i| denied(&format!("C:\\w\\{i}"))).collect();
        let mut state = State::new(Vec::new());
        state.finish_full_scan(denied_to(many));
        state.set_issue(
            "non-unicode:c:",
            Some(Condition::info(code::SCAN_NON_UNICODE, "skipped")),
        );
        let conditions = state.conditions();
        assert_eq!(conditions.len(), MAX_CONDITIONS_PER_CODE + 2);
        assert!(conditions[..MAX_CONDITIONS_PER_CODE]
            .iter()
            .all(|condition| condition.path.is_some() && condition.count == 1));
        let rest = &conditions[MAX_CONDITIONS_PER_CODE];
        assert_eq!(rest.code, code::SCAN_ACCESS_DENIED);
        assert_eq!(rest.severity, Severity::Warning);
        assert_eq!(rest.count as usize, 1000 - MAX_CONDITIONS_PER_CODE);
        assert_eq!(rest.path, None);
        // Info comes after the warnings.
        assert_eq!(conditions.last().unwrap().code, code::SCAN_NON_UNICODE);
        assert!(!state.complete());
    }

    #[test]
    fn conditions_beyond_the_limit_are_counted_instead_of_listed() {
        // Forty distinct codes: none aggregates, so the reply bound applies.
        let codes: Vec<String> = (0..40).map(|i| format!("test.code_{i}")).collect();
        let many: Vec<Condition> = codes
            .iter()
            .map(|code| Condition::info(code, format!("notice {code}")))
            .collect();
        let mut state = State::new(Vec::new());
        state.finish_full_scan(finished(true, many));
        state.set_issue(
            PERSIST_ISSUE,
            Some(Condition::warning(
                code::STORE_WRITE_FAILED,
                "cannot persist",
            )),
        );
        let status = state.status();
        assert_eq!(status.conditions.len(), MAX_REPLY_CONDITIONS);
        assert_eq!(status.warnings.len(), MAX_REPLY_CONDITIONS);
        // The warning comes first, whatever its source.
        assert_eq!(status.conditions[0].code, code::STORE_WRITE_FAILED);
        let truncated = status.conditions.last().unwrap();
        assert_eq!(truncated.code, code::CONDITIONS_TRUNCATED);
        assert_eq!(truncated.count, 41 - (MAX_REPLY_CONDITIONS as u32 - 1));
        assert_eq!(truncated.severity, Severity::Info);
        assert_eq!(
            status.warnings.last().unwrap(),
            &format!("{} additional warnings omitted", truncated.count)
        );
    }
}
