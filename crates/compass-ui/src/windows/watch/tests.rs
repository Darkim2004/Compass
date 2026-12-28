use super::*;
use std::sync::mpsc;

// For a whole wait, whatever the threads stood still for in it.
const WAIT: Duration = Duration::from_secs(30);
const WAIT_MILLISECONDS: u32 = WAIT.as_millis() as u32;

const QUICK: Timing = Timing {
    settle: Duration::from_millis(100),
    again: Duration::from_millis(500),
    retry: Duration::from_millis(50),
};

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

fn event(watching: &mut Notifications, at: usize) -> HANDLE {
    watching.slots[at]
        .live
        .as_mut()
        .expect("the folder is watched")
        .request()
        .event
}

fn watches(watching: &mut Notifications, at: usize) -> Option<Identity> {
    watching.slots[at].live.as_mut()?.request().identity()
}

fn there(folder: &Path) -> Option<Identity> {
    match named(folder) {
        Named::Folder(identity) => Some(identity),
        _ => None,
    }
}

fn watcher(folders: Vec<Watched>, timing: Timing) -> mpsc::Receiver<()> {
    let (sender, changes) = mpsc::channel();
    let (opened, open) = mpsc::channel();
    spawn(
        "compass-test-watch",
        folders,
        timing,
        move || {
            let _ = sender.send(());
        },
        move || {
            let _ = opened.send(());
            false
        },
    )
    .unwrap();
    open.recv_timeout(WAIT).expect("the watches are open");
    changes
}

// A stall can split what was changed, and more rebuilds then follow.
fn asks_for_both_rebuilds(changes: &mpsc::Receiver<()>) {
    changes.recv_timeout(WAIT).expect("a rebuild");
    changes.recv_timeout(WAIT).expect("the second rebuild");
}

fn rebuilds(timing: Timing, changes: &[u64], end: u64) -> Vec<u64> {
    let start = Instant::now();
    let mut schedule = Schedule::new(start, timing);
    let mut asked = Vec::new();
    for at in 0..end {
        let now = start + Duration::from_millis(at);
        if schedule.due(now).rebuild {
            asked.push(at);
        }
        if changes.contains(&at) {
            schedule.changed(now);
        }
    }
    asked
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
    let handle = event(&mut watching, 0);
    // SAFETY: a valid event of `watching`.
    assert_eq!(
        unsafe { WaitForSingleObject(handle, WAIT_MILLISECONDS) },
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
    let folders = [names(early), names(late.clone())];
    let mut watching = Notifications::open(&folders);
    assert!(watching.slots[1].live.is_none(), "not there yet");
    std::fs::create_dir(&late).unwrap();
    std::fs::write(late.join("app.lnk"), b"x").unwrap();
    watching.look_again(&folders);
    assert!(!watching.incomplete());
    assert!(
        changed(&mut watching, Duration::ZERO),
        "a change to catch up"
    );
    assert!(!changed(&mut watching, Duration::ZERO), "only one");
    std::fs::write(late.join("other.lnk"), b"x").unwrap();
    assert!(changed(&mut watching, WAIT), "a change in it");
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
    assert!(changed(&mut watching, WAIT));
    assert!(watching.incomplete(), "its watch is given up");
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
    std::fs::write(desktop.join("doc.txt"), b"x").unwrap();
    let beside = event(&mut watching, 1);
    // SAFETY: a valid event of `watching`.
    assert_eq!(
        unsafe { WaitForSingleObject(beside, WAIT_MILLISECONDS) },
        WAIT_OBJECT_0
    );
    assert_eq!(watches(&mut watching, 0), old, "the handle follows it");
    watching.look_again(&folders);
    assert_eq!(watches(&mut watching, 0), there(&programs));
    assert_ne!(watches(&mut watching, 0), old);
    assert!(std::mem::take(&mut watching.got), "a change");
    let beside = event(&mut watching, 1);
    // SAFETY: as above; a zero timeout only tests it.
    assert_eq!(unsafe { WaitForSingleObject(beside, 0) }, WAIT_OBJECT_0);
    while changed(&mut watching, Duration::ZERO) {}

    std::fs::write(programs.join("app.lnk"), b"x").unwrap();
    assert!(
        changed(&mut watching, WAIT),
        "the new folder is the one watched"
    );

    std::fs::rename(&programs, root.join("Programs.older")).unwrap();
    watching.look_again(&folders);
    assert!(watching.slots[0].live.is_none());
    assert!(changed(&mut watching, Duration::ZERO), "a watch lost");
    drop(watching);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_read_given_up_and_still_in_flight_holds_up_nothing_else() {
    let root = scratch("retired");
    let (programs, desktop) = (root.join("Programs"), root.join("Desktop"));
    std::fs::create_dir(&programs).unwrap();
    std::fs::create_dir(&desktop).unwrap();
    let folders = [names(programs.clone()), names(desktop.clone())];
    let mut watching = Notifications::open(&folders);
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

    std::fs::write(desktop.join("app.lnk"), b"x").unwrap();
    assert!(changed(&mut watching, WAIT));
    std::fs::write(programs.join("app.lnk"), b"x").unwrap();
    assert!(changed(&mut watching, WAIT));

    replace("Programs.older");
    watching.look_again(&folders);
    assert_eq!(watches(&mut watching, 0), second, "not replaced yet");
    std::fs::rename(&desktop, root.join("Desktop.old")).unwrap();
    std::fs::create_dir(&desktop).unwrap();
    watching.look_again(&folders);
    assert_eq!(
        watches(&mut watching, 1),
        there(&desktop),
        "the other folder rebinds"
    );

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
    // SAFETY: no pointer arguments; closed below.
    let unwaitable =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, std::process::id()) }
            .unwrap();
    watching.slots[1].live.as_mut().unwrap().request().wait_on = Some(unwaitable);
    assert!(changed(&mut watching, Duration::ZERO), "a lost watch");
    assert!(
        watching.slots[1].live.is_none(),
        "the failing one is given up"
    );
    assert!(watching.slots[0].live.is_some(), "the other is kept");
    std::fs::write(root.join("app.lnk"), b"x").unwrap();
    assert!(changed(&mut watching, WAIT), "and works");
    drop(watching);
    // SAFETY: ours, closed once; no read uses it.
    let _ = unsafe { CloseHandle(unwaitable) };
    let _ = std::fs::remove_dir_all(&root);
}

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

    watching.slots[0].live.as_mut().unwrap().request().unarmable = true;
    std::fs::write(programs.join("app.lnk"), b"x").unwrap();
    assert!(changed(&mut watching, WAIT));
    assert!(watching.slots[0].live.is_none(), "given up");
    assert!(
        watching.slots[0].retired.is_some(),
        "the old one still ends"
    );
    watching.look_again(&folders);
    assert_eq!(watches(&mut watching, 0), there(&programs));
    while changed(&mut watching, Duration::ZERO) {}
    std::fs::write(programs.join("other.lnk"), b"x").unwrap();
    assert!(changed(&mut watching, WAIT), "watched");
    watching.slots[0].retired.as_mut().unwrap().request().held = false;
    drop(watching);
    let _ = std::fs::remove_dir_all(&root);
}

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
    let mut late = Schedule::new(start, timing);
    late.opened_late(start);
    assert!(!late.due(start + timing.again / 2).rebuild);
    assert!(late.due(start + timing.again).rebuild);
    assert!(!late.due(start + timing.again).rebuild, "once");
}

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
fn a_burst_of_changes_is_one_and_gets_a_second_rebuild() {
    assert_eq!(rebuilds(QUICK, &[0, 50, 100, 150, 200], 10_000), [300, 800]);
}

