use super::super::test_trees::{on_disk, root_in, set_mode, Index, Moves};
use super::super::watcher::follow;
use super::super::TreeWatcher;
use super::*;
use crate::test_support::TempDir;
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use std::collections::{BTreeSet, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io::PipeWriter;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::symlink;
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

type Failures = Arc<Mutex<Vec<(Step, PathBuf, Errno)>>>;

fn failing_as(failures: &Failures) -> Box<Hook> {
    let failures = Arc::clone(failures);
    Box::new(move |step, entered: &Path| {
        let failures = failures.lock().unwrap();
        let mut failures = failures.iter();
        let failure = failures.find(|(at, folder, _)| *at == step && folder == entered);
        failure.map(|(_, _, errno)| *errno)
    })
}

struct Followed {
    tree: Tree,
    index: Index,
    _closing: PipeWriter,
}

impl Followed {
    fn over(root: &Path) -> Self {
        Self::within(root, &WatchLimits::default()).unwrap()
    }

    fn within(root: &Path, limits: &WatchLimits) -> Result<Self> {
        Self::hooked(root, limits, None)
    }

    fn hooked(root: &Path, limits: &WatchLimits, hook: Option<Box<Hook>>) -> Result<Self> {
        let (ending, closing) = Ending::new(limits)?;
        let mut tree = Tree::new(root, limits, ending)?;
        tree.hook = hook;
        tree.watch_tree(&tree.ground()?, root)?;
        tree.hook = None;
        Ok(Self {
            index: Index::of(root),
            tree,
            _closing: closing,
        })
    }

    fn failing(root: &Path, at: Step, folder: &Path, errno: Errno) -> Result<(Self, Failures)> {
        let failures = Failures::new(Mutex::new(vec![(at, folder.to_path_buf(), errno)]));
        let limits = WatchLimits::default();
        let mut followed = Self::hooked(root, &limits, Some(failing_as(&failures)))?;
        followed.tree.hook = Some(failing_as(&failures));
        Ok((followed, failures))
    }

    fn try_unread_again(&mut self) -> HashSet<PathBuf> {
        self.tree.tried_at -= UNREAD_RETRY;
        let mut changed = Changed::default();
        self.tree.take_batch(&mut changed).unwrap();
        self.index.read_again(&changed.paths);
        changed.paths
    }

    fn take_batch(&mut self, within: Duration) -> Result<Option<Changed>> {
        take_batch(&mut self.tree, within)
    }

    fn follow_until_quiet(&mut self) -> Result<()> {
        while let Some(changed) = self.take_batch(Duration::ZERO)? {
            self.index.read_again(&changed.paths);
        }
        Ok(())
    }

    fn watched(&self) -> BTreeSet<PathBuf> {
        let folders = &self.tree.folders;
        assert_eq!(folders.by_path.len(), folders.by_descriptor.len());
        for (path, descriptor) in &folders.by_path {
            assert_eq!(folders.by_descriptor.get(descriptor), Some(path));
        }
        let inotify = self.tree.inotify.as_raw_fd();
        let kernels = fs::read_to_string(format!("/proc/self/fdinfo/{inotify}")).unwrap();
        let kernels = kernels.lines().filter(|line| line.starts_with("inotify "));
        assert_eq!(kernels.count(), folders.by_path.len());
        folders
            .by_path
            .keys()
            .map(|path| path.to_path_buf())
            .collect()
    }

    fn assert_as_on_disk(&self) {
        let disk = on_disk(&self.tree.root);
        assert_eq!(self.index.known, disk);
        let folders: BTreeSet<PathBuf> = disk
            .into_iter()
            .filter(|path| path.symlink_metadata().unwrap().is_dir())
            .collect();
        assert_eq!(self.watched(), folders);
    }
}

fn take_batch(tree: &mut Tree, within: Duration) -> Result<Option<Changed>> {
    let within = Timespec {
        tv_sec: 0,
        tv_nsec: within.as_nanos().try_into().unwrap(),
    };
    let mut ready = [PollFd::new(&tree.inotify, PollFlags::IN)];
    if poll(&mut ready, Some(&within)) == Ok(0) {
        return Ok(None);
    }
    let mut changed = Changed::default();
    tree.take_batch(&mut changed)?;
    Ok(Some(changed))
}

// The kernel merges equal events in a row, so one writer alone never fills the queue.
fn write_until_told(file: &Path, writing: &AtomicBool) {
    while writing.load(Ordering::Relaxed) {
        fs::write(file, "x").unwrap();
    }
}

fn limited(allowed: usize) -> WatchLimits {
    WatchLimits {
        budget: Arc::new(Budget {
            allowed: Some(allowed),
            ..Budget::default()
        }),
        ..WatchLimits::default()
    }
}

fn used(limits: &WatchLimits) -> usize {
    limits.budget.used.load(Ordering::Relaxed)
}

#[test]
fn trees_made_at_once_while_another_writes_are_reported_and_watched() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let mut followed = Followed::over(&root);
    let writing = AtomicBool::new(true);
    let (sender, told) = mpsc::channel::<Changed>();
    let (tree, index) = (&mut followed.tree, &mut followed.index);
    std::thread::scope(|scope| {
        scope.spawn(|| write_until_told(&root.join("busy"), &writing));
        scope.spawn(move || {
            told.iter()
                .for_each(|changed| index.read_again(&changed.paths))
        });
        let maker = scope.spawn(|| {
            for made in 0..200 {
                let mut folder = root.join(format!("tree-{made}"));
                for name in ["a", "b", "c"] {
                    fs::create_dir(&folder).unwrap();
                    fs::write(folder.join("in.txt"), "").unwrap();
                    folder.push(name);
                }
            }
        });
        while !maker.is_finished() {
            if let Some(changed) = take_batch(tree, Duration::from_millis(10)).unwrap() {
                sender.send(changed).unwrap();
            }
        }
        drop(sender);
        writing.store(false, Ordering::Relaxed);
    });
    followed.follow_until_quiet().unwrap();
    followed.assert_as_on_disk();
    assert_eq!(followed.watched().len(), 1 + 200 * 3);
}

