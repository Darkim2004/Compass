use super::*;
use crate::windows::removal::{open_alone, open_alone_once};
use crate::windows::state::State;
use crate::windows::test_support::TempDir;
use crate::windows::volume::VolumeTree;
use compass_windows::UsnCursor;
use notify::event::{Flag, RemoveKind};
use std::sync::RwLock;

fn new_shared() -> SharedState {
    Arc::new(RwLock::new(State::new(Vec::new())))
}

fn codes(shared: &SharedState) -> Vec<String> {
    let status = shared.read().unwrap().status();
    status.conditions.into_iter().map(|c| c.code).collect()
}

/// A walk of `roots` that the scan published with nothing disturbed.
fn walked(watches: &mut WatchSet, roots: &[PathBuf], shared: &SharedState) -> Walk {
    let walk = watches.begin_walk(roots, shared);
    walk.disturbed();
    walk
}

/// The next paths a watch reports under its root.
fn next_paths(events: &mpsc::Receiver<WatchSignal>, name: &str) -> Tag {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match events
            .recv_timeout(left)
            .expect("the watch reported nothing")
        {
            WatchSignal::Paths(tag, paths) if paths.iter().any(|path| path.ends_with(name)) => {
                return tag
            }
            _ => {}
        }
    }
}

#[test]
fn notifications_say_what_they_mean_for_the_watch() {
    let root = PathBuf::from("D:\\watched");
    let data = PathBuf::from("D:\\watched\\data");
    let event = |kind: EventKind, path: &str| notify::Event::new(kind).add_path(path.into());
    let report = |result| classify(result, &root, &data);

    let (paths, said, _) = report(Err(notify::Error::generic("read failed")));
    assert_eq!((paths, said), (vec![], Report::Ended));
    // A rescan notice, with no path.
    let rescan = notify::Event::new(EventKind::Other).set_flag(Flag::Rescan);
    assert_eq!(report(Ok(rescan)).1, Report::Missed);
    // Flagged whatever its kind.
    let flagged = event(EventKind::Any, "D:\\watched\\a.txt").set_flag(Flag::Rescan);
    assert_eq!(report(Ok(flagged)).1, Report::Missed);
    // The watched folder itself removed, under another case and
    // separator: the watch has ended, and the removal is a change.
    let (paths, said, _) = report(Ok(event(
        EventKind::Remove(RemoveKind::Folder),
        "d:/WATCHED",
    )));
    assert_eq!(
        (paths, said),
        (vec![PathBuf::from("d:/WATCHED")], Report::Ended)
    );
    // A folder under it removed is a change only.
    let (paths, said, _) = report(Ok(event(
        EventKind::Remove(RemoveKind::Any),
        "D:\\watched\\sub",
    )));
    assert_eq!(
        (paths, said),
        (vec![PathBuf::from("D:\\watched\\sub")], Report::Fine)
    );
    // The data directory's changes are dropped.
    let (paths, said, _) = report(Ok(event(
        EventKind::Create(notify::event::CreateKind::File),
        "D:\\watched\\data\\index.db",
    )));
    assert_eq!((paths, said), (vec![], Report::Fine));
}

/// An error and the rescan notice that follows it (as notify 9 sends for
/// a malformed record) leave the watch ended: the second report keeps
/// the first one's mark.
#[test]
fn a_watch_once_ended_stays_ended_through_later_reports() {
    let trouble = Trouble::default();
    trouble.report(Report::Fine, String::new());
    assert_eq!(trouble.word(), 0);
    trouble.report(Report::Ended, "error".into());
    trouble.report(Report::Missed, "rescan".into());
    assert_eq!(trouble.word(), ENDED | 2);
    assert_eq!(trouble.reason(), "rescan");
}

