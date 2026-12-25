use super::*;
#[cfg(windows)]
use crate::platform::{open_alone, open_alone_once};
use crate::state::State;
use crate::test_support::{name_that_is_not_unicode, TempDir};
use crate::volume::VolumeTree;
use compass_windows::UsnCursor;
use std::sync::RwLock;

fn new_shared() -> SharedState {
    Arc::new(RwLock::new(State::new(Vec::new())))
}

fn codes(shared: &SharedState) -> Vec<String> {
    let status = shared.read().unwrap().status();
    status.conditions.into_iter().map(|c| c.code).collect()
}

fn walked(watches: &mut WatchSet, roots: &[PathBuf], shared: &SharedState) -> Walk {
    let walk = watches.begin_walk(roots, shared);
    walk.disturbed();
    walk
}

fn next_paths(events: &mpsc::Receiver<WatchSignal>, name: &str) -> Tag {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match events
            .recv_timeout(left)
            .expect("the watch reported nothing")
        {
            WatchSignal::Changes(tag, changed)
                if changed.paths.iter().any(|path| path.ends_with(name)) =>
            {
                return tag
            }
            _ => {}
        }
    }
}

#[test]
fn changes_in_the_data_directory_are_not_reported() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    let data = root.join(name_that_is_not_unicode());
    std::fs::create_dir_all(&data).unwrap();
    let (mut watches, events) = WatchSet::new(data.clone(), WatchLimits::default());
    watches.sync(std::slice::from_ref(&root), &new_shared());

    std::fs::write(data.join("index.db"), "x").unwrap();
    std::fs::write(root.join("last.txt"), "x").unwrap();
    let mut seen = Vec::new();
    while !seen.contains(&root.join("last.txt")) {
        if let WatchSignal::Changes(_, changed) =
            events.recv_timeout(Duration::from_secs(10)).unwrap()
        {
            seen.extend(changed.paths);
            seen.extend(changed.folders);
        }
    }
    let data = native::text_path(&data);
    assert!(
        !seen.iter().any(|path| path_is_under(path, &data)),
        "{seen:?}"
    );
}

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
    let (mut watches, _events) = WatchSet::new(temp.0.join("data"), WatchLimits::default());
    let now = watches.now();

    assert_eq!(watches.sync(&targets, &shared), targets);
    assert_eq!(codes(&shared), [code::WATCH_UNAVAILABLE]);
    assert!(watches.due(now).is_empty());

    std::fs::create_dir(&root).unwrap();
    assert!(watches.sync(&targets, &shared).is_empty());
    assert_eq!(codes(&shared), [code::WATCH_UNAVAILABLE]);
    assert_eq!(watches.due(now), targets);
    assert!(watches.is_watched(&root));

    let walk = walked(&mut watches, &targets, &shared);
    assert!(watches.sync_after(&targets, walk, &shared).is_empty());
    assert!(codes(&shared).is_empty());
    assert!(watches.due(now).is_empty());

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

