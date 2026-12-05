//! Ordered index changes and subtree rescans that produce them.

use super::scope::{identity, path_eq, remove_key_subtree, Scope};
use compass_core::condition::code;
use compass_core::{path_identity_key, Condition, Entry, Severity, VolumeId};
use compass_windows::unreadable;
use std::collections::{BTreeMap, HashSet};
use std::io::ErrorKind;
use std::path::Path;

/// Index changes accumulated in observation order.
///
/// The index and the store apply all removals before all upserts. A
/// removal therefore discards pending upserts and conditions under the
/// removed path, which makes that batched application equal to applying
/// every operation in sequence (a file created and then deleted within one
/// batch is not resurrected).
///
/// What settles a path condition is said explicitly (issue #51): a removal
/// or a rescan settles every condition at and under its path, a file's
/// upsert those of that file. A directory's upsert settles nothing: it
/// reads the directory's own metadata, not what is in it, which is what
/// its conditions are about.
#[derive(Default)]
pub(super) struct Delta {
    removals: Vec<String>,
    /// Directories that moved, by volume and file ID. The index moved
    /// their records along with them at once; they are dropped when the
    /// delta is applied, before its upserts index the directory again.
    moved: Vec<(VolumeId, u64)>,
    /// Paths whose contents were read again, in full (`rescan_into`).
    rescanned: Vec<String>,
    upserts: BTreeMap<String, Entry>,
    path_issues: BTreeMap<String, Condition>,
    path_notices: BTreeMap<String, Condition>,
}

pub(super) struct DeltaParts {
    pub(super) removals: Vec<String>,
    pub(super) moved: Vec<(VolumeId, u64)>,
    /// Settle the conditions at and under them, after the removals and
    /// before `path_issues` are added.
    pub(super) rescanned: Vec<String>,
    pub(super) upserts: Vec<Entry>,
    pub(super) path_issues: BTreeMap<String, Condition>,
    pub(super) path_notices: BTreeMap<String, Condition>,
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

    /// The directory `file` of `volume` moved: see `Delta::moved`. The
    /// caller also removes the path it moved from, which is what the store
    /// goes by.
    pub(super) fn moved(&mut self, volume: VolumeId, file: u64) {
        if !self.moved.contains(&(volume, file)) {
            self.moved.push((volume, file));
        }
    }

    /// The contents of `path` are about to be read again in full: the
    /// conditions at and under it are settled, and the rescan reports what
    /// is still wrong.
    pub(super) fn rescanned(&mut self, path: &Path) {
        let text = path.to_string_lossy().into_owned();
        let key = path_identity_key(&text);
        remove_key_subtree(&mut self.path_issues, &key);
        remove_key_subtree(&mut self.path_notices, &key);
        self.rescanned.push(text);
    }

    pub(super) fn upsert(&mut self, entry: Entry) {
        let key = path_identity_key(&entry.path);
        if !entry.is_dir {
            self.path_issues.remove(&key);
            self.path_notices.remove(&key);
        }
        self.upserts.insert(key, entry);
    }

    pub(super) fn issue(&mut self, path: &Path, condition: Condition) {
        self.path_issues.insert(identity(path), condition);
    }

    pub(super) fn notice(&mut self, path: &Path, condition: Condition) {
        self.path_notices.insert(identity(path), condition);
    }

    /// The paths this delta removes so far, to ask about many paths.
    pub(super) fn removed(&self) -> Removed {
        Removed(
            self.removals
                .iter()
                .map(|path| path_identity_key(path).trim_end_matches('/').to_owned())
                .collect(),
        )
    }

    pub(super) fn is_empty(&self) -> bool {
        self.removals.is_empty()
            && self.moved.is_empty()
            && self.rescanned.is_empty()
            && self.upserts.is_empty()
            && self.path_issues.is_empty()
            && self.path_notices.is_empty()
    }

    pub(super) fn finish(self) -> DeltaParts {
        DeltaParts {
            removals: self.removals,
            moved: self.moved,
            rescanned: self.rescanned,
            upserts: self.upserts.into_values().collect(),
            path_issues: self.path_issues,
            path_notices: self.path_notices,
        }
    }
}