#[test]
fn a_root_watched_again_keeps_its_condition_until_walked_while_watched() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    let targets = vec![root.clone()];
    let shared = new_shared();
    let (mut watches, _events) = WatchSet::new(temp.0.join("data"));
    let now = watches.now();

    // A folder that does not exist cannot be watched.
    assert_eq!(watches.sync(&targets, &shared), targets);
    assert_eq!(codes(&shared), [code::WATCH_UNAVAILABLE]);
    assert!(watches.due(now).is_empty());

    // Watched now, but what changed meanwhile is still unseen.
    std::fs::create_dir(&root).unwrap();
    assert!(watches.sync(&targets, &shared).is_empty());
    assert_eq!(codes(&shared), [code::WATCH_UNAVAILABLE]);
    assert_eq!(watches.due(now), targets);
    assert!(watches.is_watched(&root));

    // A walk with the watch armed throughout settles it.
    let walk = walked(&mut watches, &targets, &shared);
    assert!(watches.sync_after(&targets, walk, &shared).is_empty());
    assert!(codes(&shared).is_empty());
    assert!(watches.due(now).is_empty());

    // A root no longer to be watched (a journal follows it now) is
    // forgotten, condition and all.
    let other = vec![temp.0.join("other")];
    assert_eq!(watches.sync(&other, &shared), other);
    assert!(!watches.is_watched(&root));
    watches.sync(&[], &shared);
    assert!(codes(&shared).is_empty());
    std::fs::create_dir(&other[0]).unwrap();
    assert!(watches.sync(&other, &shared).is_empty());
    assert!(watches.due(now).is_empty());
    assert!(codes(&shared).is_empty());
}

/// What a watch reports names it, and once the root is watched anew
/// (its drive came back) what the old watch reported is not current.
#[test]
fn signals_name_their_watch_and_a_new_watch_of_the_root_outdates_them() {
    let temp = TempDir::new();
    let (first, second) = (temp.0.join("a"), temp.0.join("b"));
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    let shared = new_shared();
    let (mut watches, events) = WatchSet::new(temp.0.join("data"));
    let both = vec![first.clone(), second.clone()];
    assert!(watches.sync(&both, &shared).is_empty());

    std::fs::write(second.join("new.txt"), "x").unwrap();
    let tag = next_paths(&events, "new.txt");
    assert!(path_eq(&tag.root, &second));
    assert!(watches.current(&tag));

    watches.rearm(&second);
    assert!(!watches.current(&tag));
    assert!(watches.sync(&both, &shared).is_empty());
    assert!(!watches.current(&tag), "the new watch has another tag");
    assert!(watches.is_watched(&second));
}

/// A watch that ends while nothing walks its root (the scan of another
/// root, or a drive that left, syncs the watches) is replaced, and what
/// it reported stays with the root: it says so and is due at once. What
/// the ended watch reports later is not taken in.
#[test]
fn a_watch_replaced_by_a_sync_leaves_its_loss_with_its_root() {
    let temp = TempDir::new();
    let (a, b) = (temp.0.join("a"), temp.0.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let shared = new_shared();
    let (mut watches, _events) = WatchSet::new(temp.0.join("data"));
    let both = vec![a.clone(), b.clone()];
    watches.sync(&both, &shared);
    let walk = walked(&mut watches, &both, &shared);
    watches.sync_after(&both, walk, &shared);
    assert!(codes(&shared).is_empty());
    let old = watches.roots[1].watch.as_ref().unwrap();
    let (old_tag, old_trouble) = (old.tag.clone(), Arc::clone(&old.trouble));

    watches.disturb(&b, true);
    // A walk of `a` alone, as a scan of another unit.
    let walk = walked(&mut watches, std::slice::from_ref(&a), &shared);
    assert!(watches.sync_after(&both, walk, &shared).is_empty());
    assert!(!watches.current(&old_tag), "replaced");
    assert!(watches.is_watched(&b));
    assert_eq!(codes(&shared), [code::WATCH_EVENTS_LOST]);
    assert_eq!(watches.due(watches.now()), std::slice::from_ref(&b));

    // The old watch is gone; what it reports now changes nothing.
    old_trouble.report(Report::Missed, "late".into());
    assert!(watches.absorb(&shared).is_empty());
}

/// A walk settles a root only if the watch it began with is its watch
/// still and reported nothing from before the walk until after it: not
/// when it ended between the sync before the walk and the walk's
/// snapshot, nor when it lost changes during the walk.
#[test]
fn a_walk_settles_only_with_one_watch_untroubled_from_before_it_to_after() {
    for when in [Stage::Synced, Stage::Walking] {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let targets = vec![root.clone()];
        let shared = new_shared();
        let (mut watches, _events) = WatchSet::new(temp.0.join("data"));
        watches.sync(&targets, &shared);
        let armed = Arc::new(Mutex::new(false));
        let arm = Arc::clone(&armed);
        watches.hook_with(move |stage, watches, _| {
            if stage == when && std::mem::take(&mut *arm.lock().unwrap()) {
                watches.disturb(&watches.roots[0].path, when == Stage::Synced);
            }
        });
        *armed.lock().unwrap() = true;
        // The sync before the walk, then the walk.
        watches.sync(&targets, &shared);
        let walk = watches.begin_walk(&targets, &shared);
        let disturbed = walk.disturbed();
        assert_eq!(disturbed.len(), 1, "{when:?}");
        assert_eq!(disturbed[0].1.code, code::WATCH_EVENTS_LOST);
        watches.sync_after(&targets, walk, &shared);
        assert_eq!(codes(&shared), [code::WATCH_EVENTS_LOST], "{when:?}");
        // Its first loss: walked again at once.
        assert_eq!(watches.due(watches.now()), targets, "{when:?}");
    }
}

/// A root watchable again after it could not be watched is due; if its
/// new watch ends before it is walked, it stays due, and one clean walk
/// under the next watch settles it.
#[test]
fn a_root_due_when_its_new_watch_ends_stays_due() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let targets = vec![root.clone()];
    let shared = new_shared();
    let (mut watches, _events) = WatchSet::new(temp.0.join("data"));
    let mut asked = 0;
    watches.refuse_with(move |_| {
        asked += 1;
        asked == 1
    });
    assert_eq!(watches.sync(&targets, &shared), targets);
    assert!(watches.sync(&targets, &shared).is_empty());
    assert_eq!(watches.due(watches.now()), targets);

    watches.disturb(&root, true);
    assert_eq!(watches.absorb(&shared).len(), 1);
    assert!(!watches.is_watched(&root));
    assert_eq!(watches.due(watches.now()), targets, "still due");

    watches.sync(&targets, &shared);
    let walk = walked(&mut watches, &targets, &shared);
    watches.sync_after(&targets, walk, &shared);
    assert!(codes(&shared).is_empty());
    assert!(watches.due(watches.now()).is_empty());
}