#[test]
fn signals_name_their_watch_and_a_new_watch_of_the_root_outdates_them() {
    let temp = TempDir::new();
    let (first, second) = (temp.0.join("a"), temp.0.join("b"));
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    let shared = new_shared();
    let (mut watches, events) = WatchSet::new(temp.0.join("data"), WatchLimits::default());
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

#[test]
fn a_watch_replaced_by_a_sync_leaves_its_loss_with_its_root() {
    let temp = TempDir::new();
    let (a, b) = (temp.0.join("a"), temp.0.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let shared = new_shared();
    let (mut watches, _events) = WatchSet::new(temp.0.join("data"), WatchLimits::default());
    let both = vec![a.clone(), b.clone()];
    watches.sync(&both, &shared);
    let walk = walked(&mut watches, &both, &shared);
    watches.sync_after(&both, walk, &shared);
    assert!(codes(&shared).is_empty());
    let old = watches.roots[1].watch.as_ref().unwrap();
    let (old_tag, old_trouble) = (old.tag.clone(), Arc::clone(&old.trouble));

    watches.disturb(&b, true);
    let walk = walked(&mut watches, std::slice::from_ref(&a), &shared);
    assert!(watches.sync_after(&both, walk, &shared).is_empty());
    assert!(!watches.current(&old_tag), "replaced");
    assert!(watches.is_watched(&b));
    assert_eq!(codes(&shared), [code::WATCH_EVENTS_LOST]);
    assert_eq!(watches.due(watches.now()), std::slice::from_ref(&b));

    old_trouble.report(Report::Missed, "late".into());
    assert!(watches.absorb(&shared).is_empty());
}

#[test]
fn a_walk_settles_only_with_one_watch_untroubled_from_before_it_to_after() {
    for when in [Stage::Synced, Stage::Walking] {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let targets = vec![root.clone()];
        let shared = new_shared();
        let (mut watches, _events) = WatchSet::new(temp.0.join("data"), WatchLimits::default());
        watches.sync(&targets, &shared);
        let armed = Arc::new(Mutex::new(false));
        let arm = Arc::clone(&armed);
        watches.hook_with(move |stage, watches, _| {
            if stage == when && std::mem::take(&mut *arm.lock().unwrap()) {
                watches.disturb(&watches.roots[0].path, when == Stage::Synced);
            }
        });
        *armed.lock().unwrap() = true;
        watches.sync(&targets, &shared);
        let walk = watches.begin_walk(&targets, &shared);
        let disturbed = walk.disturbed();
        assert_eq!(disturbed.len(), 1, "{when:?}");
        assert_eq!(disturbed[0].1.code, code::WATCH_EVENTS_LOST);
        watches.sync_after(&targets, walk, &shared);
        assert_eq!(codes(&shared), [code::WATCH_EVENTS_LOST], "{when:?}");
        assert_eq!(watches.due(watches.now()), targets, "{when:?}");
    }
}

#[test]
fn a_root_due_when_its_new_watch_ends_stays_due() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let targets = vec![root.clone()];
    let shared = new_shared();
    let (mut watches, _events) = WatchSet::new(temp.0.join("data"), WatchLimits::default());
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

#[test]
fn a_failed_recovery_waits_unless_the_root_becomes_watchable_again() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let targets = vec![root.clone()];
    let shared = new_shared();
    let (mut watches, _events) = WatchSet::new(temp.0.join("data"), WatchLimits::default());
    watches.sync(&targets, &shared);
    watches.disturb(&root, false);
    watches.absorb(&shared);
    assert_eq!(watches.due(watches.now()), targets);

    let walk = watches.begin_walk(&targets, &shared);
    watches.disturb(&root, false);
    walk.disturbed();
    watches.sync_after(&targets, walk, &shared);
    assert!(watches.due(watches.now()).is_empty());
    assert_eq!(codes(&shared), [code::WATCH_EVENTS_LOST]);

    watches.disturb(&root, true);
    watches.absorb(&shared);
    assert!(!watches.is_watched(&root));
    watches.sync(&targets, &shared);
    assert!(watches.is_watched(&root));
    assert!(watches.due(watches.now()).is_empty());
    assert!(watches.due(watches.now() + RECOVERY_RETRY) == targets);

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

#[test]
fn a_watched_folder_removed_ends_its_watch_and_is_watched_once_back() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let targets = vec![root.clone()];
    let shared = new_shared();
    let (mut watches, events) = WatchSet::new(temp.0.join("data"), WatchLimits::default());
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

#[cfg(windows)]
fn overflow(root: &Path) {
    for file in 0..5000 {
        let name = format!("a-file-name-long-enough-to-fill-the-buffer-{file:05}.txt");
        std::fs::write(root.join(name), "").unwrap();
    }
}

#[cfg(not(windows))]
fn overflow(root: &Path) {
    let queue = std::fs::read_to_string("/proc/sys/fs/inotify/max_queued_events").unwrap();
    let file = root.join("file.txt");
    for _ in 0..queue.trim().parse().unwrap() {
        std::fs::write(&file, "").unwrap();
        std::fs::remove_file(&file).unwrap();
    }
}

struct Open(Arc<Gate>);

impl Drop for Open {
    fn drop(&mut self) {
        self.0.open();
    }
}

#[cfg(windows)]
#[test]
fn an_overflowing_watch_reports_lost_changes() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let targets = vec![root.clone()];
    let shared = new_shared();
    let (mut watches, _events) = WatchSet::new(temp.0.join("data"), WatchLimits::default());
    let open = Open(watches.gate());
    watches.sync(&targets, &shared);
    overflow(&root);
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

#[cfg(not(windows))]
#[test]
fn a_root_that_cannot_be_watched_says_the_system_s_reason() {
    use std::os::unix::fs::PermissionsExt;
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o100)).unwrap();
    if std::fs::read_dir(&root).is_ok() {
        eprintln!("this account may read every folder");
        return;
    }
    let shared = new_shared();
    let (mut watches, _events) = WatchSet::new(temp.0.join("data"), WatchLimits::default());
    let failed = watches.sync(std::slice::from_ref(&root), &shared);
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(failed, [root]);
    let refused = shared.read().unwrap().status().conditions.remove(0);
    assert_eq!(refused.code, code::WATCH_UNAVAILABLE);
    assert!(
        refused.message.contains("Permission denied"),
        "{}",
        refused.message
    );
}