/// The identity keys of the paths a delta removes (`Delta::removed`).
pub(super) struct Removed(HashSet<String>);

impl Removed {
    /// Whether `path`, or a directory above it, is removed.
    pub(super) fn covers(&self, path: &Path) -> bool {
        if self.0.is_empty() {
            return false;
        }
        let key = path_identity_key(&path.to_string_lossy());
        let mut key = key.trim_end_matches('/');
        loop {
            if self.0.contains(key) {
                return true;
            }
            match key.rfind('/') {
                Some(at) => key = &key[..at],
                None => return false,
            }
        }
    }
}

/// Settle `path` without reading it when the walk of its root would not
/// reach it (issue #126): a link above it (that walk lists the link as an
/// entry and enters nothing below it) or a folder above it gone makes it a
/// removal, and a folder above it that cannot be read an issue. Returns
/// whether `path` was settled so; if not, it is read as usual. Run before
/// anything reads `path` itself, since that read would go through the link.
pub(super) fn settle_unreached(path: &Path, scope: &Scope, delta: &mut Delta) -> bool {
    match scope.link_above(path) {
        Ok(None) => false,
        Ok(Some(_)) => {
            delta.remove(path);
            true
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            delta.remove(path);
            true
        }
        Err(error) => {
            delta.issue(
                path,
                unreadable(
                    format!("cannot read the folders above {}: {error}", path.display()),
                    Some(path),
                    Some(&error),
                ),
            );
            true
        }
    }
}

/// Index the current contents of `path` (inclusive) into `delta`.
pub(super) fn rescan_into(path: &Path, scope: &Scope, delta: &mut Delta) {
    if settle_unreached(path, scope, delta) {
        return;
    }
    // Gone before it could be read (a short-lived directory, usually): a
    // removal like any other, not a gap in coverage. The walk would report
    // a missing root as a warning.
    if std::fs::symlink_metadata(path).is_err_and(|error| error.kind() == ErrorKind::NotFound) {
        delta.remove(path);
        return;
    }
    match scope.walk_from(path) {
        // Shutting down: the partial walk is discarded with the process.
        Ok(result) if result.cancelled => {}
        Ok(result) => {
            // A start below a root that turned out not to be a directory (a
            // link, which is not walked, or a file) has nothing below it:
            // whatever the index still holds there goes, as a walk of the
            // root would not list it (issue #126). A directory keeps what
            // it holds that this walk did not reach, as before.
            if !scope.is_root(path)
                && result
                    .entries
                    .iter()
                    .any(|entry| !entry.is_dir && path_eq(Path::new(&entry.path), path))
            {
                delta.remove(path);
            }
            delta.rescanned(path);
            for entry in result.entries {
                delta.upsert(entry);
            }
            if let Some(summary) = summarize(path, &result.warnings) {
                delta.issue(path, summary);
            }
            if let Some(summary) = summarize(path, &result.notices) {
                delta.notice(path, summary);
            }
        }
        Err(err) => delta.issue(
            path,
            Condition::warning(
                code::SCAN_FAILED,
                format!("scan {} failed: {err:#}", path.display()),
            )
            .with_path(path.display().to_string()),
        ),
    }
}

/// One condition for everything a rescan of `path` reported: the first
/// message, with a count of the others. Access denied only if all of them
/// were, since that code is saved as recovery state and retried on its own.
fn summarize(path: &Path, conditions: &[Condition]) -> Option<Condition> {
    let first = conditions.first()?;
    let code = if conditions
        .iter()
        .all(|condition| condition.code == first.code)
    {
        first.code.as_str()
    } else if first.severity == Severity::Info {
        code::SCAN_NON_UNICODE
    } else {
        code::SCAN_FAILED
    };
    let message = match conditions.len() {
        1 => first.message.clone(),
        count => format!("{} (and {} more)", first.message, count - 1),
    };
    Some(
        Condition::new(first.severity, code, message)
            .with_path(path.display().to_string())
            .with_count(u32::try_from(conditions.len()).unwrap_or(u32::MAX)),
    )
}

#[cfg(test)]
mod tests;
