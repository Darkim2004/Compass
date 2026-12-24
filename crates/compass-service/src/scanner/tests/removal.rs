use super::*;
use crate::drives::Change;
use compass_core::condition::code;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_NOTIFY_ACTION_DEVICEQUERYREMOVE, CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED,
    CM_NOTIFY_ACTION_DEVICEREMOVECOMPLETE,
};

fn entries_named(shared: &SharedState, name: &str) -> usize {
    let request = SearchRequest {
        query: Some(name.into()),
        ..SearchRequest::default()
    };
    shared
        .read()
        .unwrap()
        .query(&request)
        .unwrap()
        .entries
        .len()
}

fn stored_entries(scanner: &mut Scanner) -> usize {
    scanner
        .persistence
        .store()
        .unwrap()
        .load_entries()
        .unwrap()
        .len()
}

#[test]
fn a_drive_being_removed_is_held_unread_and_departs() {
    let temp = TempDir::new();
    let (mut scanner, shared, volume) = scanned_root(&temp);
    let key = scanner.units[0].key.clone();
    let root = scanner.units[0].roots[0].clone();
    let mut journals = Vec::new();
    let mut scan = None;

    scanner
        .watches
        .notify_removal(&root, CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
    scanner.take_in(None, &mut journals, &mut scan);
    assert!(scanner.held.contains(&key));
    assert!(!scanner.watches.is_watched(&root));
    let (codes, complete) = outstanding(&shared);
    assert_eq!(codes, [code::WATCH_EVENTS_LOST]);
    assert!(!complete);
    let mut asked = Some(Plan::Units(BTreeSet::from([key.clone()])));
    scanner.hold_back(&mut asked);
    assert_eq!(asked, None, "not scanned while it leaves");

    scanner
        .watches
        .notify_removal(&root, CM_NOTIFY_ACTION_DEVICEREMOVECOMPLETE);
    scanner.take_in(None, &mut journals, &mut scan);
    assert!(scanner.being_removed.contains(&key));
    assert!(scanner.attached.observe(Probed::default()).is_empty());
    let gone = scanner.attached.observe(Probed::default());
    assert_eq!(gone, [Change::Departed(volume)]);
    scanner.take_in(Some(gone), &mut journals, &mut scan);
    assert_eq!(scan, None);
    assert!(scanner.units.is_empty() && scanner.being_removed.is_empty());
    let (codes, _) = outstanding(&shared);
    assert_eq!(codes, [code::SCAN_DRIVE_MISSING]);
}

#[test]
fn a_removal_that_fails_has_the_drive_watched_again_and_scanned() {
    for signals_first in [true, false] {
        failed_removal(signals_first);
    }
}

fn failed_removal(signals_first: bool) {
    let temp = TempDir::new();
    let (mut scanner, shared, volume) = scanned_root(&temp);
    let key = scanner.units[0].key.clone();
    let root = scanner.units[0].roots[0].clone();
    let mut journals = Vec::new();
    let mut scan = None;
    scanner
        .watches
        .notify_removal(&root, CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
    std::fs::write(root.join("meanwhile.txt"), "x").unwrap();
    scanner
        .watches
        .notify_removal(&root, CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED);
    if signals_first {
        scanner.take_in(None, &mut journals, &mut scan);
        assert_eq!(scan, None);
        assert!(scanner.held.contains(&key));
    }
    let changes = scanner.attached.observe(as_it_is(&volume));
    scanner.take_in(Some(changes), &mut journals, &mut scan);
    assert_eq!(scan, Some(Plan::Units(BTreeSet::from([key.clone()]))));
    assert!(!scanner.watches.leaving(std::slice::from_ref(&root)));
    let (codes, complete) = outstanding(&shared);
    assert_eq!(codes, [code::WATCH_EVENTS_LOST], "the gap is told");
    assert!(!complete);
    scanner.hold_back(&mut scan);
    scanner
        .rebuild(scan.take().unwrap(), journals, None)
        .unwrap();
    assert!(scanner.watches.is_watched(&root));
    assert_eq!(
        found_complete(&shared, &["here.txt", "meanwhile.txt"]),
        [1, 1]
    );
}

#[test]
fn a_volume_back_before_a_poll_missed_it_is_watched_again_whatever_folder_is_missing() {
    let temp = TempDir::new();
    let (keep, archive) = (temp.0.join("keep"), temp.0.join("archive"));
    std::fs::create_dir_all(&keep).unwrap();
    std::fs::create_dir_all(&archive).unwrap();
    std::fs::write(keep.join("kept.txt"), "x").unwrap();
    let (mut scanner, shared) = watched_scanner(
        vec![keep.clone(), archive.clone()],
        temp.0.join("data"),
        |_| false,
    );
    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
    let key = scanner.units[0].key.clone();
    let volume = scanner.units[0].volume.clone();
    let mut journals = Vec::new();
    let mut scan = None;
    for root in [&keep, &archive] {
        scanner
            .watches
            .notify_removal(root, CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
        scanner
            .watches
            .notify_removal(root, CM_NOTIFY_ACTION_DEVICEREMOVECOMPLETE);
    }
    scanner.take_in(None, &mut journals, &mut scan);
    assert!(scanner.being_removed.contains(&key));
    std::fs::remove_dir_all(&archive).unwrap();

    let changes = scanner.attached.observe(as_it_is(&volume));
    assert!(changes.is_empty(), "no poll missed it");
    scanner.take_in(Some(changes), &mut journals, &mut scan);
    assert!(scanner.being_removed.is_empty());
    assert_eq!(scan, Some(Plan::Units(BTreeSet::from([key]))));
    scanner
        .rebuild(scan.take().unwrap(), journals, None)
        .unwrap();
    assert!(scanner.watches.is_watched(&keep));
    assert!(!scanner.watches.is_watched(&archive));
    assert!(scanner.held.is_empty());
    assert_eq!(entries_named(&shared, "kept.txt"), 1);
    let (codes, _) = outstanding(&shared);
    assert!(
        codes.contains(&code::WATCH_UNAVAILABLE.to_owned()),
        "{codes:?}"
    );
}

#[test]
fn a_unit_whose_drive_leaves_before_its_walk_is_not_read_and_its_store_is_kept() {
    let temp = TempDir::new();
    let (mut scanner, shared, _volume) = scanned_root(&temp);
    let key = scanner.units[0].key.clone();
    let root = scanner.units[0].roots[0].clone();
    scanner
        .persistence
        .store()
        .unwrap()
        .upsert_entries(&[crate::test_support::entry(
            &root.join("stored.txt").to_string_lossy(),
        )])
        .unwrap();
    let before = stored_entries(&mut scanner);
    assert_eq!(before, 1);
    let armed = Arc::new(Mutex::new(false));
    let arm = Arc::clone(&armed);
    let leaving = root.clone();
    scanner.watches.hook_with(move |stage, watches, _| {
        if stage == Stage::Synced && std::mem::take(&mut *arm.lock().unwrap()) {
            watches.notify_removal(&leaving, CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
        }
    });
    *armed.lock().unwrap() = true;
    let mut scan = Some(Plan::Units(BTreeSet::from([key.clone()])));
    scanner.hold_back(&mut scan);
    assert!(scan.is_some(), "planned before the removal");
    scanner.rebuild(scan.unwrap(), Vec::new(), None).unwrap();
    assert!(scanner.held.contains(&key));
    assert!(scanner.unloaded.contains(&key));
    assert!(scanner.persistence.is_kept(&key));
    assert_eq!(stored_entries(&mut scanner), before, "the store kept it");
    assert_eq!(entries_named(&shared, "here.txt"), 0, "nothing published");
    assert!(!outstanding(&shared).1);
}

#[test]
fn changes_reported_on_a_drive_being_removed_are_not_read() {
    let temp = TempDir::new();
    let (mut scanner, shared, _volume) = scanned_root(&temp);
    let key = scanner.units[0].key.clone();
    let root = scanner.units[0].roots[0].clone();
    std::fs::write(root.join("late.txt"), "x").unwrap();
    scanner
        .watches
        .notify_removal(&root, CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
    scanner.apply_watched(&Changed::at([root.join("late.txt")]));
    assert_eq!(entries_named(&shared, "late.txt"), 0);
    assert!(scanner.held.contains(&key));
}

#[test]
fn a_root_whose_old_watch_was_closing_is_armed_and_walked_once_it_is_closed() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("here.txt"), "x").unwrap();
    let (mut scanner, shared) = watched_scanner(vec![root.clone()], temp.0.join("data"), |_| false);
    let gate = scanner.watches.gate();
    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
    let key = scanner.units[0].key.clone();
    std::fs::write(root.join("held.txt"), "x").unwrap();
    thread::sleep(Duration::from_millis(200));
    scanner.watches.sync(&[], &shared);

    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
    assert!(!scanner.watches.is_watched(&root));
    let (codes, complete) = outstanding(&shared);
    assert_eq!(codes, [code::WATCH_UNAVAILABLE]);
    assert!(!complete);

    gate.open();
    let mut journals = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut scan = None;
    while scan.is_none() {
        assert!(Instant::now() < deadline, "never armed again");
        thread::sleep(Duration::from_millis(10));
        scanner.take_in(None, &mut journals, &mut scan);
    }
    assert_eq!(scan, Some(Plan::Units(BTreeSet::from([key]))));
    assert!(scanner.watches.is_watched(&root));
    scanner
        .rebuild(scan.take().unwrap(), journals, None)
        .unwrap();
    assert_eq!(found_complete(&shared, &["here.txt", "held.txt"]), [1, 1]);
    let mut again = None;
    scanner.take_in(None, &mut Vec::new(), &mut again);
    assert_eq!(again, None, "walked once");
}