#[test]
fn every_two_kinds_of_moves_read_at_once_leave_the_index_and_the_watches_right() {
    let temp = TempDir::new();
    let moves = Moves::in_a_new_tree(&temp);
    let mut followed = Followed::over(&moves.root);
    for round in 0..4 * Moves::KINDS * Moves::KINDS {
        moves.make(round % Moves::KINDS, round);
        moves.make(round / Moves::KINDS % Moves::KINDS, round + 1);
        followed.follow_until_quiet().unwrap();
        followed.assert_as_on_disk();
    }
}

#[test]
fn moves_made_while_the_watches_are_added_leave_the_index_and_the_watches_right() {
    let temp = TempDir::new();
    let moves = Moves::in_a_new_tree(&temp);
    let mut followed = Followed::over(&moves.root);
    // How far the moves may run ahead of the reader, or the kernel's queue would overflow.
    let (ahead, behind) = mpsc::sync_channel(20);
    std::thread::scope(|scope| {
        let mover = scope.spawn(|| {
            let ahead = ahead;
            for round in 0..400 {
                ahead.send(()).unwrap();
                moves.make(round % Moves::KINDS, round);
            }
        });
        while !mover.is_finished() {
            if let Some(changed) = followed.take_batch(Duration::from_millis(1)).unwrap() {
                followed.index.read_again(&changed.paths);
            }
            behind.try_iter().for_each(drop);
        }
    });
    followed.follow_until_quiet().unwrap();
    followed.assert_as_on_disk();
}

#[test]
fn a_folder_whose_names_change_has_its_own_row_read_and_no_more() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let file = root.join("file");
    fs::write(&file, "").unwrap();
    let mut followed = Followed::over(&root);
    let mut told = |change: &dyn Fn()| {
        change();
        followed.take_batch(Duration::ZERO).unwrap().unwrap()
    };
    let written = told(&|| fs::write(&file, "x").unwrap());
    assert_eq!(written.paths, HashSet::from([file.clone()]));
    assert!(written.folders.is_empty(), "{written:?}");
    let renamed = told(&|| fs::rename(&file, root.join("other")).unwrap());
    assert_eq!(renamed.folders, HashSet::from([root.clone()]));
    let removed = told(&|| fs::remove_file(root.join("other")).unwrap());
    assert_eq!(removed.folders, HashSet::from([root.clone()]));
}