#[cfg(not(windows))]
#[test]
fn a_watch_that_loses_changes_ends_and_the_next_one_follows_a_folder_made_meanwhile() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let targets = vec![root.clone()];
    let shared = new_shared();
    let (mut watches, events) = WatchSet::new(temp.0.join("data"), WatchLimits::default());
    let open = Open(watches.gate());
    watches.sync(&targets, &shared);
    overflow(&root);
    std::fs::create_dir(root.join("late")).unwrap();
    drop(open);
    let deadline = Instant::now() + Duration::from_secs(20);
    while watches.trouble_word(&root) == Some(0) {
        assert!(Instant::now() < deadline, "no lost changes were reported");
        std::thread::sleep(Duration::from_millis(20));
    }
    watches.absorb(&shared);
    assert_eq!(codes(&shared), [code::WATCH_EVENTS_LOST]);
    assert!(!watches.is_watched(&root));
    assert_eq!(watches.due(watches.now()), targets);

    assert!(watches.sync(&targets, &shared).is_empty());
    std::fs::write(root.join("late").join("after.txt"), "").unwrap();
    assert!(watches.current(&next_paths(&events, "after.txt")));
}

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
                let (mut watches, events) =
                    WatchSet::new(base.join("data"), WatchLimits::default());
                drop(events);
                let mut round = 0;
                while Instant::now() < until {
                    let folder = base.join(format!("w{worker}-{round}"));
                    std::fs::create_dir_all(&folder).unwrap();
                    let only = [folder.clone()];
                    assert!(watches.sync(&only, &shared).is_empty());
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

#[cfg(windows)]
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
    let (mut watches, events) = WatchSet::new(temp.0.join("data"), WatchLimits::default());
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

#[test]
fn a_root_watched_again_waits_for_its_last_watch_to_close() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let targets = vec![root.clone()];
    let shared = new_shared();
    let (mut watches, events) = WatchSet::new(temp.0.join("data"), WatchLimits::default());
    let gate = watches.gate();
    watches.sync(&targets, &shared);
    let walk = walked(&mut watches, &targets, &shared);
    watches.sync_after(&targets, walk, &shared);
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

fn until_ready(watches: &WatchSet) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !watches.ready_deferred() {
        assert!(Instant::now() < deadline, "the close never ended");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_deferred_root_that_then_cannot_be_watched_is_no_longer_deferred() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let targets = vec![root.clone()];
    let shared = new_shared();
    let (mut watches, _events) = WatchSet::new(temp.0.join("data"), WatchLimits::default());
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

#[test]
fn a_root_waiting_for_a_close_is_not_due_again_until_armed() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let targets = vec![root.clone()];
    let shared = new_shared();
    let (mut watches, _events) = WatchSet::new(temp.0.join("data"), WatchLimits::default());
    let gate = watches.gate();
    watches.sync(&targets, &shared);
    let walk = walked(&mut watches, &targets, &shared);
    watches.sync_after(&targets, walk, &shared);
    std::fs::write(root.join("held.txt"), "x").unwrap();
    std::thread::sleep(Duration::from_millis(200));
    watches.disturb(&root, true);
    watches.absorb(&shared);
    assert_eq!(watches.due(watches.now()), targets, "asked for once");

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

#[test]
fn a_slow_close_keeps_the_wait_a_failed_recovery_earned() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let targets = vec![root.clone()];
    let shared = new_shared();
    let (mut watches, _events) = WatchSet::new(temp.0.join("data"), WatchLimits::default());
    let gate = watches.gate();
    watches.sync(&targets, &shared);
    watches.disturb(&root, false);
    watches.absorb(&shared);
    assert_eq!(watches.due(watches.now()), targets);
    std::fs::write(root.join("held.txt"), "x").unwrap();
    std::thread::sleep(Duration::from_millis(200));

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

#[test]
fn a_watch_opened_as_its_drive_leaves_is_closed_and_the_sync_goes_on() {
    let temp = TempDir::new();
    let (leaving, other) = (temp.0.join("leaving"), temp.0.join("other"));
    std::fs::create_dir_all(&leaving).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let targets = vec![leaving.clone(), other.clone()];
    let shared = new_shared();
    let (mut watches, _events) = WatchSet::new(temp.0.join("data"), WatchLimits::default());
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
    #[cfg(windows)]
    open_alone(&leaving).expect("the late watch was closed");
}

#[test]
fn watch_targets_skip_the_units_a_journal_follows_and_not_the_links_on_them() {
    let journals = vec![VolumeJournal::new(
        PathBuf::from("/mnt/c"),
        UsnCursor {
            journal_id: 0,
            next_usn: 0,
        },
        VolumeTree::new(PathBuf::from("/mnt/c"), 5),
    )];
    let unit = |volume: &str, root: &str| Unit {
        key: identity(Path::new(volume)),
        volume: PathBuf::from(volume),
        roots: vec![PathBuf::from(root)],
    };
    let units = [
        unit("/mnt/c", "/mnt/c/Users"),
        unit("/mnt/c/mnt", "/mnt/c/mnt"),
        unit("/mnt/d", "/mnt/d/data"),
    ];
    let roots = ["/mnt/c/Users", "/mnt/c/mnt", "/mnt/d/data"].map(PathBuf::from);
    assert_eq!(watch_targets(&units, &journals, true), roots[1..]);
    assert_eq!(watch_targets(&units, &journals, false), roots);
    assert_eq!(watch_targets(&units, &[], true), roots);
}

fn watched_and_walked(watches: &mut WatchSet, targets: &[PathBuf], shared: &SharedState) -> Tag {
    watches.sync(targets, shared);
    let walk = walked(watches, targets, shared);
    watches.sync_after(targets, walk, shared);
    watches.roots[0].watch.as_ref().unwrap().tag.clone()
}

#[test]
fn a_watched_folder_renamed_away_is_watched_again_where_its_name_leads() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let targets = vec![root.clone()];
    let shared = new_shared();
    let (mut watches, events) = WatchSet::new(temp.0.join("data"), WatchLimits::default());
    let old = watched_and_walked(&mut watches, &targets, &shared);
    let guard = watches.roots[0].cell.epoch();

    watches.verify();
    assert!(watches.absorb(&shared).is_empty(), "nothing moved");

    std::fs::rename(&root, temp.0.join("away")).unwrap();
    std::fs::create_dir(&root).unwrap();
    watches.verify();
    let troubled = watches.absorb(&shared);
    assert_eq!(troubled.len(), 1);
    assert!(
        troubled[0].1.contains("renamed or moved"),
        "{}",
        troubled[0].1
    );
    assert!(!watches.is_watched(&root));
    assert_eq!(codes(&shared), [code::WATCH_EVENTS_LOST]);
    assert_eq!(watches.due(watches.now()), targets);

    assert!(watches.sync(&targets, &shared).is_empty());
    assert_eq!(
        watches.roots[0].cell.epoch(),
        guard,
        "the same guard stands"
    );
    let walk = walked(&mut watches, &targets, &shared);
    watches.sync_after(&targets, walk, &shared);
    assert!(codes(&shared).is_empty());
    std::fs::write(root.join("after.txt"), "x").unwrap();
    let tag = next_paths(&events, "after.txt");
    assert!(watches.current(&tag));
    assert_ne!(tag, old);
    watches.verify();
    assert!(
        watches.absorb(&shared).is_empty(),
        "the new watch is where it was"
    );
}

#[test]
fn a_watched_folder_renamed_away_with_nothing_in_its_place_cannot_be_watched() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let targets = vec![root.clone()];
    let shared = new_shared();
    let (mut watches, _events) = WatchSet::new(temp.0.join("data"), WatchLimits::default());
    watched_and_walked(&mut watches, &targets, &shared);

    std::fs::rename(&root, temp.0.join("away")).unwrap();
    watches.verify();
    assert_eq!(watches.absorb(&shared).len(), 1);
    assert_eq!(watches.sync(&targets, &shared), targets);
    assert_eq!(codes(&shared), [code::WATCH_UNAVAILABLE]);
}
