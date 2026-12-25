use super::*;
use crate::platform::{TreeWatcher, WatchLimits};
use crate::root_cell::{Arm, Phase};
use crate::test_support::TempDir;
use crate::watch::{Trouble, WatchSignal};
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;

fn armed(cell: &Arc<RootCell>, generation: u64) -> Arc<Trouble> {
    assert_eq!(cell.begin_arm(generation), Arm::Ready);
    let watcher =
        TreeWatcher::arm(cell.root(), &WatchLimits::default(), |_, _, _| {}).expect("a watch");
    let trouble = Arc::new(Trouble::default());
    assert!(cell.finish_arm(generation, watcher, None, Arc::clone(&trouble)));
    trouble
}

unsafe extern "system" fn refuse_to_unregister(_: HCMNOTIFICATION) -> CONFIGRET {
    13
}

#[test]
fn a_folder_of_its_own_volume_is_guarded_and_released_before_the_callback_returns() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let (sender, signals) = mpsc::channel();
    let cell = RootCell::new(&root, sender);
    let guard = Guard::new(&cell, 7).expect("a guard on a temporary folder");
    let trouble = armed(&cell, 1);
    assert!(open_alone_once(&root).is_err(), "watched and guarded");

    guard.act(CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
    open_alone(&root).expect("both handles closed on return");
    assert_eq!(cell.phase(), Phase::Leaving);
    assert_ne!(trouble.word(), 0, "the gap is recorded");
    assert_eq!(cell.begin_arm(2), Arm::Leaving, "nothing is armed");
    let removal = signals
        .try_iter()
        .find(|signal| matches!(signal, WatchSignal::Removal(..)));
    assert!(matches!(removal, Some(WatchSignal::Removal(_, 7))));

    guard.act(CM_NOTIFY_ACTION_DEVICEREMOVEPENDING);
    assert_eq!(cell.phase(), Phase::Leaving);
    guard.act(CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED);
    assert_eq!(cell.phase(), Phase::Stayed);
    guard.act(CM_NOTIFY_ACTION_DEVICEREMOVECOMPLETE);
    assert_eq!(cell.phase(), Phase::Gone);
    drop(guard);
    assert_eq!(cell.phase(), Phase::Active, "no guard, nothing told");
    assert_eq!(cell.begin_arm(3), Arm::Ready);
}

#[test]
fn a_failure_without_a_query_changes_nothing_and_a_pending_removal_releases() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let (sender, _signals) = mpsc::channel();
    let cell = RootCell::new(&root, sender);
    let guard = Guard::new(&cell, 1).unwrap();
    armed(&cell, 1);
    guard.act(CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED);
    assert_eq!(cell.phase(), Phase::Active);
    assert!(open_alone_once(&root).is_err());
    guard.act(CM_NOTIFY_ACTION_DEVICEREMOVEPENDING);
    assert_eq!(cell.phase(), Phase::Leaving);
    open_alone(&root).expect("no handle left open");
}

#[test]
fn a_removal_during_an_open_waits_for_the_late_watch_to_close() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let (sender, _signals) = mpsc::channel();
    let cell = RootCell::new(&root, sender);
    let guard = Arc::new(Mutex::new(Some(Guard::new(&cell, 1).unwrap())));
    assert_eq!(cell.begin_arm(1), Arm::Ready);
    let callback = {
        let guard = Arc::clone(&guard);
        std::thread::spawn(move || {
            guard
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .act(CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
        })
    };
    while cell.phase() == Phase::Active {
        std::thread::sleep(Duration::from_millis(5));
    }
    let watcher = TreeWatcher::arm(&root, &WatchLimits::default(), |_, _, _| {}).unwrap();
    let pin = Pin::of(&root).unwrap();
    let released = pin.released();
    assert!(!cell.finish_arm(1, watcher, Some(pin), Arc::default()));
    callback.join().unwrap();
    assert!(released.load(Ordering::SeqCst), "the late watch's pin");
    open_alone(&root).expect("closed before the callback returned");
    assert!(!cell.busy());
}

