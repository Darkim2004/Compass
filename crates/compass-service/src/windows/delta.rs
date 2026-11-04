//! Ordered index changes and subtree rescans that produce them.

use super::scope::{identity, remove_key_subtree, Scope};
use compass_core::{path_identity_key, Entry};
use compass_windows::scan_with_cancel;
use std::collections::BTreeMap;
use std::path::Path;

/// Index changes accumulated in observation order.
///
/// The index and the store apply all removals before all upserts. A
/// removal therefore discards pending upserts and conditions under the
/// removed path, which makes that batched application equal to applying
/// every operation in sequence (a file created and then deleted within one
/// batch is not resurrected).
#[derive(Default)]
pub(super) struct Delta {
    removals: Vec<String>,
    upserts: BTreeMap<String, Entry>,
    path_issues: BTreeMap<String, String>,
    path_notices: BTreeMap<String, String>,
}

pub(super) struct DeltaParts {
    pub(super) removals: Vec<String>,
    pub(super) upserts: Vec<Entry>,
    pub(super) path_issues: BTreeMap<String, String>,
    pub(super) path_notices: BTreeMap<String, String>,
}

impl Delta {
    pub(super) fn remove(&mut self, path: &Path) {
        let text = path.to_string_lossy().into_owned();
        let key = path_identity_key(&text);
        remove_key_subtree(&mut self.upserts, &key);
        remove_key_subtree(&mut self.path_issues, &key);
        remove_key_subtree(&mut self.path_notices, &key);
        self.removals.push(text);
    }

    pub(super) fn upsert(&mut self, entry: Entry) {
        let key = path_identity_key(&entry.path);
        self.path_issues.remove(&key);
        self.path_notices.remove(&key);
        self.upserts.insert(key, entry);
    }

    pub(super) fn issue(&mut self, path: &Path, message: String) {
        self.path_issues.insert(identity(path), message);
    }

    pub(super) fn notice(&mut self, path: &Path, message: String) {
        self.path_notices.insert(identity(path), message);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.removals.is_empty()
            && self.upserts.is_empty()
            && self.path_issues.is_empty()
            && self.path_notices.is_empty()
    }

    pub(super) fn finish(self) -> DeltaParts {
        DeltaParts {
            removals: self.removals,
            upserts: self.upserts.into_values().collect(),
            path_issues: self.path_issues,
            path_notices: self.path_notices,
        }
    }
}

/// Index the current contents of `path` (inclusive) into `delta`.
pub(super) fn rescan_into(path: &Path, scope: &Scope, delta: &mut Delta) {
    match scan_with_cancel(&[path.to_path_buf()], scope.exclusions, scope.cancel) {
        // Shutting down: the partial walk is discarded with the process.
        Ok(result) if result.cancelled => {}
        Ok(result) => {
            for entry in result.entries {
                delta.upsert(entry);
            }
            if let Some(summary) = summarize(&result.warnings) {
                delta.issue(path, summary);
            }
            if let Some(summary) = summarize(&result.notices) {
                delta.notice(path, summary);
            }
        }
        Err(err) => delta.issue(path, format!("scan {} failed: {err:#}", path.display())),
    }
}

fn summarize(messages: &[String]) -> Option<String> {
    let first = messages.first()?;
    Some(match messages.len() {
        1 => first.clone(),
        count => format!("{first} (and {} more)", count - 1),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::entry;

    #[test]
    fn delta_batches_match_sequential_application() {
        let mut delta = Delta::default();
        delta.upsert(entry("C:\\w\\a.txt"));
        delta.issue(Path::new("C:\\w\\b.txt"), "denied".into());
        delta.remove(Path::new("C:\\W"));
        delta.upsert(entry("C:\\w\\c.txt"));
        delta.upsert(entry("C:\\w-old\\d.txt"));
        let parts = delta.finish();
        let paths: Vec<_> = parts
            .upserts
            .iter()
            .map(|entry| entry.path.as_str())
            .collect();
        // a.txt was created then removed with its parent: it must not come back.
        assert_eq!(paths, vec!["C:\\w-old\\d.txt", "C:\\w\\c.txt"]);
        assert_eq!(parts.removals, vec!["C:\\W".to_string()]);
        assert!(parts.path_issues.is_empty());
    }
}
