use super::*;
#[cfg(windows)]
use crate::drives::Change;
use crate::scope::path_eq;
use compass_core::condition::code;

#[test]
fn a_walk_made_unwatched_is_made_again_once_the_watch_is_armed() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("sub").join("before.txt"), "x").unwrap();
    let late = root.join("sub").join("during.txt");
    let mut asked = 0;
    let (mut scanner, shared) =
        watched_scanner(vec![root.clone()], temp.0.join("data"), move |_| {
            asked += 1;
            if asked == 2 {
                std::fs::write(&late, "x").unwrap();
            }
            asked == 1
        });

    assert!(scanner
        .rebuild(Plan::All, Vec::new(), None)
        .unwrap()
        .is_empty());
    assert_eq!(
        found_complete(&shared, &["before.txt", "during.txt"]),
        [1, 1]
    );
}

#[test]
fn a_held_unit_is_not_walked_when_its_watch_is_armed_by_another_scan() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("here.txt"), "x").unwrap();
    let mut asked = 0;
    let (mut scanner, shared) =
        watched_scanner(vec![root.clone()], temp.0.join("data"), move |_| {
            asked += 1;
            asked == 1
        });
    let key = scanner.units[0].key.clone();
    let volume = scanner.units[0].volume.clone();
    scanner.held.insert(key.clone());
    let found = |shared: &SharedState| {
        let request = SearchRequest {
            query: Some("here.txt".into()),
            ..SearchRequest::default()
        };
        shared
            .read()
            .unwrap()
            .query(&request)
            .unwrap()
            .entries
            .len()
    };
    scanner
        .rebuild(Plan::Units(BTreeSet::new()), Vec::new(), None)
        .unwrap();
    assert_eq!(found(&shared), 0, "walked while held");
    assert!(scanner.held.contains(&key));

    let changes = scanner.attached.observe(as_it_is(&volume));
    let mut scan = None;
    scanner.take_in(Some(changes), &mut Vec::new(), &mut scan);
    scanner.hold_back(&mut scan);
    assert_eq!(scan, Some(Plan::Units(BTreeSet::from([key]))));
    scanner.rebuild(scan.unwrap(), Vec::new(), None).unwrap();
    assert_eq!(found(&shared), 1);
}

type Publications = Arc<Mutex<Vec<(Vec<String>, bool)>>>;

fn note_publications(scanner: &mut Scanner) -> Publications {
    let published = Arc::new(Mutex::new(Vec::new()));
    let notes = Arc::clone(&published);
    scanner.watches.hook_with(move |stage, _, shared| {
        if stage == Stage::Published {
            notes.lock().unwrap().push(outstanding(shared));
        }
    });
    published
}

#[test]
fn a_watch_that_ends_says_so_at_once_and_its_root_is_watched_and_walked_again() {
    let temp = TempDir::new();
    let (mut scanner, shared, _volume) = scanned_root(&temp);
    let root = scanner.units[0].roots[0].clone();
    let key = scanner.units[0].key.clone();
    scanner.watches.disturb(&root, true);

    let mut scan = None;
    let (reasons, _) = scanner.take_in(None, &mut Vec::new(), &mut scan);
    assert_eq!(reasons.len(), 1, "{reasons:?}");
    assert_eq!(scan, Some(Plan::Units(BTreeSet::from([key]))));
    assert_eq!(
        outstanding(&shared),
        (vec![code::WATCH_EVENTS_LOST.to_owned()], false)
    );

    scanner.rebuild(scan.unwrap(), Vec::new(), None).unwrap();
    assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
    std::fs::write(root.join("after.txt"), "x").unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let tag = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match scanner.watch_rx.recv_timeout(left) {
            Ok(WatchSignal::Changes(tag, changed))
                if changed.paths.iter().any(|path| path.ends_with("after.txt")) =>
            {
                break tag
            }
            Ok(_) => {}
            Err(error) => panic!("the new watch reported nothing: {error}"),
        }
    };
    assert!(scanner.watches.current(&tag));
    let mut scan = None;
    scanner.take_in(None, &mut Vec::new(), &mut scan);
    assert_eq!(scan, None, "nothing more to walk");
}