/// A walk that was to settle a root and did not leaves it waiting
/// `RECOVERY_RETRY`, condition kept; a watch that ends meanwhile and is
/// replaced does not cut the wait short, but a root watchable again
/// after it could not be watched is walked at once (issue #93).
#[test]
fn a_failed_recovery_waits_unless_the_root_becomes_watchable_again() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let targets = vec![root.clone()];
    let shared = new_shared();
    let (mut watches, _events) = WatchSet::new(temp.0.join("data"));
    watches.sync(&targets, &shared);
    watches.disturb(&root, false);
    watches.absorb(&shared);
    assert_eq!(watches.due(watches.now()), targets);

    // The recovery walk is disturbed too.
    let walk = watches.begin_walk(&targets, &shared);
    watches.disturb(&root, false);
    walk.disturbed();
    watches.sync_after(&targets, walk, &shared);
    assert!(watches.due(watches.now()).is_empty());
    assert_eq!(codes(&shared), [code::WATCH_EVENTS_LOST]);

    // Its next watch ends and is replaced: still waiting.
    watches.disturb(&root, true);
    watches.absorb(&shared);
    assert!(!watches.is_watched(&root));
    watches.sync(&targets, &shared);
    assert!(watches.is_watched(&root));
    assert!(watches.due(watches.now()).is_empty());
    assert!(watches.due(watches.now() + RECOVERY_RETRY) == targets);

    // It cannot be watched for a while, then can: walked at once.
    let refusing = Arc::new(Mutex::new(false));
    let refuse = Arc::clone(&refusing);
    watches.refuse_with(move |_| *refuse.lock().unwrap());
    watches.disturb(&root, true);
    watches.absorb(&shared);
    *refusing.lock().unwrap() = true;
    assert_eq!(watches.sync(&targets, &shared), targets);
    assert_eq!(codes(&shared), [code::WATCH_UNAVAILABLE]);
    assert!(watches.due(watches.now()).is_empty());
    *refusing.lock().unwrap() = false;
    assert!(watches.sync(&targets, &shared).is_empty());
    assert_eq!(watches.due(watches.now()), targets);
    let walk = walked(&mut watches, &targets, &shared);
    watches.sync_after(&targets, walk, &shared);
    assert!(codes(&shared).is_empty());
    assert!(watches.due(watches.now()).is_empty());
}

