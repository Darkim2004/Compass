use super::*;
use std::sync::mpsc;

/// An empty folder of this test's own, removed first if left over.
fn scratch(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join(format!(
        "compass-ui-watch-{name}-{}-{:?}",
        std::process::id(),
        thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

/// Its names, everything below it included.
fn names(folder: PathBuf) -> Watched {
    Watched {
        folder,
        subtree: true,
        writes: false,
    }
}

fn changed(watching: &mut Notifications, limit: Duration) -> bool {
    matches!(watching.wait(limit), Waited::Changed)
}

/// The event of slot `at`'s live read.
fn event(watching: &mut Notifications, at: usize) -> HANDLE {
    watching.slots[at]
        .live
        .as_mut()
        .expect("the folder is watched")
        .request()
        .event
}

/// Who the folder slot `at`'s live read watches is. (Handle values say
/// nothing: Windows reuses them.)
fn watches(watching: &mut Notifications, at: usize) -> Option<Identity> {
    watching.slots[at].live.as_mut()?.request().identity()
}

/// Who is under the name `folder` now.
fn there(folder: &Path) -> Option<Identity> {
    match named(folder) {
        Named::Folder(identity) => Some(identity),
        _ => None,
    }
}

/// A watcher of `folders`, once its watches are open, and the times of
/// its rebuilds.
fn watcher(folders: Vec<Watched>, timing: Timing) -> mpsc::Receiver<Instant> {
    let (sender, changes) = mpsc::channel();
    let (opened, open) = mpsc::channel();
    spawn(
        folders,
        timing,
        move || {
            let _ = sender.send(Instant::now());
        },
        move || {
            let _ = opened.send(());
            false
        },
    )
    .unwrap();
    open.recv_timeout(Duration::from_secs(10))
        .expect("the watches are open");
    changes
}

#[test]
fn a_change_is_kept_while_a_missing_folder_is_looked_for_again() {
    let root = scratch("kept");
    let watched = root.join("watched");
    std::fs::create_dir(&watched).unwrap();
    let folders = [names(watched.clone()), names(root.join("missing"))];
    let mut watching = Notifications::open(&folders);
    assert!(watching.incomplete());
    std::fs::write(watched.join("app.lnk"), b"x").unwrap();
    // Signalled, and not yet seen by a wait.
    let handle = event(&mut watching, 0);
    // SAFETY: a valid event of `watching`.
    assert_eq!(
        unsafe { WaitForSingleObject(handle, 10_000) },
        WAIT_OBJECT_0
    );
    watching.look_again(&folders);
    assert!(
        changed(&mut watching, Duration::ZERO),
        "the change survives the look"
    );
    drop(watching);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_folder_watched_late_is_a_change_and_is_then_watched() {
    let root = scratch("late");
    let early = root.join("early");
    let late = root.join("late");
    std::fs::create_dir(&early).unwrap();
    // Siblings: a change in `late` cannot wake the watch of `early`.
    let folders = [names(early), names(late.clone())];
    let mut watching = Notifications::open(&folders);
    assert!(watching.slots[1].live.is_none(), "not there yet");
    std::fs::create_dir(&late).unwrap();
    std::fs::write(late.join("app.lnk"), b"x").unwrap();
    watching.look_again(&folders);
    assert!(!watching.incomplete());
    // The shortcut came while the folder was not watched.
    assert!(
        changed(&mut watching, Duration::ZERO),
        "a change to catch up"
    );
    assert!(!changed(&mut watching, Duration::ZERO), "only one");
    std::fs::write(late.join("other.lnk"), b"x").unwrap();
    assert!(
        changed(&mut watching, Duration::from_secs(10)),
        "a change in it"
    );
    drop(watching);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_watched_folder_deleted_is_a_change_and_is_looked_for_again() {
    let root = scratch("deleted");
    let folder = root.join("Programs");
    std::fs::create_dir(&folder).unwrap();
    let folders = [names(folder.clone())];
    let mut watching = Notifications::open(&folders);
    std::fs::remove_dir(&folder).unwrap();
    assert!(changed(&mut watching, Duration::from_secs(10)));
    assert!(watching.incomplete(), "its watch is given up");
    // Nothing to wait on: the time passes all the same.
    let before = Instant::now();
    assert!(!changed(&mut watching, Duration::from_millis(100)));
    assert!(before.elapsed() >= Duration::from_millis(100));
    std::fs::create_dir(&folder).unwrap();
    watching.look_again(&folders);
    assert!(!watching.incomplete());
    assert!(changed(&mut watching, Duration::ZERO), "watched again");
    drop(watching);
    let _ = std::fs::remove_dir_all(&root);
}

/// A folder renamed away, left in place, and made anew under its name
/// is watched anew at the next check, and that is a change (issue
/// #117); a folder beside it keeps its watch and the change it holds.
#[test]
fn a_folder_replaced_under_its_name_is_watched_anew() {
    let root = scratch("replaced");
    let (programs, desktop) = (root.join("Programs"), root.join("Desktop"));
    std::fs::create_dir(&programs).unwrap();
    std::fs::create_dir(&desktop).unwrap();
    let folders = [names(programs.clone()), names(desktop.clone())];
    let mut watching = Notifications::open(&folders);
    let old = there(&programs);
    assert_eq!(watches(&mut watching, 0), old);

    std::fs::rename(&programs, root.join("Programs.old")).unwrap();
    std::fs::create_dir(&programs).unwrap();
    // A change beside it, not yet seen by a wait.
    std::fs::write(desktop.join("doc.txt"), b"x").unwrap();
    let beside = event(&mut watching, 1);
    // SAFETY: a valid event of `watching`.
    assert_eq!(
        unsafe { WaitForSingleObject(beside, 10_000) },
        WAIT_OBJECT_0
    );
    assert_eq!(watches(&mut watching, 0), old, "the handle follows it");
    watching.look_again(&folders);
    assert_eq!(watches(&mut watching, 0), there(&programs));
    assert_ne!(watches(&mut watching, 0), old);
    assert!(std::mem::take(&mut watching.got), "a change");
    // The folder beside keeps its read, and the change it holds.
    let beside = event(&mut watching, 1);
    // SAFETY: as above; a zero timeout only tests it.
    assert_eq!(unsafe { WaitForSingleObject(beside, 0) }, WAIT_OBJECT_0);
    while changed(&mut watching, Duration::ZERO) {}

    std::fs::write(programs.join("app.lnk"), b"x").unwrap();
    assert!(
        changed(&mut watching, Duration::from_secs(10)),
        "the new folder is the one watched"
    );

    // Renamed away and not made anew: no longer watched.
    std::fs::rename(&programs, root.join("Programs.older")).unwrap();
    watching.look_again(&folders);
    assert!(watching.slots[0].live.is_none());
    assert!(changed(&mut watching, Duration::ZERO), "a watch lost");
    drop(watching);
    let _ = std::fs::remove_dir_all(&root);
}

/// A read given up that Windows has yet to end holds up neither the
/// other folders nor a later watch of its own folder; only replacing
/// that folder a second time waits for it (issue #117).
#[test]
fn a_read_given_up_and_still_in_flight_holds_up_nothing_else() {
    let root = scratch("retired");
    let (programs, desktop) = (root.join("Programs"), root.join("Desktop"));
    std::fs::create_dir(&programs).unwrap();
    std::fs::create_dir(&desktop).unwrap();
    let folders = [names(programs.clone()), names(desktop.clone())];
    let mut watching = Notifications::open(&folders);
    // Its read will not seem to end: as a driver may leave it.
    watching.slots[0].live.as_mut().unwrap().request().held = true;
    let replace = |name: &str| {
        std::fs::rename(&programs, root.join(name)).unwrap();
        std::fs::create_dir(&programs).unwrap();
    };

    replace("Programs.old");
    watching.look_again(&folders);
    assert!(watching.slots[0].retired.is_some(), "kept until it ends");
    let second = there(&programs);
    assert_eq!(watches(&mut watching, 0), second, "watched anew");
    while changed(&mut watching, Duration::ZERO) {}

    // A change beside it is followed.
    std::fs::write(desktop.join("app.lnk"), b"x").unwrap();
    assert!(changed(&mut watching, Duration::from_secs(10)));
    // So is one in the new folder.
    std::fs::write(programs.join("app.lnk"), b"x").unwrap();
    assert!(changed(&mut watching, Duration::from_secs(10)));

    // Replaced again: the second read waits for the first to end.
    replace("Programs.older");
    watching.look_again(&folders);
    assert_eq!(watches(&mut watching, 0), second, "not replaced yet");
    // Replacing the folder beside it still works meanwhile.
    std::fs::rename(&desktop, root.join("Desktop.old")).unwrap();
    std::fs::create_dir(&desktop).unwrap();
    watching.look_again(&folders);
    assert_eq!(
        watches(&mut watching, 1),
        there(&desktop),
        "the other folder rebinds"
    );

    // Once the first read ends, the folder is watched anew.
    watching.slots[0].retired.as_mut().unwrap().request().held = false;
    watching.look_again(&folders);
    assert_eq!(watches(&mut watching, 0), there(&programs));
    assert_ne!(watches(&mut watching, 0), second);
    drop(watching);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_failed_wait_gives_up_the_failing_read_and_keeps_the_others() {
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    let root = scratch("failed");
    let other = root.join("other");
    std::fs::create_dir(&other).unwrap();
    let folders = [names(root.clone()), names(other)];
    let mut watching = Notifications::open(&folders);
    // Without SYNCHRONIZE access, waiting on it fails.
    // SAFETY: no pointer arguments; closed below.
    let unwaitable =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, std::process::id()) }
            .unwrap();
    // The wait waits on it in place of the read's event.
    watching.slots[1].live.as_mut().unwrap().request().wait_on = Some(unwaitable);
    assert!(changed(&mut watching, Duration::ZERO), "a lost watch");
    assert!(
        watching.slots[1].live.is_none(),
        "the failing one is given up"
    );
    assert!(watching.slots[0].live.is_some(), "the other is kept");
    std::fs::write(root.join("app.lnk"), b"x").unwrap();
    assert!(changed(&mut watching, Duration::from_secs(10)), "and works");
    drop(watching);
    // SAFETY: ours, closed once; no read uses it.
    let _ = unsafe { CloseHandle(unwaitable) };
    let _ = std::fs::remove_dir_all(&root);
}

/// A read that cannot be re-armed is given up even while its folder
/// has a read given up before still in flight, since nothing of it is
/// in flight: the folder is then watched anew, not left dormant.
#[test]
fn a_read_that_cannot_be_rearmed_is_replaced_whatever_is_still_in_flight() {
    let root = scratch("unarmable");
    let programs = root.join("Programs");
    std::fs::create_dir(&programs).unwrap();
    let folders = [names(programs.clone())];
    let mut watching = Notifications::open(&folders);
    watching.slots[0].live.as_mut().unwrap().request().held = true;
    std::fs::rename(&programs, root.join("Programs.old")).unwrap();
    std::fs::create_dir(&programs).unwrap();
    watching.look_again(&folders);
    assert!(watching.slots[0].retired.is_some());
    while changed(&mut watching, Duration::ZERO) {}

    // The new read ends, and its re-arm fails.
    watching.slots[0].live.as_mut().unwrap().request().unarmable = true;
    std::fs::write(programs.join("app.lnk"), b"x").unwrap();
    assert!(changed(&mut watching, Duration::from_secs(10)));
    assert!(watching.slots[0].live.is_none(), "given up");
    assert!(
        watching.slots[0].retired.is_some(),
        "the old one still ends"
    );
    watching.look_again(&folders);
    assert_eq!(watches(&mut watching, 0), there(&programs));
    while changed(&mut watching, Duration::ZERO) {}
    std::fs::write(programs.join("other.lnk"), b"x").unwrap();
    assert!(changed(&mut watching, Duration::from_secs(10)), "watched");
    watching.slots[0].retired.as_mut().unwrap().request().held = false;
    drop(watching);
    let _ = std::fs::remove_dir_all(&root);
}

/// The check comes every `retry` even while changes never stop: a
/// folder replaced under its name is not left unwatched by a busy
/// sibling (issue #117).
#[test]
fn the_check_is_never_put_off_by_changes() {
    let timing = Timing {
        settle: Duration::from_millis(300),
        again: Duration::from_millis(1000),
        retry: Duration::from_millis(500),
    };
    let start = Instant::now();
    let mut schedule = Schedule::new(start, timing);
    let mut checks = Vec::new();
    let mut rebuilds = 0;
    let mut now = start;
    while now < start + Duration::from_secs(3) {
        let due = schedule.due(now);
        if due.check {
            checks.push(now - start);
        }
        rebuilds += usize::from(due.rebuild);
        assert!(schedule.limit(now) <= timing.retry);
        // A change every 50 ms, under the settling time.
        schedule.changed(now);
        now += Duration::from_millis(50);
    }
    assert_eq!(rebuilds, 0, "the burst is not over");
    assert_eq!(checks.len(), 5, "{checks:?}");
    for (check, next) in checks.iter().zip(&checks[1..]) {
        assert!(*next - *check <= timing.retry + Duration::from_millis(50));
    }
}

#[test]
fn a_burst_then_quiet_asks_for_a_rebuild_and_the_second_one() {
    let timing = Timing {
        settle: Duration::from_millis(300),
        again: Duration::from_millis(1000),
        retry: Duration::from_secs(60),
    };
    let start = Instant::now();
    let mut schedule = Schedule::new(start, timing);
    schedule.changed(start);
    assert_eq!(schedule.limit(start), timing.settle);
    let settled = start + timing.settle;
    assert!(schedule.due(settled).rebuild);
    assert_eq!(schedule.limit(settled), timing.again);
    assert!(!schedule.due(settled).rebuild, "once");
    assert!(schedule.due(settled + timing.again).rebuild, "the second");
    assert_eq!(
        schedule.limit(settled + timing.again),
        start + timing.retry - (settled + timing.again),
        "then only the check"
    );
    // A late open: the catch-up comes `again` later.
    let mut late = Schedule::new(start, timing);
    late.opened_late(start);
    assert!(!late.due(start + timing.again / 2).rebuild);
    assert!(late.due(start + timing.again).rebuild);
    assert!(!late.due(start + timing.again).rebuild, "once");
}

/// The catch-up after a late open comes on time even while changes
/// never let a burst settle (a document saved on a desktop every
/// second), since what was made before the open has no change of its
/// own (issue #117).
#[test]
fn the_catch_up_after_a_late_open_is_never_put_off_by_changes() {
    let start = Instant::now();
    let mut schedule = Schedule::new(start, TIMING);
    schedule.opened_late(start);
    let mut rebuilds = Vec::new();
    let mut now = start;
    while now < start + Duration::from_secs(30) {
        if schedule.due(now).rebuild {
            rebuilds.push(now - start);
        }
        if (now - start).as_millis().is_multiple_of(1000) {
            schedule.changed(now);
        }
        now += Duration::from_millis(100);
    }
    assert_eq!(rebuilds, [TIMING.again]);
}

#[test]
fn a_watched_folder_deleted_or_back_asks_for_both_rebuilds() {
    let root = scratch("rebuilds");
    let folder = root.join("Programs");
    std::fs::create_dir(&folder).unwrap();
    let timing = Timing {
        settle: Duration::from_millis(300),
        again: Duration::from_millis(1500),
        retry: Duration::from_millis(50),
    };
    let changes = watcher(vec![names(folder.clone())], timing);
    let wait = Duration::from_secs(10);
    // The receiver may run late: the times are the callbacks' own. A
    // timed wait may end a timer tick early.
    let apart = timing.again - Duration::from_millis(50);
    std::fs::remove_dir(&folder).unwrap();
    let first = changes.recv_timeout(wait).expect("a rebuild once deleted");
    let second = changes.recv_timeout(wait).expect("the second rebuild");
    assert!(second - first >= apart, "{:?} apart", second - first);
    assert!(
        changes.recv_timeout(Duration::from_millis(500)).is_err(),
        "and no third while it is missing"
    );
    // Back with a shortcut already in it, found by the next look.
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("app.lnk"), b"x").unwrap();
    let third = changes.recv_timeout(wait).expect("a rebuild once back");
    let fourth = changes.recv_timeout(wait).expect("its second rebuild");
    assert!(fourth - third >= apart, "{:?} apart", fourth - third);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_burst_of_changes_asks_for_a_rebuild_and_a_second_one_later() {
    let folder = std::env::temp_dir().join(format!(
        "compass-ui-watch-{}-{:?}",
        std::process::id(),
        thread::current().id()
    ));
    let below = folder.join("Programs");
    std::fs::create_dir_all(&below).unwrap();
    // Names only: a folder's write time, reported late or not at all,
    // would make the count of rebuilds a matter of timing.
    let timing = Timing {
        settle: Duration::from_millis(300),
        again: Duration::from_millis(1500),
        retry: Duration::from_millis(50),
    };
    let changes = watcher(
        vec![
            Watched {
                folder: folder.clone(),
                subtree: true,
                writes: false,
            },
            // Not there: left out, the rest is still watched.
            Watched {
                folder: folder.join("missing"),
                subtree: false,
                writes: false,
            },
        ],
        timing,
    );
    for index in 0..5 {
        std::fs::write(below.join(format!("app {index}.lnk")), b"x").unwrap();
        thread::sleep(Duration::from_millis(50));
    }
    let wait = Duration::from_secs(10);
    changes.recv_timeout(wait).expect("a rebuild was asked for");
    // The burst was one change; the second rebuild comes `again` later.
    assert!(changes.recv_timeout(Duration::from_millis(800)).is_err());
    changes.recv_timeout(wait).expect("the second rebuild");
    assert!(
        changes.recv_timeout(Duration::from_millis(2500)).is_err(),
        "and no third"
    );
    // A later change asks again; one before the second rebuild is
    // still seen, and starts over.
    std::fs::remove_file(below.join("app 0.lnk")).unwrap();
    changes
        .recv_timeout(wait)
        .expect("a rebuild for the next change");
    std::fs::remove_file(below.join("app 1.lnk")).unwrap();
    changes
        .recv_timeout(wait)
        .expect("a rebuild for a change before the second");
    changes.recv_timeout(wait).expect("then its second rebuild");
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn a_shortcut_edited_in_place_asks_for_a_rebuild_where_writes_are_watched() {
    let folder = std::env::temp_dir().join(format!(
        "compass-ui-watch-writes-{}-{:?}",
        std::process::id(),
        thread::current().id()
    ));
    let below = folder.join("Programs");
    std::fs::create_dir_all(&below).unwrap();
    let edited = below.join("app.lnk");
    std::fs::write(&edited, b"a target").unwrap();
    // Outlast the late report of the folder's write time.
    thread::sleep(Duration::from_secs(3));
    let timing = Timing {
        settle: Duration::from_millis(300),
        again: Duration::from_secs(60),
        retry: Duration::from_secs(60),
    };
    let watching = |writes: bool| {
        let watched = Watched {
            folder: folder.clone(),
            subtree: true,
            writes,
        };
        watcher(vec![watched], timing)
    };
    let with_writes = watching(true);
    let names_only = watching(false);
    thread::sleep(Duration::from_millis(500));
    assert!(with_writes.try_recv().is_err(), "nothing changed yet");
    // Same name, new content: a new target or new arguments.
    std::fs::write(&edited, b"another target").unwrap();
    with_writes
        .recv_timeout(Duration::from_secs(10))
        .expect("a rebuild for the edited shortcut");
    assert!(
        names_only.recv_timeout(Duration::from_secs(1)).is_err(),
        "a name was not changed"
    );
    let _ = std::fs::remove_dir_all(&folder);
}