#[cfg(windows)] // Only drives are probed.
#[test]
fn a_lost_watch_says_so_while_its_scan_waits_for_a_probe() {
    let temp = TempDir::new();
    let (mut scanner, shared, volume) = scanned_root(&temp);
    let root = scanner.units[0].roots[0].clone();
    let key = scanner.units[0].key.clone();
    let missed = scanner.attached.observe(Probed::default());
    assert!(missed.is_empty());
    scanner.watches.disturb(&root, false);

    let mut scan = None;
    scanner.take_in(Some(missed), &mut Vec::new(), &mut scan);
    scanner.hold_back(&mut scan);
    assert_eq!(scan, None);
    assert!(scanner.held.contains(&key));
    assert_eq!(
        outstanding(&shared),
        (vec![code::WATCH_EVENTS_LOST.to_owned()], false)
    );

    let back = scanner.attached.observe(as_it_is(&volume));
    let mut scan = None;
    scanner.take_in(Some(back), &mut Vec::new(), &mut scan);
    scanner.hold_back(&mut scan);
    assert_eq!(scan, Some(Plan::Units(BTreeSet::from([key]))));
    scanner.rebuild(scan.unwrap(), Vec::new(), None).unwrap();
    assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
}

#[test]
fn a_scan_is_not_published_complete_when_a_walked_watch_lost_changes() {
    for when in [Stage::Synced, Stage::Walking] {
        let temp = TempDir::new();
        let (mut scanner, shared, _volume) = scanned_root(&temp);
        let root = scanner.units[0].roots[0].clone();
        let published = Arc::new(Mutex::new(Vec::new()));
        let (notes, armed) = (Arc::clone(&published), Arc::new(Mutex::new(true)));
        scanner.watches.hook_with(move |stage, watches, shared| {
            if stage == when && std::mem::take(&mut *armed.lock().unwrap()) {
                watches.disturb(&root, when == Stage::Synced);
            }
            if stage == Stage::Published {
                notes.lock().unwrap().push(outstanding(shared));
            }
        });

        scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
        let lost = (vec![code::WATCH_EVENTS_LOST.to_owned()], false);
        assert_eq!(*published.lock().unwrap(), [lost.clone(), lost], "{when:?}");
        assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
    }
}

#[test]
fn a_scan_is_told_from_before_its_watches_are_armed() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let (mut scanner, shared) = watched_scanner(vec![root], temp.0.join("data"), |_| false);
    let told = Arc::new(Mutex::new(Vec::new()));
    let notes = Arc::clone(&told);
    scanner.watches.hook_with(move |stage, _, shared| {
        if stage == Stage::Synced {
            let status = shared.read().unwrap().status();
            notes.lock().unwrap().push(status.indexing);
        }
    });
    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
    assert_eq!(told.lock().unwrap().first(), Some(&true));
    assert!(!shared.read().unwrap().status().indexing);
}

#[test]
fn a_watch_replaced_during_the_scan_of_another_unit_keeps_its_loss() {
    let temp = TempDir::new();
    let (mut scanner, shared, _volume) = scanned_root(&temp);
    let root = scanner.units[0].roots[0].clone();
    let published = Arc::new(Mutex::new(Vec::new()));
    let (notes, armed) = (Arc::clone(&published), Arc::new(Mutex::new(true)));
    scanner.watches.hook_with(move |stage, watches, shared| {
        if stage == Stage::Walking && std::mem::take(&mut *armed.lock().unwrap()) {
            watches.disturb(&root, true);
        }
        if stage == Stage::Published {
            notes.lock().unwrap().push(outstanding(shared));
        }
    });

    scanner
        .rebuild(Plan::Units(BTreeSet::new()), Vec::new(), None)
        .unwrap();
    let published = published.lock().unwrap();
    assert_eq!(published.len(), 2, "a follow-up walked the root");
    assert_eq!(
        published[0],
        (vec![code::WATCH_EVENTS_LOST.to_owned()], false)
    );
    assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
}

