//! Filesystem notifications for roots without an active USN journal.

use super::journal::VolumeJournal;
use super::scope::{identity, path_eq, path_is_under};
use super::state::{SharedState, WATCH_ISSUE};
use compass_windows::volume_root;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub(super) enum WatchSignal {
    Paths(Vec<PathBuf>),
    Rescan(String),
}

/// Filesystem notifications for roots the USN journal does not cover.
pub(super) struct WatchSet {
    pub(super) watcher: RecommendedWatcher,
    pub(super) watched: Vec<PathBuf>,
}

impl WatchSet {
    pub(super) fn sync(&mut self, targets: &[PathBuf], shared: &SharedState) {
        for root in std::mem::take(&mut self.watched) {
            if targets.iter().any(|target| path_eq(target, &root)) {
                self.watched.push(root);
            } else {
                let _ = self.watcher.unwatch(&root);
            }
        }
        let mut updates = Vec::new();
        for target in targets {
            let key = watch_issue_key(target);
            if self.watched.iter().any(|root| path_eq(root, target)) {
                updates.push((key, None));
                continue;
            }
            match self.watcher.watch(target, RecursiveMode::Recursive) {
                Ok(()) => {
                    self.watched.push(target.clone());
                    updates.push((key, None));
                }
                Err(err) => updates.push((
                    key,
                    Some(format!("cannot watch {}: {err}", target.display())),
                )),
            }
        }
        if let Ok(mut state) = shared.write() {
            state.issues.retain(|key, _| {
                !key.starts_with(WATCH_ISSUE)
                    || targets.iter().any(|target| *key == watch_issue_key(target))
            });
            for (key, message) in updates {
                state.set_issue(key, message);
            }
        }
    }

    pub(super) fn covers(&self, path: &Path) -> bool {
        self.watched.iter().any(|root| path_is_under(path, root))
    }
}

fn watch_issue_key(root: &Path) -> String {
    format!("{WATCH_ISSUE}{}", identity(root))
}

/// Roots that need notifications: every root without the NTFS backend,
/// otherwise only roots on volumes without an active journal.
pub(super) fn watch_targets(
    roots: &[PathBuf],
    journals: &[VolumeJournal],
    ntfs_enabled: bool,
) -> Vec<PathBuf> {
    roots
        .iter()
        .filter(|root| {
            !ntfs_enabled
                || !journals.iter().any(|journal| {
                    volume_root(root).is_ok_and(|volume| path_eq(&volume, &journal.volume))
                })
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::volume::VolumeTree;
    use compass_windows::UsnCursor;

    #[test]
    fn watch_targets_skip_roots_on_journaled_volumes() {
        let journals = vec![VolumeJournal::new(
            PathBuf::from("C:\\"),
            UsnCursor {
                journal_id: 0,
                next_usn: 0,
            },
            VolumeTree::new(PathBuf::from("C:\\"), 5),
        )];
        let roots = vec![PathBuf::from("c:\\Users"), PathBuf::from("D:\\data")];
        assert_eq!(
            watch_targets(&roots, &journals, true),
            vec![PathBuf::from("D:\\data")]
        );
        assert_eq!(watch_targets(&roots, &journals, false), roots);
        assert_eq!(watch_targets(&roots, &[], true), roots);
    }
}
