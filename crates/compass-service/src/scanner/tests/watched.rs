use super::*;
use crate::delta::Covered;
use crate::scanner::watched::{dedupe_paths, UNREADABLE_FIRST_RETRY, UNREADABLE_LATER_RETRIES};
use compass_core::condition::code;
use compass_core::Condition;

#[test]
fn each_denied_path_is_retried_an_hour_after_it_is_seen_then_daily() {
    let start = Instant::now();
    let path = |name: &str| (format!("c:/w/{name}"), format!("C:\\w\\{name}"));
    let mut retry = UnreadableRetry::default();
    assert!(retry.due(&[path("a")], start).is_empty());
    let hour = start + UNREADABLE_FIRST_RETRY;
    assert!(retry
        .due(&[path("a"), path("b")], start + Duration::from_secs(600))
        .is_empty());
    assert_eq!(retry.due(&[path("a"), path("b")], hour), [path("a")]);

    retry.retried(&path("a").0, true, hour);
    let b_due = start + Duration::from_secs(600) + UNREADABLE_FIRST_RETRY;
    assert_eq!(retry.due(&[path("a"), path("b")], b_due), [path("b")]);
    retry.retried(&path("b").0, false, b_due);
    assert!(retry
        .due(
            &[path("a")],
            hour + UNREADABLE_LATER_RETRIES - Duration::from_secs(1)
        )
        .is_empty());
    assert_eq!(
        retry.due(&[path("a")], hour + UNREADABLE_LATER_RETRIES),
        [path("a")]
    );

    let later = hour + UNREADABLE_LATER_RETRIES * 3;
    assert!(retry.due(&[], later).is_empty());
    assert!(retry.due(&[path("a")], later).is_empty());
    assert_eq!(
        retry.due(&[path("a")], later + UNREADABLE_FIRST_RETRY),
        [path("a")]
    );
}

