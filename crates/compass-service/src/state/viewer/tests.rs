use super::*;
use crate::state::tests::scan_of;
use crate::state::{new_index_cell, FullScan, State, WATCH_ISSUE};
use crate::units::Unit;
use crate::VolumeState;
use compass_core::{Access, Entry, Reach, SearchRequest};

const BOB: u32 = 1002;
const DISK: &str = "/home/bob/disk";

fn row(path: &str) -> Entry {
    Entry {
        name: path.rsplit('/').next().unwrap().into(),
        ..crate::test_support::entry(path)
    }
}

fn folder(path: &str, mode: u32) -> Entry {
    Entry {
        is_dir: true,
        access: Access::of_folder(BOB, BOB, mode, None),
        ..row(path)
    }
}

fn unit(root: &str) -> Unit {
    Unit {
        key: root.into(),
        volume: root.into(),
        roots: vec![root.into()],
    }
}

fn state_with(disk_mode: u32) -> State {
    let mut state = State::new(Vec::new());
    state.set_units(vec![unit("/"), unit(DISK)]);
    let entries = vec![
        folder("/", 0o755),
        folder("/home", 0o711),
        folder("/home/bob", 0o711),
        row("/home/bob/secret.txt"),
        folder("/home/open", 0o755),
        row("/home/open/shown.txt"),
        folder(DISK, disk_mode),
        row("/home/bob/disk/film.txt"),
    ];
    state.finish_full_scan(FullScan {
        whole: true,
        index: new_index_cell(SearchIndex::new(entries)),
        rescan_reason: Some("could not read /home/bob/secret.txt".into()),
        ..scan_of(&["/", DISK], Vec::new())
    });
    state
}

fn alice() -> Viewer {
    let account = Account {
        user: 1001,
        groups: vec![1001],
    };
    let way = |root: &str, list| Way {
        root: root.into(),
        reach: Reach { pass: true, list },
    };
    Viewer::new(account, vec![way("/", true), way(DISK, false)])
}

fn failed(path: &str) -> Condition {
    Condition::warning(
        code::SCAN_FAILED,
        format!("2 paths below {path} failed, such as {path}/plans.txt"),
    )
    .with_path(path)
    .with_count(2)
}

fn paths(entries: &[Entry]) -> Vec<&str> {
    let mut paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
    paths.sort_unstable();
    paths
}

#[test]
fn nothing_an_account_cannot_open_is_told_or_counted() {
    let mut state = state_with(0o700);
    state.set_issue("a", Some(failed("/home/bob/secret.txt")));
    state.set_issue(format!("{WATCH_ISSUE}{DISK}"), Some(failed(DISK)));
    assert!(!state.status().complete);

    let status = state.status_for(Some(&alice()));
    assert!(status.limited && status.complete);
    assert!(status.conditions.is_empty() && status.warnings.is_empty());
    assert_eq!(status.last_rescan_reason, None);
    assert_eq!(status.indexed_entries, 3);
    let [volume] = &status.volumes[..] else {
        panic!("{:?}", status.volumes);
    };
    assert_eq!((volume.path.as_str(), volume.complete), ("/", true));
    assert_eq!((volume.files, volume.folders), (1, 2));

    let request = SearchRequest::default();
    let response = state.query_for(&request, Some(&alice())).unwrap();
    assert!(response.complete && response.conditions.is_empty());
    assert_eq!(
        paths(&response.entries),
        ["/", "/home", "/home/open/shown.txt"]
    );
}

#[test]
fn who_sees_everything_is_told_all() {
    let mut state = state_with(0o700);
    state.set_issue("a", Some(failed("/home/bob/secret.txt")));
    let status = state.status();
    assert!(!status.limited && !status.complete);
    assert_eq!(status.conditions, [failed("/home/bob/secret.txt")]);
    assert_eq!((status.indexed_entries, status.volumes.len()), (8, 2));
    assert!(status.last_rescan_reason.is_some());
}

#[test]
fn a_disk_that_the_account_can_list_is_shown_where_its_name_could_not_be_read() {
    let state = state_with(0o755);
    let status = state.status_for(Some(&alice()));
    let volumes: Vec<&str> = status.volumes.iter().map(|v| v.path.as_str()).collect();
    assert_eq!(volumes, ["/", DISK]);
    assert_eq!(status.volumes[1].files, 1);
    let request = SearchRequest::default();
    let response = state.query_for(&request, Some(&alice())).unwrap();
    assert!(paths(&response.entries).contains(&"/home/bob/disk/film.txt"));
    assert!(!paths(&response.entries).contains(&DISK));
}

#[test]
fn what_failed_below_a_path_is_told_without_its_names_and_number() {
    let mut state = state_with(0o700);
    state.set_issue(
        format!("{WATCH_ISSUE}/home/open"),
        Some(failed("/home/open")),
    );
    let status = state.status_for(Some(&alice()));
    assert!(!status.complete && !status.volumes[0].complete);
    let expected = Condition::warning(
        code::SCAN_FAILED,
        "/home/open, or part of what is below it, could not be read",
    )
    .with_path("/home/open");
    assert_eq!(status.conditions, [expected]);
}

#[test]
fn a_watch_that_is_missing_on_the_whole_disk_stays_told() {
    let mut state = state_with(0o700);
    let lost = Condition::warning(code::WATCH_UNAVAILABLE, "cannot watch /").with_path("/");
    state.set_issue(format!("{WATCH_ISSUE}/"), Some(lost.clone()));
    let status = state.status_for(Some(&alice()));
    assert_eq!(status.conditions, [lost]);
    assert!(!status.complete && !status.volumes[0].complete);
}

#[test]
fn a_scan_that_is_running_or_missing_is_told_as_such() {
    let mut state = state_with(0o700);
    state.begin_full_scan(["/".to_owned()].into());
    let status = state.status_for(Some(&alice()));
    assert!(status.indexing && !status.complete);
    assert_eq!(status.volumes[0].state, VolumeState::Indexing);
}
