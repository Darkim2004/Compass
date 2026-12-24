use super::*;
use crate::test_support::TempDir;
use compass_windows::{scan, scan_below_root};
use rustix::fs::{renameat_with, RenameFlags, CWD};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::sync::mpsc;
use std::time::{Duration, Instant};

struct Index {
    root: PathBuf,
    known: BTreeSet<PathBuf>,
}

impl Index {
    fn read_again(&mut self, changed: &HashSet<PathBuf>) {
        for path in changed {
            self.known.retain(|known| !known.starts_with(path));
            if path.symlink_metadata().is_ok() {
                let read = scan_below_root(&self.root, path, &[], &AtomicBool::new(false));
                let read = read.unwrap().entries.into_iter();
                self.known.extend(read.map(|entry| entry.path.into()));
            }
        }
    }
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
        let (closed, closing) = std::io::pipe()?;
        let mut tree = Tree::new(root, limits, closed)?;
        tree.hook = hook;
        tree.watch_tree(&tree.ground()?, root)?;
        tree.hook = None;
        Ok(Self {
            index: Index {
                root: root.to_path_buf(),
                known: on_disk(root),
            },
            tree,
            _closing: closing,
        })
    }

    fn take_batch(&mut self, within: Duration) -> Result<Option<HashSet<PathBuf>>> {
        take_batch(&mut self.tree, within)
    }

    fn follow_until_quiet(&mut self) -> Result<()> {
        while let Some(changed) = self.take_batch(Duration::ZERO)? {
            self.index.read_again(&changed);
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

fn take_batch(tree: &mut Tree, within: Duration) -> Result<Option<HashSet<PathBuf>>> {
    let within = Timespec {
        tv_sec: 0,
        tv_nsec: within.as_nanos().try_into().unwrap(),
    };
    let mut ready = [PollFd::new(&tree.inotify, PollFlags::IN)];
    if poll(&mut ready, Some(&within)) == Ok(0) {
        return Ok(None);
    }
    let mut changed = HashSet::new();
    let mut buffer = vec![MaybeUninit::uninit(); BUFFER];
    tree.take_batch(&mut buffer, &mut changed)?;
    Ok(Some(changed))
}

// The kernel merges equal events in a row, so one writer alone never fills the queue.
fn write_until_told(file: &Path, writing: &AtomicBool) {
    while writing.load(Ordering::Relaxed) {
        fs::write(file, "x").unwrap();
    }
}

fn on_disk(root: &Path) -> BTreeSet<PathBuf> {
    let found = scan(&[root.to_path_buf()], &[]).unwrap();
    found
        .entries
        .into_iter()
        .map(|entry| entry.path.into())
        .collect()
}

fn root_in(temp: &TempDir) -> PathBuf {
    let root = temp.0.join("root");
    fs::create_dir_all(&root).unwrap();
    root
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

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn trees_made_at_once_while_another_writes_are_reported_and_watched() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let mut followed = Followed::over(&root);
    let writing = AtomicBool::new(true);
    let (sender, told) = mpsc::channel();
    let (tree, index) = (&mut followed.tree, &mut followed.index);
    std::thread::scope(|scope| {
        scope.spawn(|| write_until_told(&root.join("busy"), &writing));
        scope.spawn(move || told.iter().for_each(|changed| index.read_again(&changed)));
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

struct Moves {
    root: PathBuf,
    outside: PathBuf,
}

impl Moves {
    const KINDS: usize = 7;

    fn in_a_new_tree(temp: &TempDir) -> Self {
        let (root, outside) = (root_in(temp), temp.0.join("outside"));
        fs::create_dir(&outside).unwrap();
        for top in 0..4 {
            fs::create_dir_all(root.join(format!("{top}/inner/deep-{top}"))).unwrap();
            fs::write(root.join(format!("{top}/inner/file")), "").unwrap();
        }
        Self { root, outside }
    }

    fn make(&self, kind: usize, round: usize) {
        let at = |top: usize| self.root.join((top % 4).to_string());
        let (one, other) = (at(round), at(round + 1));
        match kind {
            0 => renameat_with(CWD, &one, CWD, &other, RenameFlags::EXCHANGE).unwrap(),
            1 => {
                fs::rename(&one, self.outside.join("away")).unwrap();
                fs::create_dir_all(one.join("inner/new")).unwrap();
                fs::rename(self.outside.join("away"), one.join("back")).unwrap();
            }
            2 => {
                fs::rename(one.join("inner"), self.root.join("twice")).unwrap();
                fs::rename(self.root.join("twice"), one.join("inner")).unwrap();
            }
            3 => {
                fs::remove_dir_all(&one).unwrap();
                fs::create_dir_all(one.join("inner/deep")).unwrap();
            }
            4 => {
                fs::rename(other.join("inner"), one.join("moved")).unwrap();
                fs::create_dir(other.join("inner")).unwrap();
                fs::remove_dir_all(one.join("moved")).unwrap();
            }
            5 => {
                let mode = [0o700, 0o755][round % 2];
                set_mode(&one, mode);
                set_mode(&other.join("inner"), mode);
            }
            _ => {
                let gone = self.outside.join(format!("gone-{round}"));
                fs::rename(one.join("inner"), gone).unwrap();
                fs::create_dir(one.join("inner")).unwrap();
            }
        }
    }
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
                followed.index.read_again(&changed);
            }
            behind.try_iter().for_each(drop);
        }
    });
    followed.follow_until_quiet().unwrap();
    followed.assert_as_on_disk();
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
    assert_eq!(
        followed.take_batch(Duration::from_millis(100)).unwrap(),
        None
    );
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
    let watcher = TreeWatcher::arm(&root, &limits, move |paths, report, reason| {
        assert_eq!(report, Report::Fine, "{reason}");
        for path in paths {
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
    let mounted = mounts_below(root).unwrap();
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
fn a_new_folder_whose_name_is_not_unicode_is_not_watched() {
    let temp = TempDir::new();
    let root = root_in(&temp);
    let mut followed = Followed::over(&root);
    let odd = root.join(OsStr::from_bytes(b"new\xff"));
    fs::create_dir_all(odd.join("below")).unwrap();
    followed.follow_until_quiet().unwrap();
    assert_eq!(followed.watched(), BTreeSet::from([root]));
}
