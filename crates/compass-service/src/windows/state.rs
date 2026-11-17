//! Live index state and the conditions that decide its completeness.

use super::delta::DeltaParts;
use super::scope::remove_key_subtree;
use crate::log;
use crate::Status;
use anyhow::Result;
use compass_core::{path_identity_key, Response, SearchIndex, SearchRequest};
use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_STATUS_WARNINGS: usize = 32;

// Keys for conditions in `State::issues` and `State::notices`.
pub(super) const WATCH_ISSUE: &str = "watch:";
pub(super) const JOURNAL_ISSUE: &str = "journal:";
pub(super) const PERSIST_ISSUE: &str = "persist";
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
    pub(super) warnings: Vec<String>,
    pub(super) notices: Vec<String>,
    pub(super) complete: bool,
    /// Recorded as the last rescan reason when present.
    pub(super) rescan_reason: Option<String>,
    pub(super) persist_error: Option<String>,
}

/// Live index plus the conditions that decide whether it is complete.
///
/// Completeness combines the last full scan with unresolved conditions
/// found since. Per-path conditions clear when that path is later indexed
/// or removed; other conditions clear when their cause succeeds, and every
/// non-watch condition is reconciled by the next full scan. Notices (such
/// as skipped non-Unicode names) are reported but never make the index
/// incomplete: they describe policy, not a coverage gap.
pub(super) struct State {
    search: IndexCell,
    last_full_scan_unix: Option<i64>,
    last_update_unix: Option<i64>,
    last_rescan_reason: Option<String>,
    scan_in_progress: bool,
    scan_complete: bool,
    scan_warnings: Vec<String>,
    scan_notices: Vec<String>,
    /// Keyed by path identity.
    path_issues: BTreeMap<String, String>,
    /// Keyed by category (see the `*_ISSUE` constants).
    issues: BTreeMap<String, String>,
    /// Keyed by path identity.
    path_notices: BTreeMap<String, String>,
    /// Keyed by category (see the `*_NOTICE` constants).
    notices: BTreeMap<String, String>,
}

impl State {
    #[cfg(test)]
    pub(super) fn new(entries: Vec<compass_core::Entry>) -> Self {
        Self::with_index(SearchIndex::new(entries))
    }

    /// The state a host starts in: no results yet, because the cached
    /// index is still being loaded. Requests are answered meanwhile, as
    /// incomplete and with a warning that says why.
    pub(super) fn loading() -> Self {
        let mut state = Self::with_index(SearchIndex::default());
        state.issues.insert(
            LOADING_ISSUE.into(),
            "loading the cached index; results are not available yet".into(),
        );
        state
    }

    /// Serve the cached index until the first scan replaces it.
    pub(super) fn publish_cached(&mut self, index: SearchIndex) {
        self.search = new_index_cell(index);
        self.issues.remove(LOADING_ISSUE);
    }

    /// Carry on from an index a previous run left complete (already
    /// published by `publish_cached`): it counts as fully scanned, as of
    /// that run's last full scan, but stays incomplete until the journal
    /// has been replayed up to now.
    pub(super) fn resume(&mut self, last_full_scan_unix: Option<i64>) {
        self.scan_complete = true;
        self.last_full_scan_unix = last_full_scan_unix;
        self.issues.insert(
            REPLAY_ISSUE.into(),
            "replaying the changes made since Compass last ran".into(),
        );
    }