/// A watched folder removed ends its watch; it cannot be watched while
/// it is gone, and once made again it is watched anew, unsettled until
/// walked, and its new watch reports what changes in it.
#[test]
fn a_watched_folder_removed_ends_its_watch_and_is_watched_once_back() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let targets = vec![root.clone()];
    let shared = new_shared();
    let (mut watches, events) = WatchSet::new(temp.0.join("data"));
    watches.sync(&targets, &shared);
    let walk = walked(&mut watches, &targets, &shared);
    watches.sync_after(&targets, walk, &shared);
    let old = watches.roots[0].watch.as_ref().unwrap().tag.clone();

    std::fs::remove_dir_all(&root).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while watches
        .trouble_word(&root)
        .is_some_and(|word| word & ENDED == 0)
    {
        assert!(Instant::now() < deadline, "the removal was not reported");
        std::thread::sleep(Duration::from_millis(20));
    }
    let troubled = watches.absorb(&shared);
    assert_eq!(troubled.len(), 1);
    assert!(!watches.is_watched(&root));
    assert_eq!(codes(&shared), [code::WATCH_EVENTS_LOST]);
    // Walked once, unwatched, though no watch is left.
    assert_eq!(watches.due(watches.now()), targets);

    assert_eq!(watches.sync(&targets, &shared), targets);
    assert_eq!(codes(&shared), [code::WATCH_UNAVAILABLE]);
    let walk = walked(&mut watches, &targets, &shared);
    assert_eq!(watches.sync_after(&targets, walk, &shared), targets);
    assert!(
        watches.due(watches.now()).is_empty(),
        "the attempt is spent"
    );

    std::fs::create_dir_all(&root).unwrap();
    assert!(watches.sync(&targets, &shared).is_empty());
    assert_eq!(watches.due(watches.now()), targets);
    std::fs::write(root.join("after.txt"), "x").unwrap();
    let tag = next_paths(&events, "after.txt");
    assert!(watches.current(&tag));
    assert_ne!(tag, old);
}