#[test]
fn a_root_that_keeps_losing_changes_is_walked_again_once_then_waits() {
    let temp = TempDir::new();
    let (troubled, other) = (temp.0.join("troubled"), temp.0.join("other"));
    std::fs::create_dir_all(&troubled).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let refused_once = other.clone();
    let mut asked = 0;
    let (mut scanner, shared) = watched_scanner(
        vec![troubled.clone(), other.clone()],
        temp.0.join("data"),
        move |path| {
            if !path_eq(path, &refused_once) {
                return false;
            }
            asked += 1;
            asked == 1
        },
    );
    let walks = Arc::new(Mutex::new(0));
    let counted = Arc::clone(&walks);
    let disturbed = troubled.clone();
    scanner.watches.hook_with(move |stage, watches, _| {
        if stage == Stage::Walking {
            *counted.lock().unwrap() += 1;
            watches.disturb(&disturbed, false);
        }
    });

    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
    assert_eq!(*walks.lock().unwrap(), 2, "one walk again, not more");
    assert_eq!(
        outstanding(&shared),
        (vec![code::WATCH_EVENTS_LOST.to_owned()], false)
    );
    let status = shared.read().unwrap().status();
    assert_eq!(
        status.conditions[0].path.as_deref(),
        Some(troubled.display().to_string().as_str()),
        "the other root is settled"
    );
    drop(status);
    for _ in 0..3 {
        let mut scan = None;
        scanner.take_in(Some(Vec::new()), &mut Vec::new(), &mut scan);
        assert_eq!(scan, None);
    }

    scanner.watches.pass_time(RECOVERY_RETRY);
    let mut scan = None;
    scanner.take_in(None, &mut Vec::new(), &mut scan);
    assert_eq!(
        scan,
        Some(Plan::Units(BTreeSet::from([scanner.units[0].key.clone()])))
    );
}

#[test]
fn a_removed_watched_folder_is_tried_once_then_walked_once_back() {
    let temp = TempDir::new();
    let (gone, other) = (temp.0.join("gone"), temp.0.join("other"));
    std::fs::create_dir_all(&gone).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join("here.txt"), "x").unwrap();
    let (mut scanner, shared) = watched_scanner(
        vec![gone.clone(), other.clone()],
        temp.0.join("data"),
        |_| false,
    );
    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
    assert_eq!(found_complete(&shared, &["here.txt"]), [1]);

    std::fs::remove_dir_all(&gone).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let scan = loop {
        let mut scan = None;
        scanner.take_in(None, &mut Vec::new(), &mut scan);
        if scan.is_some() {
            break scan;
        }
        assert!(Instant::now() < deadline, "the removal was not reported");
        std::thread::sleep(Duration::from_millis(20));
    };
    let walks = note_publications(&mut scanner);
    scanner.rebuild(scan.unwrap(), Vec::new(), None).unwrap();
    assert_eq!(walks.lock().unwrap().len(), 1, "tried once");
    assert_eq!(
        outstanding(&shared),
        (
            vec![
                code::SCAN_FAILED.to_owned(),
                code::WATCH_UNAVAILABLE.to_owned()
            ],
            false
        )
    );
    for _ in 0..3 {
        let mut scan = None;
        scanner.take_in(Some(Vec::new()), &mut Vec::new(), &mut scan);
        assert_eq!(scan, None);
    }

    std::fs::create_dir_all(&gone).unwrap();
    scanner
        .rebuild(Plan::Units(BTreeSet::new()), Vec::new(), None)
        .unwrap();
    assert_eq!(walks.lock().unwrap().len(), 3);
    assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
}

#[cfg(windows)] // Only drives are polled.
#[test]
fn a_signal_of_a_watch_the_poll_drops_is_ignored() {
    let temp = TempDir::new();
    let (mut scanner, shared, volume) = scanned_root(&temp);
    let root = scanner.units[0].roots[0].clone();
    std::fs::write(root.join("later.txt"), "x").unwrap();
    let tag = loop {
        if let WatchSignal::Changes(tag, _) = scanner
            .watch_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the watch reported something")
        {
            break tag;
        }
    };
    assert!(scanner.watches.current(&tag));
    let (signals, watch_rx) = mpsc::channel();
    scanner.watch_rx = watch_rx;
    signals
        .send(WatchSignal::Changes(
            tag,
            Changed::at([root.join("later.txt")]),
        ))
        .unwrap();
    scanner.watches.disturb(&root, false);

    let replaced = scanner.attached.observe(another_volume_on(&volume));
    assert_eq!(replaced, [Change::Replaced(volume)]);
    let mut scan = None;
    let (reasons, paths) = scanner.take_in(Some(replaced), &mut Vec::new(), &mut scan);
    assert!(reasons.is_empty(), "{reasons:?}");
    assert!(paths.is_empty());
    let status = shared.read().unwrap().status();
    assert!(
        !status
            .conditions
            .iter()
            .any(|condition| condition.code == code::WATCH_EVENTS_LOST),
        "{:?}",
        status.conditions
    );
}