#[test]
fn a_close_that_hangs_ends_the_wait_at_the_deadline_and_fences_new_watches() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let (sender, signals) = mpsc::channel();
    let cell = RootCell::new(&root, sender);
    let guard = Guard::with(
        &cell,
        1,
        Duration::from_millis(300),
        CM_Unregister_Notification,
    )
    .unwrap();
    let (hold, held) = mpsc::channel::<()>();
    let held = Mutex::new(held);
    let (entered, inside) = mpsc::channel::<()>();
    let entered = Mutex::new(entered);
    assert_eq!(cell.begin_arm(1), Arm::Ready);
    let watcher = TreeWatcher::arm(&root, &WatchLimits::default(), move |_, _, _| {
        let _ = entered.lock().unwrap().send(());
        let _ = held.lock().unwrap().recv();
    })
    .unwrap();
    assert!(cell.finish_arm(1, watcher, None, Arc::default()));
    std::fs::write(root.join("x.txt"), "x").unwrap();
    inside.recv_timeout(Duration::from_secs(10)).unwrap();

    let started = Instant::now();
    guard.act(CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
    let took = started.elapsed();
    assert!(took >= Duration::from_millis(300) && took < Duration::from_secs(5));
    assert!(cell.busy(), "still closing");
    guard.act(CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
    guard.act(CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED);
    drop(guard);
    assert_eq!(cell.begin_arm(2), Arm::Busy, "fenced while closing");

    drop(hold);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match signals.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(WatchSignal::Idle) => break,
            Ok(_) => {}
            Err(_) => panic!("the close never finished"),
        }
    }
    open_alone(&root).expect("no handle left open");
    assert_eq!(cell.begin_arm(2), Arm::Ready);
}

#[test]
fn a_pin_is_let_go_with_its_watch_and_with_an_arm_that_fails() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let (sender, _signals) = mpsc::channel();
    let cell = RootCell::new(&root, sender);

    let pin = Pin::of(&root).unwrap();
    let released = pin.released();
    assert_eq!(cell.begin_arm(1), Arm::Ready);
    cell.abort_arm(1, Some(pin));
    assert!(released.load(Ordering::SeqCst), "the arm failed");

    let guard = Guard::new(&cell, 1).unwrap();
    let pin = Pin::of(&root).unwrap();
    let released = pin.released();
    assert_eq!(cell.begin_arm(2), Arm::Ready);
    let watcher = TreeWatcher::arm(&root, &WatchLimits::default(), |_, _, _| {}).unwrap();
    assert!(cell.finish_arm(2, watcher, Some(pin), Arc::default()));
    assert!(!released.load(Ordering::SeqCst));
    guard.act(CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
    assert!(
        released.load(Ordering::SeqCst),
        "before the callback returned"
    );
}

#[test]
fn only_a_dismounted_volume_is_read_from_a_failed_query() {
    let failed = |code: u32| dismounted(&std::io::Error::from_raw_os_error(code as i32));
    assert!(failed(ERROR_NOT_READY) && failed(ERROR_FILE_INVALID));
    assert!(!failed(ERROR_ACCESS_DENIED));
}

#[test]
fn a_replaced_guard_acts_on_nothing() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let (sender, _signals) = mpsc::channel();
    let cell = RootCell::new(&root, sender);
    let mut old = Guard::new(&cell, 1).unwrap();
    let context = old.context;
    old.unregister = refuse_to_unregister;
    let freed = Arc::clone(&old.context().freed);
    drop(old);
    assert!(!freed.load(Ordering::SeqCst), "kept for a late callback");
    let new = Guard::new(&cell, 2).unwrap();
    armed(&cell, 1);

    // SAFETY: the context was kept (above).
    unsafe { &*context }.on_action(CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
    assert_eq!(cell.phase(), Phase::Active);
    assert_eq!(cell.begin_arm(2), Arm::Busy, "the new watch is untouched");
    drop(new);
    cell.retire_current();
    assert!(cell.wait_idle(Instant::now() + Duration::from_secs(10)));
    open_alone(&root).expect("the kept context holds no handle");
}

#[test]
fn two_folders_whose_names_are_not_unicode_have_final_paths_of_their_own() {
    let temp = TempDir::new();
    let paths = ["\u{10F000}", "\u{10F001}"].map(|name| {
        let folder = temp.0.join(name);
        std::fs::create_dir(compass_windows::verbatim(&folder)).unwrap();
        final_path(&folder).unwrap()
    });
    assert!(paths[0].ends_with("\u{10F000}"), "{paths:?}");
    assert_ne!(paths[0], paths[1]);
}

#[test]
fn a_folder_that_leads_to_no_volume_of_its_own_is_not_guarded() {
    let (sender, _signals) = mpsc::channel();
    let missing = RootCell::new(Path::new("C:\\no\\such\\folder\\here"), sender.clone());
    assert!(matches!(Guard::new(&missing, 1), Err(Unguarded::Open(_))));
    let share = RootCell::new(Path::new("\\\\localhost\\C$\\Windows"), sender);
    assert!(matches!(
        Guard::new(&share, 1),
        Err(Unguarded::OtherVolume) | Err(Unguarded::Open(_))
    ));
}