/// Changes beyond what the watch's buffer holds while its thread is
/// busy are lost, and the watch says so (issue #99): notify 8 did not.
/// The callback is held while the files are made, so that Windows has
/// to keep them.
#[test]
fn an_overflowing_watch_reports_lost_changes() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let targets = vec![root.clone()];
    let shared = new_shared();
    let (mut watches, _events) = WatchSet::new(temp.0.join("data"));
    let gate = watches.gate();
    struct Open(Arc<Gate>);
    impl Drop for Open {
        fn drop(&mut self) {
            self.0.open();
        }
    }
    let open = Open(gate);
    watches.sync(&targets, &shared);
    // Far more than 64 KiB of records: each takes 12 bytes and its name.
    for file in 0..5000 {
        let name = format!("a-file-name-long-enough-to-fill-the-buffer-{file:05}.txt");
        std::fs::write(root.join(name), "").unwrap();
    }
    drop(open);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(word) = watches.trouble_word(&root) {
            if word != 0 {
                assert_eq!(
                    word & ENDED,
                    0,
                    "{}",
                    watches.roots[0].watch.as_ref().unwrap().trouble.reason()
                );
                break;
            }
        }
        assert!(Instant::now() < deadline, "no lost changes were reported");
        std::thread::sleep(Duration::from_millis(20));
    }
    watches.absorb(&shared);
    assert_eq!(codes(&shared), [code::WATCH_EVENTS_LOST]);
    assert!(
        watches.is_watched(&root),
        "an overflow does not end the watch"
    );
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
    use std::sync::atomic::AtomicUsize;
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
                let shared = new_shared();
                // Signals are not read: none is kept.
                let (mut watches, events) = WatchSet::new(base.join("data"));
                drop(events);
                let mut round = 0;
                while Instant::now() < until {
                    let folder = base.join(format!("w{worker}-{round}"));
                    std::fs::create_dir_all(&folder).unwrap();
                    let only = [folder.clone()];
                    assert!(watches.sync(&only, &shared).is_empty());
                    // Reads that complete, so that one may be queued
                    // when the watch is dropped.
                    for file in 0..20 {
                        std::fs::write(folder.join(format!("{file}.txt")), "x").unwrap();
                    }
                    watches.sync(&[], &shared);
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

/// A root whose drive is about to be removed (issue #104) has its watch
/// and its guard's handle closed before the callback returns; it is
/// neither watched again nor said to be unwatchable, nor due, while its
/// drive is leaving, and says it lost changes. Once the removal has
/// failed and its guard is renewed, it is watched again and walked once.
#[test]
fn a_root_whose_drive_is_being_removed_is_released_and_left_alone() {
    use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
        CM_NOTIFY_ACTION_DEVICEQUERYREMOVE, CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED,
    };
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let targets = vec![root.clone()];
    let shared = new_shared();
    let (mut watches, events) = WatchSet::new(temp.0.join("data"));
    watches.sync(&targets, &shared);
    let walk = walked(&mut watches, &targets, &shared);
    watches.sync_after(&targets, walk, &shared);
    assert!(watches.is_watched(&root) && codes(&shared).is_empty());
    assert!(open_alone_once(&root).is_err(), "watched and guarded");

    watches.notify_removal(&root, CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
    open_alone(&root).expect("released before the callback returned");
    let epoch = events
        .try_iter()
        .find_map(|signal| match signal {
            WatchSignal::Removal(_, epoch) => Some(epoch),
            _ => None,
        })
        .expect("the removal is signalled");
    assert_eq!(watches.removal(&root, epoch), Some(Phase::Leaving));
    assert_eq!(watches.removal(&root, epoch + 1), None, "another guard's");
    assert!(watches.leaving(&targets));
    watches.absorb(&shared);
    assert_eq!(codes(&shared), [code::WATCH_EVENTS_LOST]);
    assert!(watches.sync(&targets, &shared).is_empty());
    assert!(!watches.is_watched(&root));
    open_alone(&root).expect("not watched again");
    assert_eq!(codes(&shared), [code::WATCH_EVENTS_LOST]);
    assert!(watches.due(watches.now()).is_empty());

    watches.notify_removal(&root, CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED);
    assert!(watches.stayed(&targets));
    watches.renew(&targets, &shared);
    assert!(!watches.leaving(&targets));
    assert!(watches.sync(&targets, &shared).is_empty());
    assert!(watches.is_watched(&root));
    assert_eq!(watches.due(watches.now()), targets);
    let walk = walked(&mut watches, &targets, &shared);
    watches.sync_after(&targets, walk, &shared);
    assert!(codes(&shared).is_empty());
}

/// A root dropped from the targets while its watch cannot close yet
/// (notify's thread is held in an event), then wanted again, is not
/// guarded nor watched until that close is done (issue #104): it says
/// so meanwhile, and once the close is done it is ready to be armed,
/// due at once.
#[test]
fn a_root_watched_again_waits_for_its_last_watch_to_close() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let targets = vec![root.clone()];
    let shared = new_shared();
    let (mut watches, events) = WatchSet::new(temp.0.join("data"));
    let gate = watches.gate();
    watches.sync(&targets, &shared);
    let walk = walked(&mut watches, &targets, &shared);
    watches.sync_after(&targets, walk, &shared);
    // An event the watch's thread is held in: its close waits for it.
    std::fs::write(root.join("held.txt"), "x").unwrap();
    std::thread::sleep(Duration::from_millis(200));

    watches.sync(&[], &shared);
    assert_eq!(watches.retiring.len(), 1);
    assert_eq!(watches.sync(&targets, &shared), targets);
    assert!(watches.retiring.is_empty(), "its cell was taken back");
    assert!(!watches.is_watched(&root));
    assert!(watches.roots[0].guard.is_none(), "nor guarded");
    assert_eq!(codes(&shared), [code::WATCH_UNAVAILABLE]);
    assert!(!watches.ready_deferred());
    // Not waited for again.
    let started = Instant::now();
    watches.sync(&targets, &shared);
    assert!(started.elapsed() < CLOSE_GRACE);

    gate.open();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !watches.ready_deferred() {
        assert!(Instant::now() < deadline, "the close never ended");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(events
        .try_iter()
        .any(|signal| matches!(signal, WatchSignal::Idle)));
    assert!(watches.sync(&targets, &shared).is_empty());
    assert!(watches.is_watched(&root) && watches.roots[0].guard.is_some());
    assert!(!watches.ready_deferred());
    assert_eq!(watches.due(watches.now()), targets);
}

/// Wait until a sync can arm the deferred roots.
fn until_ready(watches: &WatchSet) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !watches.ready_deferred() {
        assert!(Instant::now() < deadline, "the close never ended");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A root whose arm waited for a close and then fails for real is
/// refused like any other: no longer ready to be armed, so it is not
/// tried again on every pass of the scanner.
#[test]
fn a_deferred_root_that_then_cannot_be_watched_is_no_longer_deferred() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let targets = vec![root.clone()];
    let shared = new_shared();
    let (mut watches, _events) = WatchSet::new(temp.0.join("data"));
    let gate = watches.gate();
    watches.sync(&targets, &shared);
    std::fs::write(root.join("held.txt"), "x").unwrap();
    std::thread::sleep(Duration::from_millis(200));
    watches.rearm(&root);
    assert_eq!(watches.sync(&targets, &shared), targets);
    assert!(watches.roots[0].deferred);

    gate.open();
    until_ready(&watches);
    watches.refuse_with(|_| true);
    assert_eq!(watches.sync(&targets, &shared), targets);
    assert!(!watches.ready_deferred());
    assert_eq!(codes(&shared), [code::WATCH_UNAVAILABLE]);
}

/// A root whose watch ended, and cannot close yet, is walked once (its
/// unit's scan was asked for), and then is not due again while its
/// arm waits: once the close is done and it is armed, it is due, once.
#[test]
fn a_root_waiting_for_a_close_is_not_due_again_until_armed() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let targets = vec![root.clone()];
    let shared = new_shared();
    let (mut watches, _events) = WatchSet::new(temp.0.join("data"));
    let gate = watches.gate();
    watches.sync(&targets, &shared);
    let walk = walked(&mut watches, &targets, &shared);
    watches.sync_after(&targets, walk, &shared);
    std::fs::write(root.join("held.txt"), "x").unwrap();
    std::thread::sleep(Duration::from_millis(200));
    watches.disturb(&root, true);
    watches.absorb(&shared);
    assert_eq!(watches.due(watches.now()), targets, "asked for once");

    // That scan: its watch cannot be armed before the close is done.
    watches.sync(&targets, &shared);
    let walk = walked(&mut watches, &targets, &shared);
    watches.sync_after(&targets, walk, &shared);
    assert!(watches.roots[0].deferred);
    assert!(watches.due(watches.now()).is_empty(), "not walked again");

    gate.open();
    until_ready(&watches);
    assert!(watches.sync(&targets, &shared).is_empty());
    assert_eq!(watches.due(watches.now()), targets, "walked once armed");
    let walk = walked(&mut watches, &targets, &shared);
    watches.sync_after(&targets, walk, &shared);
    assert!(watches.due(watches.now()).is_empty());
    assert!(codes(&shared).is_empty());
}