#[cfg(windows)] // A root is missing only with its drive.
#[test]
fn listed_roots_all_missing_ask_for_no_scan() {
    let temp = TempDir::new();
    let assigned = compass_windows::logical_drives().unwrap();
    let free = ('D'..='Z')
        .rev()
        .map(|letter| PathBuf::from(format!("{letter}:\\")))
        .find(|root| !assigned.iter().any(|drive| path_eq(&drive.root, root)))
        .expect("a free drive letter");
    let (mut scanner, shared) =
        watched_scanner(vec![free.join("data")], temp.0.join("data"), |_| false);
    assert!(scanner.units.is_empty());
    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
    let state = shared.read().unwrap();
    let status = state.status();
    let codes: Vec<&str> = status.conditions.iter().map(|c| c.code.as_str()).collect();
    assert_eq!(codes, [code::SCAN_DRIVE_MISSING]);
    assert!(!status.complete);
    assert!(state.due().is_empty());
    drop(state);
    assert_eq!(scanner.due(&[]), None);
}

#[test]
fn a_root_watched_only_after_the_second_walk_is_walked_again() {
    let temp = TempDir::new();
    let (first, second) = (temp.0.join("a"), temp.0.join("b"));
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    let late = second.join("late.txt");
    let watched_second = second.clone();
    let (mut asked_first, mut asked_second) = (0, 0);
    let (mut scanner, shared) = watched_scanner(
        vec![first.clone(), second.clone()],
        temp.0.join("data"),
        move |path| {
            if path_eq(path, &watched_second) {
                asked_second += 1;
                if asked_second == 4 {
                    std::fs::write(&late, "x").unwrap();
                }
                asked_second < 4
            } else {
                asked_first += 1;
                asked_first == 1
            }
        },
    );

    assert!(scanner
        .rebuild(Plan::All, Vec::new(), None)
        .unwrap()
        .is_empty());
    assert_eq!(found_complete(&shared, &["late.txt"]), [1]);
}

#[cfg(windows)]
fn replace_folder(root: &Path, away: &Path) {
    std::fs::rename(root, away).unwrap();
    std::fs::create_dir(root).unwrap();
    std::fs::write(root.join("new.txt"), "x").unwrap();
}

#[cfg(windows)] // Only Windows pins a watched root.
#[test]
fn a_drive_poll_notices_a_root_renamed_away() {
    let temp = TempDir::new();
    let (mut scanner, shared, volume) = scanned_root(&temp);
    let root = scanner.units[0].roots[0].clone();
    let key = scanner.units[0].key.clone();
    replace_folder(&root, &temp.0.join("away"));

    let polled = scanner.attached.observe(as_it_is(&volume));
    let mut scan = None;
    let (reasons, _) = scanner.take_in(Some(polled), &mut Vec::new(), &mut scan);
    assert_eq!(reasons.len(), 1, "{reasons:?}");
    assert_eq!(scan, Some(Plan::Units(BTreeSet::from([key]))));
    assert_eq!(
        outstanding(&shared),
        (vec![code::WATCH_EVENTS_LOST.to_owned()], false)
    );

    scanner.rebuild(scan.unwrap(), Vec::new(), None).unwrap();
    assert_eq!(found_complete(&shared, &["here.txt", "new.txt"]), [0, 1]);
}

#[cfg(windows)] // Only Windows pins a watched root.
#[test]
fn a_root_renamed_during_its_walk_is_never_published_complete() {
    let temp = TempDir::new();
    let (mut scanner, shared, _volume) = scanned_root(&temp);
    let root = scanner.units[0].roots[0].clone();
    let (from, away) = (root.clone(), temp.0.join("away"));
    let published = Publications::default();
    let notes = Arc::clone(&published);
    let mut renamed = false;
    scanner.watches.hook_with(move |stage, _, shared| {
        if stage == Stage::Walking && !std::mem::replace(&mut renamed, true) {
            replace_folder(&from, &away);
        } else if stage == Stage::Published {
            notes.lock().unwrap().push(outstanding(shared));
        }
    });

    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
    assert_eq!(
        published.lock().unwrap().first(),
        Some(&(vec![code::WATCH_EVENTS_LOST.to_owned()], false))
    );
    assert_eq!(found_complete(&shared, &["here.txt", "new.txt"]), [0, 1]);
}
