//! Filesystem notifications for roots without an active USN journal.

use super::journal::VolumeJournal;
use super::scope::{identity, path_eq, path_is_under};
use super::state::{SharedState, WATCH_ISSUE};
use anyhow::{Context, Result};
use compass_core::condition::code;
use compass_core::Condition;
use compass_windows::volume_root;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

#[derive(Debug)]
pub(super) enum WatchSignal {
    Paths(Vec<PathBuf>),
    Rescan(String),
}

/// Filesystem notifications for roots the USN journal does not cover.
///
/// A root that could not be watched for a while may have changed unseen
/// meanwhile, so its condition is not cleared when its watch is armed
/// again, only by a walk of it made with the watch armed throughout
/// (`sync`'s `walked`). Until then it is unsettled.
pub(super) struct WatchSet {
    watcher: RecommendedWatcher,
    watched: Vec<PathBuf>,
    /// Targets that could not be watched at some point since they were
    /// last walked while watched.
    unsettled: Vec<PathBuf>,
    /// Decides whether to refuse a watch, in place of the system.
    #[cfg(test)]
    refuse: Option<Box<Refusal>>,
}

/// Whether to refuse to watch a path, in tests.
#[cfg(test)]
type Refusal = dyn FnMut(&Path) -> bool + Send;