#[cfg(windows)]
#[test]
fn a_denied_path_is_read_again_only_while_its_drive_is_there() {
    let temp = TempDir::new();
    let (mut scanner, shared, volume) = scanned_root(&temp);
    let root = scanner.units[0].roots[0].clone();
    let denied = root.join("denied");
    std::fs::create_dir_all(&denied).unwrap();
    std::fs::write(denied.join("inside.txt"), "x").unwrap();
    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
    assert_eq!(found_complete(&shared, &["inside.txt"]), [1]);
    let condition = Condition::warning(code::SCAN_ACCESS_DENIED, "access denied")
        .with_path(denied.display().to_string());
    {
        let mut state = shared.write().unwrap();
        let index = state.index_cell();
        state.finish_full_scan(crate::state::FullScan {
            index,
            scanned: Vec::new(),
            whole: false,
            unreadable: vec![condition],
            rescan_reason: None,
            awaiting: Vec::new(),
        });
    }
    std::fs::remove_dir_all(&denied).unwrap();
    let key = compass_core::path_identity_key(&denied.display().to_string());
    let unreadable = || shared.read().unwrap().unreadable_paths().len();
    assert_eq!(unreadable(), 1);
    scanner
        .unreadable
        .next_retry
        .insert(key.clone(), Instant::now());
    let found = |shared: &SharedState| {
        let request = SearchRequest {
            query: Some("inside.txt".into()),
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

    scanner.attached.observe(Probed::default());
    scanner.retry_unreadable(None);
    assert_eq!(found(&shared), 1);
    assert_eq!(unreadable(), 1);
    assert!(scanner.unreadable.next_retry[&key] <= Instant::now());

    scanner.attached.observe(as_it_is(&volume));
    scanner.retry_unreadable(None);
    assert_eq!(found(&shared), 0);
    assert_eq!(unreadable(), 0);
}

fn scanned_nested_root(temp: &TempDir) -> (Scanner, SharedState, PathBuf) {
    let outside = temp.0.join("outside");
    std::fs::create_dir_all(outside.join("b")).unwrap();
    std::fs::write(outside.join("b").join("leak.txt"), "x").unwrap();
    std::fs::write(outside.join("b").join("inside.txt"), "x").unwrap();
    std::fs::write(outside.join("inside.txt"), "x").unwrap();
    let root = temp.0.join("root");
    std::fs::create_dir_all(root.join("a").join("b")).unwrap();
    std::fs::write(root.join("a").join("b").join("x.txt"), "x").unwrap();
    let (scanner, shared, volume) = scanned_root(temp);
    assert_eq!(found_complete(&shared, &["x.txt", "leak.txt"]), [1, 0]);
    (scanner, shared, volume)
}

fn replace_a_with_a_junction(temp: &TempDir, target: &Path) {
    let a = temp.0.join("root").join("a");
    rename_with_retry(&a, temp.0.join("moved")).unwrap();
    directory_link(&a, target);
}

fn due_as_denied(scanner: &mut Scanner, shared: &SharedState, denied: &Path) {
    let condition = Condition::warning(code::SCAN_ACCESS_DENIED, "access denied")
        .with_path(denied.display().to_string());
    {
        let mut state = shared.write().unwrap();
        let index = state.index_cell();
        state.finish_full_scan(crate::state::FullScan {
            index,
            scanned: Vec::new(),
            whole: false,
            unreadable: vec![condition],
            rescan_reason: None,
            awaiting: Vec::new(),
        });
    }
    assert_eq!(shared.read().unwrap().unreadable_paths().len(), 1);
    let key = compass_core::path_identity_key(&denied.display().to_string());
    scanner.unreadable.next_retry.insert(key, Instant::now());
}

#[test]
fn a_link_reported_by_a_watch_is_indexed_without_its_target() {
    let temp = TempDir::new();
    let (mut scanner, shared, _volume) = scanned_root(&temp);
    let root = scanner.units[0].roots[0].clone();
    let outside = temp.0.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("insidejunction.txt"), "x").unwrap();
    let link = root.join("linkjunction");
    directory_link(&link, &outside);

    scanner.apply_watched(&Changed::at([link.clone()]));
    assert_eq!(
        found_complete(&shared, &["linkjunction", "insidejunction.txt"]),
        [1, 0]
    );
}

#[test]
fn a_path_reported_below_a_folder_that_became_a_link_is_removed() {
    let temp = TempDir::new();
    let (mut scanner, shared, _volume) = scanned_nested_root(&temp);
    let reported = scanner.units[0].roots[0].join("a").join("b");
    replace_a_with_a_junction(&temp, &temp.0.join("outside"));

    scanner.apply_watched(&Changed::at([reported.clone()]));
    assert_eq!(found_complete(&shared, &["leak.txt", "x.txt"]), [0, 0]);
}

#[test]
fn a_link_above_a_path_is_ruled_out_before_the_path_is_read() {
    let temp = TempDir::new();
    let (mut scanner, shared, _volume) = scanned_nested_root(&temp);
    let a = scanner.units[0].roots[0].join("a");
    let reported = a.join("b");
    let moved = temp.0.join("moved");
    rename_with_retry(&a, &moved).unwrap();
    directory_link(&a, &a);
    let error = std::fs::symlink_metadata(&reported).unwrap_err();
    assert_ne!(error.kind(), std::io::ErrorKind::NotFound, "{error:?}");
    assert!(std::fs::symlink_metadata(&a).is_ok());

    scanner.apply_watched(&Changed::at([reported.clone()]));
    assert_eq!(found_complete(&shared, &["x.txt"]), [0]);
}

#[test]
fn a_denied_path_replaced_by_a_link_is_indexed_without_its_target() {
    let temp = TempDir::new();
    let (mut scanner, shared, volume) = scanned_nested_root(&temp);
    let root = scanner.units[0].roots[0].clone();
    let denied = root.join("denied");
    std::fs::create_dir_all(&denied).unwrap();
    std::fs::write(denied.join("earlier.txt"), "x").unwrap();
    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
    assert_eq!(found_complete(&shared, &["earlier.txt"]), [1]);
    due_as_denied(&mut scanner, &shared, &denied);
    std::fs::remove_dir_all(&denied).unwrap();
    directory_link(&denied, &temp.0.join("outside"));

    scanner.attached.observe(as_it_is(&volume));
    scanner.retry_unreadable(None);
    assert!(shared.read().unwrap().unreadable_paths().is_empty());
    assert_eq!(
        found_complete(&shared, &["denied", "inside.txt", "earlier.txt"]),
        [1, 0, 0]
    );
}

#[test]
fn a_denied_path_below_a_folder_that_became_a_link_is_settled_unread() {
    let temp = TempDir::new();
    let (mut scanner, shared, volume) = scanned_nested_root(&temp);
    let denied = scanner.units[0].roots[0].join("a").join("b");
    due_as_denied(&mut scanner, &shared, &denied);
    replace_a_with_a_junction(&temp, &temp.0.join("outside"));

    scanner.attached.observe(as_it_is(&volume));
    scanner.retry_unreadable(None);
    assert!(shared.read().unwrap().unreadable_paths().is_empty());
    assert_eq!(found_complete(&shared, &["inside.txt", "x.txt"]), [0, 0]);
}

#[cfg(windows)]
#[test]
fn a_change_reported_in_a_folder_whose_name_ends_in_a_dot_is_read() {
    use compass_windows::verbatim;

    let temp = TempDir::new();
    let (mut scanner, shared, _volume) = scanned_root(&temp);
    let folder = scanner.units[0].roots[0].join("folder.");
    let changed = [folder.join("inside.txt"), folder.join("dotted.txt.")];
    std::fs::create_dir(verbatim(&folder)).unwrap();
    for file in &changed {
        std::fs::write(verbatim(file), "x").unwrap();
    }

    scanner.apply_watched(&Changed::at(changed));
    assert_eq!(
        found_complete(&shared, &["inside.txt", "dotted.txt."]),
        [1, 1]
    );
}

#[cfg(windows)] // Only drives are probed.
#[test]
fn watched_changes_wait_while_the_drive_may_be_going_away() {
    let temp = TempDir::new();
    let (mut scanner, shared, volume) = scanned_root(&temp);
    let key = scanner.units[0].key.clone();
    let root = scanner.units[0].roots[0].clone();
    let gone = root.join("here.txt");
    std::fs::remove_file(&gone).unwrap();
    scanner.attached.observe(Probed::default());
    scanner.apply_watched(&Changed::at([gone.clone()]));
    let found = |name: &str| {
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
    };
    assert_eq!(found("here.txt"), 1, "read as removed while it may be away");
    assert_eq!(scanner.held, BTreeSet::from([key.clone()]));
    let status = shared.read().unwrap().status();
    assert!(status.indexing && !status.complete);

    let changes = scanner.attached.observe(as_it_is(&volume));
    let mut scan = None;
    scanner.take_in(Some(changes), &mut Vec::new(), &mut scan);
    scanner.hold_back(&mut scan);
    assert_eq!(scan, Some(Plan::Units(BTreeSet::from([key]))));
    scanner.rebuild(scan.unwrap(), Vec::new(), None).unwrap();
    assert_eq!(found("here.txt"), 0);
}

#[test]
fn many_changed_files_are_told_apart_without_comparing_each_with_all() {
    let root = PathBuf::from("/root");
    let folder = root.join("folder");
    let mut told: Vec<PathBuf> = (0..20_000)
        .map(|n| root.join(format!("file-{n}")))
        .collect();
    let mut expected = told.clone();
    expected.push(folder.clone());
    told.insert(5_000, folder.join("inside.txt"));
    told.insert(10_000, folder.clone());
    told.push(folder.join("below/deeper.txt"));
    told.push(told[0].clone());

    let started = Instant::now();
    let mut kept = dedupe_paths(&told, std::slice::from_ref(&root), &Covered::default());
    assert!(started.elapsed() < Duration::from_secs(10));
    kept.sort();
    expected.sort();
    assert_eq!(kept, expected);
}

#[test]
fn what_is_left_out_only_after_it_was_read_goes_once_it_is_told() {
    let temp = TempDir::new();
    let (mut scanner, shared, _volume) = scanned_root(&temp);
    let copy = scanner.units[0].roots[0].join("copy");
    std::fs::create_dir(&copy).unwrap();
    std::fs::write(copy.join("copied.txt"), "x").unwrap();
    scanner.apply_watched(&Changed::at([copy.clone()]));
    assert_eq!(found_complete(&shared, &["copied.txt"]), [1]);

    scanner.coverage.exclusions.push(copy.clone());
    scanner.apply_watched(&Changed::at([copy]));
    assert_eq!(found_complete(&shared, &["copied.txt", "here.txt"]), [0, 1]);
}

#[cfg(not(windows))]
#[test]
fn a_change_told_of_a_mount_below_the_root_is_not_read() {
    let mounted = crate::platform::left_out_below(Path::new("/dev")).unwrap();
    let mount = mounted.first().expect("a file system mounted below /dev");
    let temp = TempDir::new();
    let (mut scanner, shared) =
        watched_scanner(vec!["/dev".into()], temp.0.join("data"), |_| false);
    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
    scanner.apply_watched(&Changed::at([mount.clone()]));
    let request = SearchRequest {
        kind: "any".into(),
        ..SearchRequest::default()
    };
    let found = shared.read().unwrap().query(&request).unwrap().entries;
    assert!(found.iter().any(|entry| entry.path == "/dev/null"));
    assert!(!found
        .iter()
        .any(|entry| Path::new(&entry.path).starts_with(mount)));
}
