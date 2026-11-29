//! Filesystem notifications for roots without an active USN journal.

use super::journal::VolumeJournal;
use super::scope::{identity, path_eq, path_is_under};
use super::state::{SharedState, WATCH_ISSUE};
use compass_core::condition::code;
use compass_core::Condition;
use compass_windows::volume_root;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

/// Which watch a signal comes from: the root it watches, and which watch of
/// that root, since each time a root is watched anew it gets another
/// `generation`. A signal of a watch since dropped (its drive removed, or
/// another volume on its letter, issue #94) is then told apart from the
/// current watch's (`WatchSet::current`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Tag {
    pub(super) root: PathBuf,
    pub(super) generation: u64,
}

#[derive(Debug)]
pub(super) enum WatchSignal {
    /// Paths that changed under the watched root.
    Paths(Tag, Vec<PathBuf>),
    /// The watch of the root failed or may have lost events.
    Rescan(Tag, String),
}

/// One watched root, with a watcher of its own so that what it reports says
/// which root it is about.
struct Watch {
    tag: Tag,
    _watcher: RecommendedWatcher,
}

/// Filesystem notifications for roots the USN journal does not cover.
///
/// A root that could not be watched for a while may have changed unseen
/// meanwhile, so its condition is not cleared when its watch is armed
/// again, only by a walk of it made with the watch armed throughout
/// (`sync`'s `walked`). Until then it is unsettled.
pub(super) struct WatchSet {
    sender: mpsc::Sender<WatchSignal>,
    /// Events under it (the host's own database and logs) are dropped at
    /// the source.
    data_directory: PathBuf,
    watched: Vec<Watch>,
    next_generation: u64,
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
    /// Nothing watched yet; the signals of every watch arrive on the
    /// receiver.
    pub(super) fn new(data_directory: PathBuf) -> (Self, mpsc::Receiver<WatchSignal>) {
        let (sender, receiver) = mpsc::channel::<WatchSignal>();
        let watches = Self {
            sender,
            data_directory,
            watched: Vec::new(),
            next_generation: 0,
            unsettled: Vec::new(),
            #[cfg(test)]
            refuse: None,
        };
        (watches, receiver)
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
        // Dropping a watcher stops it.
        self.watched
            .retain(|watch| listed(targets, &watch.tag.root));
        self.unsettled.retain(|root| listed(targets, root));
        let mut updates = Vec::new();
        let mut kept = Vec::new();
        let mut failed = Vec::new();
        for target in targets {
            let key = watch_issue_key(target);
            let armed = match self.is_watched(target) {
                true => Ok(()),
                false => self.watch(target).map(|watch| self.watched.push(watch)),
            };
            match armed {
                Ok(()) => {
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
            .filter(|root| self.is_watched(root))
            .cloned()
            .collect()
    }

    /// Drop the watch of `root`, so that the next `sync` arms a new one: the
    /// volume under it may have been away (a drive removed and connected
    /// again between two polls), and an old watch then reports nothing.
    pub(super) fn rearm(&mut self, root: &Path) {
        self.watched.retain(|watch| !path_eq(&watch.tag.root, root));
    }

    /// Whether `tag` is of a watch still in place: what an older watch of
    /// the root reported is not about what is watched now.
    pub(super) fn current(&self, tag: &Tag) -> bool {
        self.watched.iter().any(|watch| watch.tag == *tag)
    }

    fn is_watched(&self, root: &Path) -> bool {
        self.watched
            .iter()
            .any(|watch| path_eq(&watch.tag.root, root))
    }

    /// A watcher of `target` whose signals carry a new tag.
    fn watch(&mut self, target: &Path) -> notify::Result<Watch> {
        #[cfg(test)]
        if let Some(refuse) = self.refuse.as_mut() {
            if refuse(target) {
                return Err(notify::Error::generic("refused by the test"));
            }
        }
        self.next_generation += 1;
        let tag = Tag {
            root: target.to_path_buf(),
            generation: self.next_generation,
        };
        let (sender, data_directory, from) = (
            self.sender.clone(),
            self.data_directory.clone(),
            tag.clone(),
        );
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| match event {
                Err(err) => {
                    let _ = sender.send(WatchSignal::Rescan(
                        from.clone(),
                        format!("filesystem watcher error: {err}"),
                    ));
                }
                Ok(event) => {
                    if matches!(event.kind, notify::EventKind::Other) {
                        let _ = sender.send(WatchSignal::Rescan(
                            from.clone(),
                            "filesystem watcher reported possible event loss".into(),
                        ));
                    }
                    let paths: Vec<_> = event
                        .paths
                        .into_iter()
                        .filter(|path| !path_is_under(path, &data_directory))
                        .collect();
                    if !paths.is_empty() {
                        let _ = sender.send(WatchSignal::Paths(from.clone(), paths));
                    }
                }
            })?;
        watcher.watch(target, RecursiveMode::Recursive)?;
        Ok(Watch {
            tag,
            _watcher: watcher,
        })
    }

    /// Have `refuse` decide whether each watch asked of the system fails.
    #[cfg(test)]
    pub(super) fn refuse_with(&mut self, refuse: impl FnMut(&Path) -> bool + Send + 'static) {
        self.refuse = Some(Box::new(refuse));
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
    use std::time::Duration;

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
        let (mut watches, _events) = WatchSet::new(temp.0.join("data"));

        // A folder that does not exist cannot be watched.
        assert_eq!(watches.sync(&targets, &[], &shared), targets);
        assert_eq!(codes(), [code::WATCH_UNAVAILABLE]);
        assert!(watches.unsettled_but_watched().is_empty());

        // Watched now, but what changed meanwhile is still unseen.
        std::fs::create_dir(&root).unwrap();
        assert!(watches.sync(&targets, &[], &shared).is_empty());
        assert_eq!(codes(), [code::WATCH_UNAVAILABLE]);
        assert_eq!(watches.unsettled_but_watched(), targets);
        assert!(watches.is_watched(&root));

        // A walk with the watch armed settles it.
        assert!(watches.sync(&targets, &targets, &shared).is_empty());
        assert!(codes().is_empty());
        assert!(watches.unsettled_but_watched().is_empty());

        // A root no longer to be watched (a journal follows it now) is
        // forgotten, condition and all.
        let other = vec![temp.0.join("other")];
        assert_eq!(watches.sync(&other, &[], &shared), other);
        assert!(!watches.is_watched(&root));
        watches.sync(&[], &[], &shared);
        assert!(codes().is_empty());
        std::fs::create_dir(&other[0]).unwrap();
        assert!(watches.sync(&other, &[], &shared).is_empty());
        assert!(watches.unsettled_but_watched().is_empty());
        assert!(codes().is_empty());
    }

    /// What a watch reports names it, and once the root is watched anew
    /// (its drive came back) what the old watch reported is not current.
    #[test]
    fn signals_name_their_watch_and_a_new_watch_of_the_root_outdates_them() {
        let temp = TempDir::new();
        let (first, second) = (temp.0.join("a"), temp.0.join("b"));
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let shared: SharedState = Arc::new(RwLock::new(State::new(Vec::new())));
        let (mut watches, events) = WatchSet::new(temp.0.join("data"));
        let both = vec![first.clone(), second.clone()];
        assert!(watches.sync(&both, &both, &shared).is_empty());

        std::fs::write(second.join("new.txt"), "x").unwrap();
        let tag = loop {
            match events.recv_timeout(Duration::from_secs(10)).unwrap() {
                WatchSignal::Paths(tag, paths)
                    if paths.iter().any(|path| path.ends_with("new.txt")) =>
                {
                    break tag
                }
                _ => {}
            }
        };
        assert!(path_eq(&tag.root, &second));
        assert!(watches.current(&tag));

        watches.rearm(&second);
        assert!(!watches.current(&tag));
        assert!(watches.sync(&both, &[], &shared).is_empty());
        assert!(!watches.current(&tag), "the new watch has another tag");
        assert!(watches.is_watched(&second));
    }

    /// Watches dropped while their folders are removed never get stuck
    /// (issue #108). notify 8.2.1 could re-arm a dropped watch's read on its
    /// closed handle, which Windows may already have given to the removal's
    /// own open of a folder: both then waited on each other for good
    /// (notify-rs/notify#1051, fixed in 8.2.2). Being a race, it shows only
    /// over many rounds: `COMPASS_WATCH_CHURN_SECS` of them (default 20),
    /// failing once a worker makes no progress for
    /// `COMPASS_WATCH_CHURN_STUCK_SECS` (default 30).
    #[test]
    #[ignore = "a stress run of many seconds; see DEVELOPMENT.md"]
    fn watch_churn_dropped_watches_never_get_stuck() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Instant;
        let seconds = |name: &str, default: u64| {
            let value = std::env::var(name)
                .ok()
                .and_then(|value| value.parse().ok());
            Duration::from_secs(value.unwrap_or(default))
        };
        let run_for = seconds("COMPASS_WATCH_CHURN_SECS", 20);
        let stuck_after = seconds("COMPASS_WATCH_CHURN_STUCK_SECS", 30);
        assert!(
            !run_for.is_zero(),
            "COMPASS_WATCH_CHURN_SECS must be above 0"
        );
        const WORKERS: usize = 12;
        let temp = TempDir::new();
        let rounds: Arc<Vec<AtomicUsize>> =
            Arc::new((0..WORKERS).map(|_| AtomicUsize::new(0)).collect());
        let until = Instant::now() + run_for;
        let workers: Vec<_> = (0..WORKERS)
            .map(|worker| {
                let (rounds, base) = (Arc::clone(&rounds), temp.0.clone());
                std::thread::spawn(move || {
                    let shared: SharedState = Arc::new(RwLock::new(State::new(Vec::new())));
                    // Signals are not read: none is kept.
                    let (mut watches, events) = WatchSet::new(base.join("data"));
                    drop(events);
                    let mut round = 0;
                    while Instant::now() < until {
                        let folder = base.join(format!("w{worker}-{round}"));
                        std::fs::create_dir_all(&folder).unwrap();
                        let only = [folder.clone()];
                        assert!(watches.sync(&only, &only, &shared).is_empty());
                        // Reads that complete, so that one may be queued
                        // when the watch is dropped.
                        for file in 0..20 {
                            std::fs::write(folder.join(format!("{file}.txt")), "x").unwrap();
                        }
                        watches.sync(&[], &[], &shared);
                        let _ = std::fs::remove_dir_all(&folder);
                        round += 1;
                        rounds[worker].store(round, Ordering::Relaxed);
                    }
                })
            })
            .collect();
        let mut last: Vec<(usize, Instant)> = vec![(0, Instant::now()); WORKERS];
        while !workers.iter().all(|worker| worker.is_finished()) {
            std::thread::sleep(Duration::from_millis(100));
            for (worker, (seen, since)) in last.iter_mut().enumerate() {
                let now = rounds[worker].load(Ordering::Relaxed);
                if now != *seen {
                    (*seen, *since) = (now, Instant::now());
                } else if !workers[worker].is_finished() && since.elapsed() >= stuck_after {
                    // Removing the folders now could get stuck the same way.
                    let left = temp.0.clone();
                    std::mem::forget(temp);
                    panic!(
                        "worker {worker} is stuck after {now} rounds; {} is left",
                        left.display()
                    );
                }
            }
        }
        for worker in workers {
            worker.join().unwrap();
        }
        let total: usize = rounds
            .iter()
            .map(|round| round.load(Ordering::Relaxed))
            .sum();
        println!("{total} rounds over {WORKERS} workers");
        assert!(total > 0, "no round ran");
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