#[test]
fn a_folder_made_as_its_parent_gets_its_watch_is_watched_too() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    for made_at in [Step::Opened, Step::Watched] {
        let parent = root.clone();
        let hook = move |step, entered: &Path| {
            if step == made_at && entered == parent {
                fs::create_dir_all(entered.join("late/inner")).unwrap();
            }
            None
        };
        let mut followed =
            Followed::hooked(&root, &WatchLimits::default(), Some(Box::new(hook))).unwrap();
        followed.follow_until_quiet().unwrap();
        followed.assert_as_on_disk();
        assert_eq!(followed.watched().len(), 3);
        fs::remove_dir_all(root.join("late")).unwrap();
    }
}

#[test]
fn a_folder_replaced_by_a_link_to_a_watched_one_while_it_is_armed_takes_nothing_from_it() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    fs::create_dir_all(root.join("real/x")).unwrap();
    fs::create_dir_all(root.join("sub/x")).unwrap();
    let (replaced, folder) = (root.join("sub"), root.join("sub/x"));
    let (away, real) = (root.join("away"), root.join("real"));
    let hook = move |step, entered: &Path| {
        if step == Step::Opened && entered == folder {
            fs::rename(&replaced, &away).unwrap();
            symlink(&real, &replaced).unwrap();
        }
        None
    };
    let mut followed =
        Followed::hooked(&root, &WatchLimits::default(), Some(Box::new(hook))).unwrap();
    followed.follow_until_quiet().unwrap();
    followed.assert_as_on_disk();
    assert!(followed.watched().contains(&root.join("real/x")));
    assert!(followed.watched().contains(&root.join("away/x")));
}

#[test]
fn nothing_behind_a_link_is_watched() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let outside = temp.0.join("outside");
    fs::create_dir_all(outside.join("inner")).unwrap();
    symlink(&outside, root.join("before")).unwrap();
    let mut followed = Followed::over(&root);
    symlink(&outside, root.join("after")).unwrap();
    followed.follow_until_quiet().unwrap();
    assert_eq!(followed.watched(), [root.clone()].into());
    fs::write(outside.join("inner/new.txt"), "").unwrap();
    let more = followed.take_batch(Duration::from_millis(100)).unwrap();
    assert!(more.is_none(), "{more:?}");
}

#[test]
fn an_unreadable_folder_is_skipped_and_watched_once_it_can_be_read() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let closed = root.join("closed");
    fs::create_dir_all(closed.join("inner")).unwrap();
    set_mode(&closed, 0o000);
    if fs::read_dir(&closed).is_ok() {
        eprintln!("this account may read every folder");
        return;
    }
    let mut followed = Followed::over(&root);
    assert_eq!(followed.watched(), [root.clone()].into());
    set_mode(&closed, 0o755);
    followed.follow_until_quiet().unwrap();
    followed.assert_as_on_disk();
    assert_eq!(followed.watched().len(), 3);
}

#[test]
fn a_folder_that_could_only_be_listed_has_its_own_folders_watched_once_it_can_be_entered() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let listed = root.join("listed");
    fs::create_dir_all(listed.join("inner/deep")).unwrap();
    set_mode(&listed, 0o444);
    if fs::read_dir(listed.join("inner")).is_ok() {
        eprintln!("this account may enter every folder");
        return;
    }
    let mut followed = Followed::over(&root);
    assert_eq!(followed.watched(), [root.clone(), listed.clone()].into());
    set_mode(&listed, 0o755);
    followed.follow_until_quiet().unwrap();
    followed.assert_as_on_disk();
    assert_eq!(followed.watched().len(), 4);
}

#[test]
fn a_folder_that_fails_to_be_read_is_left_out_alone_and_watched_once_it_can_be_read() {
    for at in [Step::Opened, Step::Watched] {
        for errno in [Errno::IO, Errno::INVAL, Errno::UCLEAN] {
            let temp = TempDir::new();
            let root = root_in(&temp);
            let (damaged, healthy) = (root.join("damaged"), root.join("healthy"));
            fs::create_dir_all(damaged.join("inner/deep")).unwrap();
            fs::create_dir_all(healthy.join("inner")).unwrap();
            let (mut followed, failures) = Followed::failing(&root, at, &damaged, errno).unwrap();
            let mut expected = BTreeSet::from([root, healthy.clone(), healthy.join("inner")]);
            // Its watch comes before its listing.
            expected.extend((at == Step::Watched).then(|| damaged.clone()));
            assert_eq!(followed.watched(), expected);
            fs::write(healthy.join("inner/new"), "").unwrap();
            let changed = followed.take_batch(Duration::ZERO).unwrap().unwrap();
            assert!(changed.paths.contains(&healthy.join("inner/new")));
            followed.index.read_again(&changed.paths);

            assert_eq!(followed.try_unread_again(), HashSet::new());
            assert_eq!(followed.watched(), expected);

            failures.lock().unwrap().clear();
            assert_eq!(followed.try_unread_again(), HashSet::from([damaged]));
            followed.assert_as_on_disk();
            assert_eq!(followed.tree.wakes_at(), None);
        }
    }
}

