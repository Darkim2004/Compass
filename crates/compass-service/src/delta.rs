use super::scope::{identity, path_eq, path_is_under, remove_key_subtree, Scope};
use compass_core::condition::code;
use compass_core::{path_identity_key, Condition, Entry, Severity, VolumeId};
use compass_windows::{unreadable, verbatim, ScanResult};
use std::collections::{BTreeMap, HashSet};
use std::io::ErrorKind;
use std::path::Path;

#[derive(Default)]
pub(super) struct Delta {
    removals: Vec<String>,
    moved: Vec<(VolumeId, u64)>,
    rescanned: Vec<String>,
    rebound: Vec<String>,
    upserts: BTreeMap<String, Entry>,
    path_issues: BTreeMap<String, Condition>,
    path_notices: BTreeMap<String, Condition>,
}

pub(super) struct DeltaParts {
    pub(super) removals: Vec<String>,
    pub(super) moved: Vec<(VolumeId, u64)>,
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

    pub(super) fn moved(&mut self, volume: VolumeId, file: u64) {
        if !self.moved.contains(&(volume, file)) {
            self.moved.push((volume, file));
        }
    }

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

    pub(super) fn rebinds(&mut self, path: &Path, scope: &Scope) {
        if scope
            .exclusions
            .iter()
            .any(|excluded| path_is_under(excluded, path))
        {
            self.rebound.push(path.to_string_lossy().into_owned());
        }
    }

    pub(super) fn removed(&self) -> Covered {
        Covered::by(&self.removals)
    }

    pub(super) fn rebound(&self) -> Covered {
        Covered::by(&self.rebound)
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

#[derive(Default)]
pub(super) struct Covered(HashSet<String>);

impl Covered {
    pub(super) fn by(paths: &[impl AsRef<Path>]) -> Self {
        let mut covered = Self::default();
        for path in paths {
            covered.add(path.as_ref());
        }
        covered
    }

    pub(super) fn add(&mut self, path: &Path) {
        self.0.insert(covered_key(path));
    }

    pub(super) fn names(&self, path: &Path) -> bool {
        self.0.contains(&covered_key(path))
    }

    pub(super) fn covers(&self, path: &Path) -> bool {
        if self.0.is_empty() {
            return false;
        }
        let key = covered_key(path);
        let mut key = key.as_str();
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

fn covered_key(path: &Path) -> String {
    let key = path_identity_key(&path.to_string_lossy());
    key.trim_end_matches('/').to_owned()
}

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

pub(super) fn rescan_into(path: &Path, scope: &Scope, delta: &mut Delta) {
    read_into(path, false, scope, delta);
}

pub(super) fn replace_into(path: &Path, scope: &Scope, delta: &mut Delta) {
    read_into(path, true, scope, delta);
}

fn read_into(path: &Path, replace: bool, scope: &Scope, delta: &mut Delta) {
    // Before anything touches it: a file system mounted there since may not answer.
    if !scope.contains(path) {
        delta.remove(path);
        return;
    }
    if settle_unreached(path, scope, delta) {
        return;
    }
    let read = std::fs::symlink_metadata(verbatim(path));
    if read.is_err_and(|error| error.kind() == ErrorKind::NotFound) {
        delta.remove(path);
        return;
    }
    match scope.walk_from(path) {
        Ok(result) => take_walk(path, result, replace, scope, delta),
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

fn take_walk(path: &Path, result: ScanResult, replace: bool, scope: &Scope, delta: &mut Delta) {
    if result.cancelled {
        return;
    }
    if result.start_refused {
        // Nothing was read, so what is known of the path is settled only by a link above it.
        settle_unreached(path, scope, delta);
        return;
    }
    let is_leaf = |entry: &Entry| !entry.is_dir && path_eq(Path::new(&entry.path), path);
    if replace || (!scope.is_root(path) && result.entries.iter().any(is_leaf)) {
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
