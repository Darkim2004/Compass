//! Live index state and the conditions that decide its completeness.

use super::delta::DeltaParts;
use super::scope::remove_key_subtree;
use crate::log;
use crate::Status;
use compass_core::{path_identity_key, Entry, SearchIndex};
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

/// Live index plus the conditions that decide whether it is complete.
///
/// Completeness combines the last full scan with unresolved conditions
/// found since. Per-path conditions clear when that path is later indexed
/// or removed; other conditions clear when their cause succeeds, and every
/// non-watch condition is reconciled by the next full scan. Notices (such
/// as skipped non-Unicode names) are reported but never make the index
/// incomplete: they describe policy, not a coverage gap.
pub(super) struct State {
    pub(super) search: SearchIndex,
    pub(super) last_scan_unix: Option<i64>,
    pub(super) last_rescan_reason: Option<String>,
    pub(super) scan_in_progress: bool,
    pub(super) scan_complete: bool,
    pub(super) scan_warnings: Vec<String>,
    pub(super) scan_notices: Vec<String>,
    /// Keyed by path identity.
    pub(super) path_issues: BTreeMap<String, String>,
    /// Keyed by category (see the `*_ISSUE` constants).
    pub(super) issues: BTreeMap<String, String>,
    /// Keyed by path identity.
    pub(super) path_notices: BTreeMap<String, String>,
    /// Keyed by category (see the `*_NOTICE` constants).
    pub(super) notices: BTreeMap<String, String>,
}

impl State {
    pub(super) fn new(entries: Vec<Entry>) -> Self {
        Self {
            search: SearchIndex::new(entries),
            last_scan_unix: None,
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

    pub(super) fn complete(&self) -> bool {
        self.scan_complete
            && !self.scan_in_progress
            && self.path_issues.is_empty()
            && self.issues.is_empty()
    }

    pub(super) fn warnings(&self) -> Vec<String> {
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
        if total <= MAX_STATUS_WARNINGS {
            return all.cloned().collect();
        }
        let mut warnings: Vec<String> = all.take(MAX_STATUS_WARNINGS - 1).cloned().collect();
        warnings.push(format!(
            "{} additional warnings omitted",
            total - (MAX_STATUS_WARNINGS - 1)
        ));
        warnings
    }

    pub(super) fn status(&self) -> Status {
        Status {
            indexed_entries: self.search.len(),
            complete: self.complete(),
            last_scan_unix: self.last_scan_unix,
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

pub(super) fn now_unix() -> Option<i64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs() as i64)
}

pub(super) fn bounded_warnings(mut warnings: Vec<String>) -> Vec<String> {
    if warnings.len() > MAX_STATUS_WARNINGS {
        let omitted = warnings.len() - (MAX_STATUS_WARNINGS - 1);
        warnings.truncate(MAX_STATUS_WARNINGS - 1);
        warnings.push(format!("{omitted} additional warnings omitted"));
    }
    warnings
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
}