#[test]
fn what_was_listed_before_a_listing_failed_is_watched_as_the_walk_enters_it() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let damaged = root.join("damaged");
    let deep = damaged.join("inner/deep");
    fs::create_dir_all(&deep).unwrap();
    let (mut followed, failures) =
        Followed::failing(&root, Step::Listed, &damaged, Errno::IO).unwrap();
    followed.assert_as_on_disk();
    assert!(followed.tree.wakes_at().is_some());
    fs::write(deep.join("new"), "").unwrap();
    followed.follow_until_quiet().unwrap();
    followed.assert_as_on_disk();
    assert_eq!(followed.try_unread_again(), HashSet::new());
    failures.lock().unwrap().clear();
    assert_eq!(followed.try_unread_again(), HashSet::from([damaged]));
    assert_eq!(followed.tree.wakes_at(), None);
}

#[test]
fn a_listing_that_fails_later_than_before_has_its_folder_told() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let damaged = root.join("damaged");
    fs::create_dir_all(damaged.join("inner")).unwrap();
    let (mut followed, failures) =
        Followed::failing(&root, Step::Watched, &damaged, Errno::IO).unwrap();
    assert!(!followed.watched().contains(&damaged.join("inner")));
    failures.lock().unwrap()[0].0 = Step::Listed;
    assert_eq!(followed.try_unread_again(), HashSet::from([damaged]));
    followed.assert_as_on_disk();
    assert!(followed.tree.wakes_at().is_some());
}

#[test]
fn a_folder_that_fails_as_it_is_made_does_not_end_the_watch() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let damaged = root.join("damaged");
    let (mut followed, failures) =
        Followed::failing(&root, Step::Opened, &damaged, Errno::IO).unwrap();
    fs::create_dir(&damaged).unwrap();
    followed.follow_until_quiet().unwrap();
    assert_eq!(followed.watched(), BTreeSet::from([root]));
    failures.lock().unwrap().clear();
    assert_eq!(followed.try_unread_again(), HashSet::from([damaged]));
    followed.assert_as_on_disk();
}

#[test]
fn a_folder_left_out_is_remembered_while_the_way_to_it_is_closed() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let (above, damaged) = (root.join("above"), root.join("above/damaged"));
    fs::create_dir_all(damaged.join("inner")).unwrap();
    let (mut followed, failures) =
        Followed::failing(&root, Step::Watched, &damaged, Errno::IO).unwrap();
    failures.lock().unwrap().clear();
    set_mode(&above, 0o000);
    if fs::read_dir(&above).is_ok() {
        eprintln!("this account may read every folder");
        return;
    }
    assert!(!followed.try_unread_again().contains(&damaged));
    set_mode(&above, 0o755);
    followed.follow_until_quiet().unwrap();
    assert!(!followed.watched().contains(&damaged.join("inner")));
    assert_eq!(followed.try_unread_again(), HashSet::from([damaged]));
    followed.assert_as_on_disk();
}

#[test]
fn a_folder_left_out_that_is_gone_is_forgotten() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let damaged = root.join("damaged");
    for replaced in [false, true] {
        fs::create_dir(&damaged).unwrap();
        let (mut followed, _failures) =
            Followed::failing(&root, Step::Opened, &damaged, Errno::IO).unwrap();
        fs::remove_dir(&damaged).unwrap();
        if replaced {
            fs::write(&damaged, "").unwrap();
        }
        followed.follow_until_quiet().unwrap();
        assert!(followed.tree.wakes_at().is_some());
        assert_eq!(followed.try_unread_again(), HashSet::new());
        assert_eq!(followed.tree.wakes_at(), None);
        followed.assert_as_on_disk();
    }
}

