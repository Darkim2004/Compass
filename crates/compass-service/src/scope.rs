use anyhow::{Context, Result};
use compass_core::{descendant_key_range, path_identity_key};
use compass_windows::{
    scan_below_root, scan_each, scan_each_with_refs, scan_with_cancel, verbatim, FileRef,
    ScanResult,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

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

    pub(super) fn walk(&self, roots: &[PathBuf]) -> Result<ScanResult> {
        scan_with_cancel(roots, self.exclusions, self.cancel)
    }

    pub(super) fn is_root(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| path_eq(root, path))
    }

    pub(super) fn walk_from(&self, start: &Path) -> Result<ScanResult> {
        if self.is_root(start) {
            return self.walk(&[start.to_path_buf()]);
        }
        let root = self
            .root_above(start)
            .with_context(|| format!("{} is under no configured root", start.display()))?;
        scan_below_root(root, start, self.exclusions, self.cancel)
    }

    fn root_above(&self, path: &Path) -> Option<&Path> {
        self.roots
            .iter()
            .filter(|root| path_is_under(path, root))
            .max_by_key(|root| identity(root).len())
            .map(PathBuf::as_path)
    }

    pub(super) fn link_above(&self, path: &Path) -> std::io::Result<Option<PathBuf>> {
        let Some(root) = self.root_above(path) else {
            return Ok(None);
        };
        let root = identity(root);
        if identity(path) == root {
            return Ok(None);
        }
        let mut between: Vec<&Path> = path
            .ancestors()
            .skip(1)
            .take_while(|ancestor| identity(ancestor) != root)
            .collect();
        between.reverse();
        for ancestor in between {
            if std::fs::symlink_metadata(verbatim(ancestor))?
                .file_type()
                .is_symlink()
            {
                return Ok(Some(ancestor.to_path_buf()));
            }
        }
        Ok(None)
    }

    pub(super) fn walk_into(&self, sink: impl FnMut(compass_core::Entry)) -> Result<ScanResult> {
        scan_each(self.roots, self.exclusions, self.cancel, sink)
    }

    pub(super) fn walk_with_refs(
        &self,
        sink: impl FnMut(compass_core::Entry, Option<FileRef>),
    ) -> Result<ScanResult> {
        scan_each_with_refs(self.roots, self.exclusions, self.cancel, sink)
    }
}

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

pub(super) fn remove_key_subtree<V>(map: &mut BTreeMap<String, V>, key: &str) -> Vec<(String, V)> {
    let mut removed: Vec<(String, V)> = map.remove_entry(key).into_iter().collect();
    let (lower, upper) = descendant_key_range(key);
    let doomed: Vec<String> = map
        .range(lower..upper)
        .map(|(key, _)| key.clone())
        .collect();
    for key in doomed {
        if let Some(value) = map.remove(&key) {
            removed.push((key, value));
        }
    }
    removed
}

pub(super) fn identity(path: &Path) -> String {
    debug_assert!(
        path.to_str().is_some(),
        "{path:?} is not the text of a path"
    );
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
mod tests;