    /// Whether something is outstanding that only a full scan settles: an
    /// incomplete last scan, a path that could not be read, journal
    /// records that could not be placed, or a root that cannot be watched.
    /// A lagging store is not (it is retried on its own and says nothing
    /// about the index), nor is a replay still catching up.
    pub(super) fn needs_reconciliation(&self) -> bool {
        !self.scan_complete
            || !self.path_issues.is_empty()
            || self
                .issues
                .keys()
                .any(|key| key != PERSIST_ISSUE && key != REPLAY_ISSUE)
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
            scan_warnings: Vec::new(),
            scan_notices: Vec::new(),
            path_issues: BTreeMap::new(),
            issues: BTreeMap::new(),
            path_notices: BTreeMap::new(),
            notices: BTreeMap::new(),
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
        Ok(Response {
            entries: self.index().search(request)?,
            complete: self.complete(),
            warnings: self.warnings(),
            indexing: self.indexing(),
            conditions: Vec::new(),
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

    fn complete(&self) -> bool {
        self.scan_complete
            && !self.scan_in_progress
            && self.path_issues.is_empty()
            && self.issues.is_empty()
    }

    fn warnings(&self) -> Vec<String> {
        let total = self.scan_warnings.len()
            + self.issues.len()
            + self.path_issues.len()
            + self.scan_notices.len()
            + self.notices.len()
            + self.path_notices.len();
        let all = self
            .scan_warnings
            .iter()
            .chain(self.issues.values())
            .chain(self.path_issues.values())
            .chain(self.scan_notices.iter())
            .chain(self.notices.values())
            .chain(self.path_notices.values());
        bounded(total, all.cloned())
    }

    pub(super) fn status(&self) -> Status {
        Status {
            indexed_entries: self.index().len(),
            complete: self.complete(),
            last_full_scan_unix: self.last_full_scan_unix,
            last_update_unix: self.last_update_unix,
            scan_in_progress: self.scan_in_progress,
            warnings: self.warnings(),
            last_rescan_reason: self.last_rescan_reason.clone(),
        }
    }

    pub(super) fn set_issue(&mut self, key: impl Into<String>, message: Option<String>) {
        set_condition(
            &mut self.issues,
            key.into(),
            message,
            compass_core::Severity::Warning,
        );
    }

    pub(super) fn set_notice(&mut self, key: impl Into<String>, message: Option<String>) {
        set_condition(
            &mut self.notices,
            key.into(),
            message,
            compass_core::Severity::Info,
        );
    }

    /// Replace the watch conditions with `updates`, one per watched root.
    /// Conditions of roots that are no longer watched are dropped.
    pub(super) fn replace_watch_issues(&mut self, updates: Vec<(String, Option<String>)>) {
        self.issues.retain(|key, _| {
            !key.starts_with(WATCH_ISSUE) || updates.iter().any(|(watched, _)| watched == key)
        });
        for (key, message) in updates {
            self.set_issue(key, message);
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
        self.scan_warnings = vec!["NTFS names loaded; metadata scan is in progress".into()];
    }

    pub(super) fn finish_full_scan(&mut self, scan: FullScan) {
        self.search = scan.index;
        self.last_full_scan_unix = now_unix();
        self.last_update_unix = self.last_full_scan_unix;
        if scan.rescan_reason.is_some() {
            self.last_rescan_reason = scan.rescan_reason;
        }
        self.scan_warnings = bounded_warnings(scan.warnings);
        self.scan_notices = bounded_warnings(scan.notices);
        self.scan_in_progress = false;
        self.scan_complete = scan.complete;
        // A full scan reconciles every per-path and journal condition.
        // Watch conditions are re-evaluated by the caller's watch sync.
        self.path_issues.clear();
        self.path_notices.clear();
        self.notices.clear();
        self.issues.retain(|key, _| key.starts_with(WATCH_ISSUE));
        self.set_issue(PERSIST_ISSUE, scan.persist_error);
    }

    /// Apply an incremental update and record it as the latest one.
    pub(super) fn apply_delta(&mut self, delta: DeltaParts) {
        for path in &delta.removals {
            let key = path_identity_key(path);
            remove_key_subtree(&mut self.path_issues, &key);
            remove_key_subtree(&mut self.path_notices, &key);
        }
        for entry in &delta.upserts {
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
        for (key, message) in delta.path_issues {
            if self.path_issues.get(&key) != Some(&message) {
                log::warn(&message);
            }
            self.path_issues.insert(key, message);
        }
        self.path_notices.extend(delta.path_notices);
        self.last_update_unix = now_unix();
    }
}

/// Insert or clear a keyed condition, logging only actual changes.
fn set_condition(
    map: &mut BTreeMap<String, String>,
    key: String,
    message: Option<String>,
    level: compass_core::Severity,
) {
    match message {
        Some(message) => {
            if map.get(&key) != Some(&message) {
                log::write(level, None, &message);
                map.insert(key, message);
            }
        }
        None => {
            if map.remove(&key).is_some() {
                log::info(&format!("resolved: {key}"));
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

fn bounded_warnings(warnings: Vec<String>) -> Vec<String> {
    bounded(warnings.len(), warnings.into_iter())
}

/// At most `MAX_STATUS_WARNINGS` of the `total` warnings, the last one
/// replaced by a count of those omitted. Takes no more than it keeps.
fn bounded(total: usize, warnings: impl Iterator<Item = String>) -> Vec<String> {
    if total <= MAX_STATUS_WARNINGS {
        return warnings.collect();
    }
    let kept = MAX_STATUS_WARNINGS - 1;
    let mut bounded: Vec<String> = warnings.take(kept).collect();
    bounded.push(format!("{} additional warnings omitted", total - kept));
    bounded
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::entry;
    use crate::windows::delta::Delta;
    use std::path::Path;

    #[test]
    fn path_issues_clear_when_the_path_is_indexed_or_removed() {
        let mut state = State::new(vec![entry("C:\\w\\a.txt"), entry("C:\\w\\b.txt")]);
        state.scan_complete = true;
        assert!(state.complete());

        let mut delta = Delta::default();
        delta.issue(Path::new("C:\\w\\a.txt"), "access denied".into());
        delta.issue(Path::new("C:\\w\\b.txt"), "access denied".into());
        state.apply_delta(delta.finish());
        assert!(!state.complete());
        assert_eq!(state.warnings().len(), 2);

        let mut delta = Delta::default();
        delta.upsert(entry("C:\\W\\A.TXT"));
        state.apply_delta(delta.finish());
        assert_eq!(state.warnings(), vec!["access denied".to_string()]);

        let mut delta = Delta::default();
        delta.remove(Path::new("C:\\w"));
        state.apply_delta(delta.finish());
        assert!(state.complete());
        assert_eq!(state.index().len(), 0);
    }

    #[test]
    fn a_loading_state_answers_as_incomplete_until_the_cache_is_published() {
        let mut state = State::loading();
        let response = state.query(&SearchRequest::default()).unwrap();
        assert!(response.entries.is_empty() && !response.complete);
        assert_eq!(response.warnings.len(), 1);
        assert!(response.warnings[0].contains("loading the cached index"));

        state.publish_cached(SearchIndex::new(vec![entry("C:\\w\\a.txt")]));
        let response = state.query(&SearchRequest::default()).unwrap();
        assert_eq!(response.entries.len(), 1);
        // Still incomplete: no scan has confirmed the cache yet.
        assert!(!response.complete);
        assert!(response.warnings.is_empty());
    }

    #[test]
    fn replies_are_indexing_while_the_index_changes_on_its_own_and_not_for_a_lasting_gap() {
        let indexing = |state: &State| state.query(&SearchRequest::default()).unwrap().indexing;
        let mut state = State::loading();
        assert!(indexing(&state));
        state.publish_cached(SearchIndex::new(vec![entry("C:\\w\\a.txt")]));
        state.resume(None);
        assert!(indexing(&state));
        state.set_issue(REPLAY_ISSUE, None);
        assert!(!indexing(&state));

        state.begin_full_scan();
        assert!(indexing(&state));
        state.finish_full_scan(FullScan {
            index: new_index_cell(SearchIndex::new(vec![entry("C:\\w\\a.txt")])),
            warnings: vec!["cannot scan C:\\w\\private: Access is denied".into()],
            notices: Vec::new(),
            complete: false,
            rescan_reason: None,
            persist_error: None,
        });
        // A folder that cannot be read: incomplete, but nothing is under way.
        let response = state.query(&SearchRequest::default()).unwrap();
        assert!(!response.complete && !response.indexing);

        state.publish_partial(SearchIndex::new(Vec::new()));
        assert!(indexing(&state));
    }

    #[test]
    fn only_conditions_a_scan_can_settle_ask_for_reconciliation() {
        let mut state = State::new(vec![entry("C:\\w\\a.txt")]);
        // No full scan has completed yet.
        assert!(state.needs_reconciliation());
        state.scan_complete = true;
        assert!(!state.needs_reconciliation());

        // The store is retried on its own, and a replay is under way.
        state.set_issue(PERSIST_ISSUE, Some("cannot persist".into()));
        state.set_issue(REPLAY_ISSUE, Some("replaying".into()));
        assert!(!state.complete());
        assert!(!state.needs_reconciliation());
        // Notices describe policy, not a gap.
        state.set_notice("non-unicode:c:", Some("skipped 2 entries".into()));
        assert!(!state.needs_reconciliation());

        state.set_issue(format!("{JOURNAL_ISSUE}c:"), Some("3 unplaced".into()));
        assert!(state.needs_reconciliation());
        state.set_issue(format!("{JOURNAL_ISSUE}c:"), None);
        state.set_issue(format!("{WATCH_ISSUE}d:/data"), Some("cannot watch".into()));
        assert!(state.needs_reconciliation());
        state.set_issue(format!("{WATCH_ISSUE}d:/data"), None);

        let mut delta = Delta::default();
        delta.issue(Path::new("C:\\w\\b.txt"), "access denied".into());
        state.apply_delta(delta.finish());
        assert!(state.needs_reconciliation());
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

        state.finish_full_scan(FullScan {
            index: new_index_cell(SearchIndex::new(Vec::new())),
            warnings: Vec::new(),
            notices: Vec::new(),
            complete: true,
            rescan_reason: None,
            persist_error: None,
        });
        let status = state.status();
        assert!(status.last_full_scan_unix.is_some());
        assert_eq!(status.last_update_unix, status.last_full_scan_unix);
    }

    #[test]
    fn notices_are_reported_without_making_the_index_incomplete() {
        let mut state = State::new(vec![entry("C:\\w\\a.txt")]);
        state.scan_complete = true;
        state.scan_notices = vec!["skipped 1 entry with a non-Unicode name".into()];
        state.set_notice("non-unicode:c:", Some("skipped 2 changed entries".into()));
        let mut delta = Delta::default();
        delta.notice(Path::new("C:\\w"), "skipped an entry under C:\\w".into());
        state.apply_delta(delta.finish());
        assert!(state.complete());
        assert_eq!(state.warnings().len(), 3);
    }

    #[test]
    fn warnings_beyond_the_limit_are_counted_instead_of_listed() {
        let many: Vec<String> = (0..40).map(|i| format!("warning {i}")).collect();
        let scan = bounded_warnings(many.clone());
        assert_eq!(scan.len(), MAX_STATUS_WARNINGS);
        assert_eq!(
            scan[..MAX_STATUS_WARNINGS - 1],
            many[..MAX_STATUS_WARNINGS - 1]
        );
        assert_eq!(scan.last().unwrap(), "9 additional warnings omitted");
        assert_eq!(bounded_warnings(many[..32].to_vec()), many[..32]);

        // Status warnings combine sources under the same limit.
        let mut state = State::new(Vec::new());
        state.scan_warnings = scan;
        state.set_issue("persist", Some("cannot persist".into()));
        let warnings = state.warnings();
        assert_eq!(warnings.len(), MAX_STATUS_WARNINGS);
        assert_eq!(warnings.last().unwrap(), "2 additional warnings omitted");
    }
}