#[test]
fn a_failure_that_is_not_of_one_folder_ends_the_watch() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let folder = root.join("folder");
    fs::create_dir(&folder).unwrap();
    for (at, failed, errno) in [
        (Step::Opened, &root, Errno::IO),
        (Step::Watched, &root, Errno::IO),
        (Step::Adding, &folder, Errno::IO),
        (Step::Opened, &folder, Errno::MFILE),
        (Step::Opened, &folder, Errno::NFILE),
        (Step::Watched, &folder, Errno::NOMEM),
    ] {
        assert!(Followed::failing(&root, at, failed, errno).is_err());
    }
}

#[test]
fn a_quiet_watch_wakes_to_try_again_what_it_left_out() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let damaged = root.join("damaged");
    fs::create_dir(&damaged).unwrap();
    let (followed, failures) = Followed::failing(&root, Step::Opened, &damaged, Errno::IO).unwrap();
    let Followed {
        mut tree, _closing, ..
    } = followed;
    failures.lock().unwrap().clear();
    let (begun, soon) = (Instant::now(), Duration::from_millis(200));
    tree.tried_at = begun - UNREAD_RETRY + soon;
    let (sender, told) = mpsc::channel();
    let reader = follow(tree, move |changed, report, _| {
        let _ = sender.send((changed.paths, report));
    })
    .unwrap();
    let (paths, report) = told.recv_timeout(Duration::from_secs(20)).unwrap();
    assert_eq!((paths, report), (HashSet::from([damaged]), Report::Fine));
    assert!(begun.elapsed() >= soon);
    // Nothing is left to try, so nothing wakes it any more.
    assert!(told.recv_timeout(Duration::from_millis(300)).is_err());
    drop(_closing);
    reader.join().unwrap();
}

#[test]
fn an_excluded_folder_is_never_watched() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let excluded = root.join("in/excluded");
    fs::create_dir_all(excluded.join("inner")).unwrap();
    let limits = WatchLimits {
        exclusions: vec![(root.clone(), vec![excluded.clone()])],
        ..WatchLimits::default()
    };
    let mut followed = Followed::within(&root, &limits).unwrap();
    let expected = BTreeSet::from([root.clone(), root.join("in")]);
    assert_eq!(followed.watched(), expected);
    fs::remove_dir_all(root.join("in")).unwrap();
    fs::create_dir_all(excluded.join("again")).unwrap();
    followed.follow_until_quiet().unwrap();
    assert_eq!(followed.watched(), expected);
}

#[test]
fn a_disk_that_arrives_later_keeps_the_exclusions() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    fs::create_dir_all(root.join("excluded/below")).unwrap();
    let limits = WatchLimits::new(&[], &[root.join("excluded")], &Arc::default());
    let followed = Followed::within(&root, &limits).unwrap();
    assert_eq!(followed.watched(), BTreeSet::from([root]));
}

#[test]
fn a_change_of_the_roots_own_mode_is_told() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    fs::create_dir(root.join("below")).unwrap();
    let mut followed = Followed::over(&root);
    set_mode(&root, 0o700);
    let changed = followed.take_batch(Duration::ZERO).unwrap().unwrap();
    assert_eq!(changed.folders, HashSet::from([root.clone()]));
    assert!(changed.paths.is_empty());
    set_mode(&root.join("below"), 0o700);
    let changed = followed.take_batch(Duration::ZERO).unwrap().unwrap();
    assert!(changed.folders.is_empty());
    assert_eq!(changed.paths, HashSet::from([root.join("below")]));
}

#[test]
fn a_root_removed_or_replaced_ends_the_watch() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let mut followed = Followed::over(&root);
    fs::remove_dir(&root).unwrap();
    let ended = followed.follow_until_quiet().unwrap_err();
    assert!(ended.to_string().contains("was removed"), "{ended:#}");

    fs::create_dir(&root).unwrap();
    let mut followed = Followed::over(&root);
    let away = temp.0.join("away");
    fs::rename(&root, &away).unwrap();
    fs::create_dir(&root).unwrap();
    fs::create_dir(away.join("new")).unwrap();
    let ended = followed.follow_until_quiet().unwrap_err();
    assert!(ended.to_string().contains("another folder"), "{ended:#}");
}