impl WatchSet {
    /// A watcher with nothing watched yet. Events under `data_directory`
    /// (the host's own database and logs) are dropped at the source.
    pub(super) fn new(data_directory: PathBuf) -> Result<(Self, mpsc::Receiver<WatchSignal>)> {
        let (watch_tx, watch_rx) = mpsc::channel::<WatchSignal>();
        let watcher: RecommendedWatcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| match event {
                Err(err) => {
                    let _ = watch_tx.send(WatchSignal::Rescan(format!(
                        "filesystem watcher error: {err}"
                    )));
                }
                Ok(event) => {
                    if matches!(event.kind, notify::EventKind::Other) {
                        let _ = watch_tx.send(WatchSignal::Rescan(
                            "filesystem watcher reported possible event loss".into(),
                        ));
                    }
                    let paths: Vec<_> = event
                        .paths
                        .into_iter()
                        .filter(|path| !path_is_under(path, &data_directory))
                        .collect();
                    if !paths.is_empty() {
                        let _ = watch_tx.send(WatchSignal::Paths(paths));
                    }
                }
            })
            .context("create filesystem watcher")?;
        let watches = Self {
            watcher,
            watched: Vec::new(),
            unsettled: Vec::new(),
            #[cfg(test)]
            refuse: None,
        };
        Ok((watches, watch_rx))
    }

    /// Watch `targets` and nothing else. `walked` are the targets just
    /// walked with their watch armed throughout: they are settled. Any
    /// other target that is unsettled keeps its condition even once it is
    /// watched, and one that cannot be watched gets one. Returns the
    /// targets that could not be watched.
    pub(super) fn sync(
        &mut self,
        targets: &[PathBuf],
        walked: &[PathBuf],
        shared: &SharedState,
    ) -> Vec<PathBuf> {
        let listed = |list: &[PathBuf], path: &Path| list.iter().any(|item| path_eq(item, path));
        for root in std::mem::take(&mut self.watched) {
            if listed(targets, &root) {
                self.watched.push(root);
            } else {
                let _ = self.watcher.unwatch(&root);
            }
        }
        self.unsettled.retain(|root| listed(targets, root));
        let mut updates = Vec::new();
        let mut kept = Vec::new();
        let mut failed = Vec::new();
        for target in targets {
            let key = watch_issue_key(target);
            let armed = match listed(&self.watched, target) {
                true => Ok(()),
                false => self.watch(target),
            };
            match armed {
                Ok(()) => {
                    if !listed(&self.watched, target) {
                        self.watched.push(target.clone());
                    }
                    if listed(walked, target) {
                        self.unsettled.retain(|root| !path_eq(root, target));
                    }
                    match listed(&self.unsettled, target) {
                        true => kept.push(key),
                        false => updates.push((key, None)),
                    }
                }
                Err(err) => {
                    if !listed(&self.unsettled, target) {
                        self.unsettled.push(target.clone());
                    }
                    failed.push(target.clone());
                    updates.push((
                        key,
                        Some(
                            Condition::warning(
                                code::WATCH_UNAVAILABLE,
                                format!("cannot watch {}: {err}", target.display()),
                            )
                            .with_path(target.display().to_string()),
                        ),
                    ));
                }
            }
        }
        if let Ok(mut state) = shared.write() {
            state.replace_watch_issues(updates, &kept);
        }
        failed
    }

    /// The targets watched now that could not be at some point since they
    /// were last walked: what changed on them meanwhile only a walk finds.
    pub(super) fn unsettled_but_watched(&self) -> Vec<PathBuf> {
        self.unsettled
            .iter()
            .filter(|root| self.watched.iter().any(|watched| path_eq(watched, root)))
            .cloned()
            .collect()
    }

    fn watch(&mut self, target: &Path) -> notify::Result<()> {
        #[cfg(test)]
        if let Some(refuse) = self.refuse.as_mut() {
            if refuse(target) {
                return Err(notify::Error::generic("refused by the test"));
            }
        }
        self.watcher.watch(target, RecursiveMode::Recursive)
    }

    /// Have `refuse` decide whether each watch asked of the system fails.
    #[cfg(test)]
    pub(super) fn refuse_with(&mut self, refuse: impl FnMut(&Path) -> bool + Send + 'static) {
        self.refuse = Some(Box::new(refuse));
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
                    volume_root(root).is_ok_and(|volume| path_eq(&volume, journal.volume()))
                })
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::state::State;
    use crate::windows::test_support::TempDir;
    use crate::windows::volume::VolumeTree;
    use compass_windows::UsnCursor;
    use std::sync::{Arc, RwLock};

    #[test]
    fn a_root_watched_again_keeps_its_condition_until_walked_while_watched() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        let targets = vec![root.clone()];
        let shared: SharedState = Arc::new(RwLock::new(State::new(Vec::new())));
        let codes = || -> Vec<String> {
            let status = shared.read().unwrap().status();
            status.conditions.into_iter().map(|c| c.code).collect()
        };
        let (mut watches, _events) = WatchSet::new(temp.0.join("data")).unwrap();

        // A folder that does not exist cannot be watched.
        assert_eq!(watches.sync(&targets, &[], &shared), targets);
        assert_eq!(codes(), [code::WATCH_UNAVAILABLE]);
        assert!(watches.unsettled_but_watched().is_empty());

        // Watched now, but what changed meanwhile is still unseen.
        std::fs::create_dir(&root).unwrap();
        assert!(watches.sync(&targets, &[], &shared).is_empty());
        assert_eq!(codes(), [code::WATCH_UNAVAILABLE]);
        assert_eq!(watches.unsettled_but_watched(), targets);
        assert!(watches.covers(&root.join("a.txt")));

        // A walk with the watch armed settles it.
        assert!(watches.sync(&targets, &targets, &shared).is_empty());
        assert!(codes().is_empty());
        assert!(watches.unsettled_but_watched().is_empty());

        // A root no longer to be watched (a journal follows it now) is
        // forgotten, condition and all.
        let other = vec![temp.0.join("other")];
        assert_eq!(watches.sync(&other, &[], &shared), other);
        assert!(!watches.covers(&root.join("a.txt")));
        watches.sync(&[], &[], &shared);
        assert!(codes().is_empty());
        std::fs::create_dir(&other[0]).unwrap();
        assert!(watches.sync(&other, &[], &shared).is_empty());
        assert!(watches.unsettled_but_watched().is_empty());
        assert!(codes().is_empty());
    }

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
