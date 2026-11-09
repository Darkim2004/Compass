//! What is indexed, and the path-identity comparisons that decide it.

use anyhow::Result;
use compass_core::{descendant_key_range, path_identity_key};
use compass_windows::{scan_each, scan_with_cancel, ScanResult};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// What is indexed, plus the cancellation flag for long walks.
pub(super) struct Scope<'a> {
    pub(super) roots: &'a [PathBuf],
    pub(super) exclusions: &'a [PathBuf],
    pub(super) cancel: &'a AtomicBool,
}

impl Scope<'_> {
    pub(super) fn contains(&self, path: &Path) -> bool {
        is_index_path(path, self.roots, self.exclusions)
    }

    pub(super) fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// Walk `roots` with this scope's exclusions, stopping on cancellation.
    pub(super) fn walk(&self, roots: &[PathBuf]) -> Result<ScanResult> {
        scan_with_cancel(roots, self.exclusions, self.cancel)
    }

    /// `walk`, handing each entry to `sink` instead of collecting them.
    pub(super) fn walk_into(
        &self,
        roots: &[PathBuf],
        sink: impl FnMut(compass_core::Entry),
    ) -> Result<ScanResult> {
        scan_each(roots, self.exclusions, self.cancel, sink)
    }
}

/// The indexing worker's own roots, exclusions and stop flag, lent out as a
/// `Scope` for each pass.
pub(super) struct OwnedScope {
    pub(super) roots: Vec<PathBuf>,
    pub(super) exclusions: Vec<PathBuf>,
    pub(super) stop: Arc<AtomicBool>,
}

impl OwnedScope {
    pub(super) fn scope(&self) -> Scope<'_> {
        Scope {
            roots: &self.roots,
            exclusions: &self.exclusions,
            cancel: &self.stop,
        }
    }
}

pub(super) fn remove_key_subtree<V>(map: &mut BTreeMap<String, V>, key: &str) {
    map.remove(key);
    let (lower, upper) = descendant_key_range(key);
    let doomed: Vec<String> = map
        .range(lower..upper)
        .map(|(key, _)| key.clone())
        .collect();
    for key in doomed {
        map.remove(&key);
    }
}

pub(super) fn identity(path: &Path) -> String {
    path_identity_key(&path.to_string_lossy())
}

fn key_is_under(key: &str, root: &str) -> bool {
    key == root
        || key
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/') || root.ends_with('/'))
}

fn is_index_path(path: &Path, roots: &[PathBuf], exclusions: &[PathBuf]) -> bool {
    let key = identity(path);
    roots.iter().any(|root| key_is_under(&key, &identity(root)))
        && !exclusions
            .iter()
            .any(|excluded| key_is_under(&key, &identity(excluded)))
}

pub(super) fn path_eq(left: &Path, right: &Path) -> bool {
    identity(left) == identity(right)
}

pub(super) fn path_is_under(path: &Path, root: &Path) -> bool {
    key_is_under(&identity(path), &identity(root))
}
