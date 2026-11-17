//! What is indexed, and the path-identity comparisons that decide it.

use anyhow::Result;
use compass_core::{descendant_key_range, path_identity_key};
use compass_windows::{scan_each, scan_each_with_refs, scan_with_cancel, FileRef, ScanResult};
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

    /// `walk_into`, with each entry's file reference where the file
    /// system gives one.
    pub(super) fn walk_with_refs(
        &self,
        roots: &[PathBuf],
        sink: impl FnMut(compass_core::Entry, Option<FileRef>),
    ) -> Result<ScanResult> {
        scan_each_with_refs(roots, self.exclusions, self.cancel, sink)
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

pub(super) fn key_is_under(key: &str, root: &str) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_compared_by_identity_not_by_spelling() {
        // The same directory as the configuration and a change
        // notification may spell it.
        let data = Path::new("C:\\ProgramData\\Compass");
        assert!(path_is_under(
            Path::new("c:\\programdata\\COMPASS\\index.db-wal"),
            data
        ));
        assert!(path_is_under(Path::new("C:/ProgramData/Compass/"), data));
        assert!(path_eq(Path::new("c:\\PROGRAMDATA\\compass\\"), data));
        // The standard library compares these components exactly.
        assert!(!Path::new("c:\\programdata\\COMPASS\\index.db").starts_with(data));
        assert!(!path_is_under(
            Path::new("C:\\ProgramData\\Compass-old\\x"),
            data
        ));
        assert!(!path_is_under(Path::new("C:\\ProgramData"), data));
        // A volume root contains everything on it.
        assert!(path_is_under(Path::new("c:\\Users"), Path::new("C:\\")));
    }
}