#[test]
fn a_change_puts_off_the_second_rebuild() {
    assert_eq!(rebuilds(QUICK, &[0], 10_000), [100, 600]);
    assert_eq!(rebuilds(QUICK, &[0, 550], 10_000), [100, 650, 1150]);
}

#[test]
fn a_missing_folder_looked_for_again_is_no_change() {
    let root = scratch("missing");
    let folders = [names(root.clone()), names(root.join("missing"))];
    let mut watching = Notifications::open(&folders);
    for _ in 0..10 {
        watching.look_again(&folders);
        assert!(!changed(&mut watching, Duration::ZERO));
    }
    drop(watching);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_change_after_another_is_reported_too() {
    let root = scratch("another");
    let files = [root.join("app.lnk"), root.join("other.lnk")];
    for file in &files {
        std::fs::write(file, b"x").unwrap();
    }
    let mut watching = Notifications::open(&[names(root.clone())]);
    for file in &files {
        std::fs::remove_file(file).unwrap();
        assert!(changed(&mut watching, WAIT), "{file:?}");
    }
    drop(watching);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn files_added_below_a_folder_ask_for_both_rebuilds() {
    let root = scratch("added");
    let below = root.join("Programs");
    std::fs::create_dir(&below).unwrap();
    let folders = vec![names(root.clone()), names(root.join("missing"))];
    let changes = watcher(folders, QUICK);
    for index in 0..5 {
        std::fs::write(below.join(format!("app {index}.lnk")), b"x").unwrap();
        thread::sleep(Duration::from_millis(50));
    }
    asks_for_both_rebuilds(&changes);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_file_removed_asks_for_both_rebuilds() {
    let root = scratch("removed");
    let file = root.join("app.lnk");
    std::fs::write(&file, b"x").unwrap();
    let changes = watcher(vec![names(root.clone())], QUICK);
    std::fs::remove_file(&file).unwrap();
    asks_for_both_rebuilds(&changes);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_watched_folder_deleted_asks_for_both_rebuilds() {
    let root = scratch("gone");
    let folder = root.join("Programs");
    std::fs::create_dir(&folder).unwrap();
    let changes = watcher(vec![names(folder.clone())], QUICK);
    std::fs::remove_dir(&folder).unwrap();
    asks_for_both_rebuilds(&changes);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_missing_folder_that_appears_asks_for_both_rebuilds() {
    let root = scratch("back");
    let folder = root.join("Programs");
    let changes = watcher(vec![names(folder.clone())], QUICK);
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("app.lnk"), b"x").unwrap();
    asks_for_both_rebuilds(&changes);
    let _ = std::fs::remove_dir_all(&root);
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
    std::fs::write(&edited, b"another target").unwrap();
    with_writes
        .recv_timeout(WAIT)
        .expect("a rebuild for the edited shortcut");
    assert!(
        names_only.recv_timeout(Duration::from_secs(1)).is_err(),
        "a name was not changed"
    );
    let _ = std::fs::remove_dir_all(&folder);
}
