//! What is indexed, and the path-identity comparisons that decide it.

use compass_core::{descendant_key_range, path_identity_key};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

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