#[test]
fn a_tree_with_more_folders_than_the_budget_is_refused_whole() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    for folder in ["a", "b", "c"] {
        fs::create_dir(root.join(folder)).unwrap();
    }
    let limits = limited(3);
    let refused = Followed::within(&root, &limits).err().unwrap().to_string();
    assert!(refused.contains("Compass may watch, 3 in all"), "{refused}");
    assert!(
        refused.contains("sysctl fs.inotify.max_user_watches="),
        "{refused}"
    );
    assert_eq!(used(&limits), 0);

    fs::remove_dir(root.join("c")).unwrap();
    let mut followed = Followed::within(&root, &limits).unwrap();
    assert_eq!(used(&limits), 3);
    fs::create_dir(root.join("c")).unwrap();
    let ended = followed.follow_until_quiet().unwrap_err().to_string();
    assert!(ended.contains("Compass may watch"), "{ended}");
    drop(followed);
    assert_eq!(used(&limits), 0);
}

#[test]
fn the_budget_is_shared_and_given_back() {
    let temp = TempDir::new();
    let (one, other) = (temp.0.join("one"), temp.0.join("other"));
    fs::create_dir_all(one.join("inner")).unwrap();
    fs::create_dir_all(other.join("inner")).unwrap();
    let limits = limited(3);
    let mut first = Followed::within(&one, &limits).unwrap();
    assert!(Followed::within(&other, &limits).is_err());
    assert_eq!(used(&limits), 2);
    fs::remove_dir(one.join("inner")).unwrap();
    first.follow_until_quiet().unwrap();
    assert_eq!(used(&limits), 1);
    let second = Followed::within(&other, &limits).unwrap();
    drop((first, second));
    assert_eq!(used(&limits), 0);
}

#[test]
fn a_watch_stops_while_it_is_armed() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let limits = WatchLimits::default();
    limits.stop.store(true, Ordering::Relaxed);
    assert!(TreeWatcher::arm(&root, &limits, |_, _, _| {}).is_err());
}

#[test]
fn a_queue_that_never_empties_delivers_its_changes_and_lets_the_watch_close() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let limits = WatchLimits::default();
    let (sender, told) = mpsc::channel();
    let watcher = TreeWatcher::arm(&root, &limits, move |changed, report, reason| {
        assert_eq!(report, Report::Fine, "{reason}");
        for path in changed.paths {
            let _ = sender.send(path);
        }
    })
    .unwrap();
    let writing = AtomicBool::new(true);
    std::thread::scope(|scope| {
        scope.spawn(|| write_until_told(&root.join("busy"), &writing));
        fs::create_dir(root.join("made")).unwrap();
        fs::write(root.join("made/inside"), "").unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while told.recv_timeout(Duration::from_secs(20)).unwrap() != root.join("made") {
            assert!(Instant::now() < deadline, "the new folder was not reported");
        }
        let closed = Instant::now();
        watcher.close(&root);
        writing.store(false, Ordering::Relaxed);
        assert!(closed.elapsed() < Duration::from_secs(10));
    });
    assert_eq!(used(&limits), 0);
    // The handler, and its sender, went with the thread.
    assert_eq!(told.iter().find(|path| path == &root), None);
}

#[test]
fn what_is_mounted_below_the_root_is_not_watched() {
    let root = Path::new("/dev");
    let mounted = left_out_below(root).unwrap();
    assert!(!mounted.is_empty(), "nothing is mounted below /dev");
    let watched = Followed::over(root).watched();
    assert!(watched.contains(root));
    let inside: Vec<_> = watched
        .iter()
        .filter(|folder| mounted.iter().any(|mount| folder.starts_with(mount)))
        .collect();
    assert!(inside.is_empty(), "{inside:?}");
}

#[test]
fn a_new_folder_whose_name_is_not_unicode_is_watched_by_its_text() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let mut followed = Followed::over(&root);
    let odd = root.join(OsStr::from_bytes(b"new\xff"));
    fs::create_dir_all(odd.join("below")).unwrap();
    followed.follow_until_quiet().unwrap();
    let odd = root.join("new\u{10F0FF}");
    let below = odd.join("below");
    assert_eq!(followed.watched(), BTreeSet::from([root, odd, below]));
}