/// A recovery walk whose watch ended during it earns its wait
/// (`RECOVERY_RETRY`), even if that watch takes long to close and the
/// next one is armed only once it is: the wait is kept.
#[test]
fn a_slow_close_keeps_the_wait_a_failed_recovery_earned() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let targets = vec![root.clone()];
    let shared = new_shared();
    let (mut watches, _events) = WatchSet::new(temp.0.join("data"));
    let gate = watches.gate();
    watches.sync(&targets, &shared);
    watches.disturb(&root, false);
    watches.absorb(&shared);
    assert_eq!(watches.due(watches.now()), targets);
    // An event its thread is held in, so that its close waits.
    std::fs::write(root.join("held.txt"), "x").unwrap();
    std::thread::sleep(Duration::from_millis(200));

    // The recovery walk, during which the watch ends.
    let walk = watches.begin_walk(&targets, &shared);
    watches.disturb(&root, true);
    walk.disturbed();
    watches.sync_after(&targets, walk, &shared);
    assert!(watches.roots[0].deferred, "its close is slow");

    gate.open();
    until_ready(&watches);
    assert!(watches.sync(&targets, &shared).is_empty());
    assert!(watches.is_watched(&root));
    assert!(watches.due(watches.now()).is_empty(), "the wait is kept");
    assert_eq!(watches.due(watches.now() + RECOVERY_RETRY), targets);
}

/// A watch opened while its root's drive began to be removed is closed
/// at once, off the syncing thread, which goes on to the other roots;
/// the root is neither watched nor said to be unwatchable.
#[test]
fn a_watch_opened_as_its_drive_leaves_is_closed_and_the_sync_goes_on() {
    let temp = TempDir::new();
    let (leaving, other) = (temp.0.join("leaving"), temp.0.join("other"));
    std::fs::create_dir_all(&leaving).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let targets = vec![leaving.clone(), other.clone()];
    let shared = new_shared();
    let (mut watches, _events) = WatchSet::new(temp.0.join("data"));
    let marked = leaving.clone();
    watches.arm_hook_with(move |root, cell| {
        if path_eq(root, &marked) {
            cell.mark_leaving();
        }
    });
    assert!(watches.sync(&targets, &shared).is_empty());
    assert!(!watches.is_watched(&leaving));
    assert!(watches.is_watched(&other));
    assert!(codes(&shared).is_empty());
    assert!(watches.roots[0]
        .cell
        .wait_idle(Instant::now() + Duration::from_secs(10)));
    open_alone(&leaving).expect("the late watch was closed");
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
