//! Live index state and the conditions that decide its completeness.

use super::delta::DeltaParts;
use super::scope::remove_key_subtree;
use crate::log;
use crate::Status;
use anyhow::Result;
use compass_core::{path_identity_key, Entry, Response, SearchIndex, SearchRequest};
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_STATUS_WARNINGS: usize = 32;

// Keys for conditions in `State::issues` and `State::notices`.
pub(super) const WATCH_ISSUE: &str = "watch:";
pub(super) const JOURNAL_ISSUE: &str = "journal:";
pub(super) const PERSIST_ISSUE: &str = "persist";
pub(super) const CURSOR_ISSUE: &str = "cursors";
pub(super) const NON_UNICODE_NOTICE: &str = "non-unicode:";

pub(super) type SharedState = Arc<RwLock<State>>;

/// What a finished full scan publishes; see `State::finish_full_scan`.
pub(super) struct FullScan {
    pub(super) index: SearchIndex,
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
    search: SearchIndex,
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
    pub(super) fn new(entries: Vec<Entry>) -> Self {
        Self::with_index(SearchIndex::new(entries))
    }

    /// State serving `search` (the cached index) until the first scan.
    pub(super) fn with_index(search: SearchIndex) -> Self {
        Self {
            search,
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

    #[cfg(test)]
    pub(super) fn index(&self) -> &SearchIndex {
        &self.search
    }

    /// Live entries, each built on demand from the index.
    pub(super) fn active_entries(&self) -> impl Iterator<Item = Entry> + '_ {
        self.search.active_entries()
    }

    /// Run a search, reporting the index's current completeness with it.
    pub(super) fn query(&self, request: &SearchRequest) -> Result<Response> {
        Ok(Response {
            entries: self.search.search(request)?,
            complete: self.complete(),
            warnings: self.warnings(),
        })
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
            indexed_entries: self.search.len(),
            complete: self.complete(),
            last_full_scan_unix: self.last_full_scan_unix,
            last_update_unix: self.last_update_unix,
            scan_in_progress: self.scan_in_progress,
            warnings: self.warnings(),
            last_rescan_reason: self.last_rescan_reason.clone(),
        }
    }

    pub(super) fn set_issue(&mut self, key: impl Into<String>, message: Option<String>) {
        set_condition(&mut self.issues, key.into(), message, log::Level::Warn);
    }

    pub(super) fn set_notice(&mut self, key: impl Into<String>, message: Option<String>) {
        set_condition(&mut self.notices, key.into(), message, log::Level::Info);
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
        self.search = index;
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
        self.search.apply_changes(delta.upserts, &delta.removals);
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
    level: log::Level,
) {
    match message {
        Some(message) => {
            if map.get(&key) != Some(&message) {
                log::write(level, &message);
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
        assert_eq!(state.search.len(), 0);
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
            index: SearchIndex::new(Vec::new()),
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
