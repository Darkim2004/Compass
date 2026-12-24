use super::*;
use crate::state::tests::{scan_of, two_mounts, two_units};
use crate::state::{new_index_cell, write_index, FullScan, JOURNAL_READ_ISSUE};
use crate::test_support::entry;
use crate::Followed;
use compass_core::condition::code;
use compass_core::{Condition, SearchIndex};
use VolumeState::{Indexing, Ready};
#[cfg(windows)]
use VolumeState::{Missing, Unreadable};

fn scanned_drives() -> State {
    scanned(two_units(), ["C:\\w\\a.txt", "E:\\b.txt", "E:\\c.txt"])
}

fn scanned_mounts() -> State {
    scanned(
        two_mounts(),
        ["/mnt/c/w/a.txt", "/mnt/e/b.txt", "/mnt/e/c.txt"],
    )
}

fn scanned(units: Vec<Unit>, paths: [&str; 3]) -> State {
    let keys: Vec<String> = units.iter().map(|unit| unit.key.clone()).collect();
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    let mut state = State::new(Vec::new());
    state.set_units(units);
    state.finish_full_scan(FullScan {
        whole: true,
        index: new_index_cell(SearchIndex::new(paths.map(entry).into())),
        ..scan_of(&keys, Vec::new())
    });
    state
}

#[cfg(windows)]
fn seen(state: &State) -> Vec<(String, VolumeState, bool)> {
    let row = |volume: VolumeStatus| (volume.path, volume.state, volume.complete);
    rows(state).into_iter().map(row).collect()
}

fn rows(state: &State) -> Vec<VolumeStatus> {
    state.status().volumes
}

fn on(state: &State, path: &str) -> VolumeStatus {
    let mut rows = rows(state).into_iter().filter(|row| row.path == path);
    let row = rows.next().unwrap_or_else(|| panic!("no row for {path}"));
    assert!(rows.next().is_none(), "two rows for {path}");
    row
}

#[cfg(windows)]
fn unreadable(drive: &str) -> Condition {
    Condition::warning(code::SCAN_DRIVE_UNREADABLE, "cannot be read").with_path(drive)
}

#[cfg(windows)]
fn missing(path: &str) -> Condition {
    Condition::warning(code::SCAN_DRIVE_MISSING, "not connected").with_path(path)
}

#[cfg(windows)] // Only drives are probed.
#[test]
fn a_volume_is_ready_only_when_its_own_unit_is_scanned_settled_and_served() {
    let with_e = |e: VolumeState| {
        vec![
            ("C:\\".to_owned(), Ready, true),
            ("E:\\".to_owned(), e, e == Ready),
        ]
    };
    let mut state = State::new(Vec::new());
    state.set_units(two_units());
    assert!(rows(&state).iter().all(|row| row.state == Indexing));

    let mut state = scanned_drives();
    assert_eq!(seen(&state), with_e(Ready));
    state.begin_full_scan(BTreeSet::from(["e:/".to_owned()]));
    assert_eq!(seen(&state), with_e(Indexing));
    state.finish_full_scan(scan_of(&["e:/"], Vec::new()));
    assert_eq!(seen(&state), with_e(Ready));

    state.await_probe("e:/");
    assert_eq!(seen(&state), with_e(Indexing));
    state.finish_full_scan(scan_of(&["e:/"], Vec::new()));

    write_index(&state.search).hide("E:\\");
    assert_eq!(seen(&state), with_e(Indexing));
    write_index(&state.search).reveal("E:\\");

    state.set_unreadable_drives(vec![unreadable("E:\\")]);
    assert_eq!(seen(&state), with_e(Unreadable));
    state.await_probe("e:/");
    assert_eq!(seen(&state), with_e(Unreadable));
}

#[test]
fn a_loading_index_has_every_volume_indexing() {
    let mut state = State::loading();
    state.set_units(two_units());
    state.scans = scanned_drives().scans;
    assert!(rows(&state).iter().all(|row| row.state == Indexing));
    state.publish_cached(SearchIndex::new(Vec::new()));
    assert!(rows(&state).iter().all(|row| row.state == Ready));
}

#[test]
fn a_volume_counts_what_it_holds_served_or_hidden() {
    let state = scanned_mounts();
    write_index(&state.search).hide("/mnt/e");
    let counted = |path| {
        let row = on(&state, path);
        (row.files, row.folders)
    };
    assert_eq!(counted("/mnt/c"), (1, 0));
    assert_eq!(counted("/mnt/e"), (2, 0));
}

#[test]
fn a_gap_leaves_only_its_own_volume_incomplete_and_every_denied_path_is_counted() {
    let mut state = scanned_mounts();
    let denied = |n: usize| {
        let path = format!("/mnt/e/locked/{n}");
        Condition::warning(code::SCAN_ACCESS_DENIED, "denied").with_path(path)
    };
    let grouped = denied(40).with_count(3);
    state.add_path_issues((0..40).map(denied).chain([grouped]).collect());
    assert!(on(&state, "/mnt/c").complete);
    let e = on(&state, "/mnt/e");
    assert_eq!((e.state, e.complete, e.denied), (Ready, false, 43));

    let mut state = scanned_mounts();
    let failed = Condition::error(code::JOURNAL_READ_FAILED, "gone");
    state.set_issue(format!("{JOURNAL_READ_ISSUE}/mnt/e"), Some(failed));
    assert!(on(&state, "/mnt/c").complete);
    let e = on(&state, "/mnt/e");
    assert_eq!((e.state, e.complete, e.denied), (Ready, false, 0));
}

#[cfg(windows)] // Only drives are probed.
#[test]
fn drives_without_a_unit_are_listed_once_and_give_way_to_their_unit() {
    let mut state = scanned_drives();
    state.set_missing(vec![missing("G:\\data"), missing("G:\\more")]);
    assert_eq!(on(&state, "G:\\").state, Missing);
    state.set_unreadable_drives(vec![unreadable("G:\\")]);
    assert_eq!(
        on(&state, "G:\\"),
        VolumeStatus {
            path: "G:\\".into(),
            state: Unreadable,
            ..VolumeStatus::default()
        }
    );
    let all: Vec<Condition> = ('H'..='Z')
        .map(|letter| missing(&format!("{letter}:\\data")))
        .collect();
    let count = all.len();
    state.set_missing(all);
    let volumes = rows(&state);
    let absent = volumes.iter().filter(|row| row.state == Missing).count();
    assert_eq!(absent, count, "the cap on conditions does not apply");

    state.arrive(Unit {
        key: "g:/".into(),
        volume: "g:/".into(),
        roots: vec!["G:\\".into()],
    });
    assert_eq!(on(&state, "g:/").state, Unreadable);
    assert!(!rows(&state).iter().any(|row| row.path == "G:\\"));
}

#[test]
fn names_published_early_are_pending_until_the_scan_ends() {
    let mut state = scanned_drives();
    let pending = |state: &State| {
        rows(state)
            .iter()
            .map(|row| row.metadata_pending)
            .collect::<Vec<_>>()
    };
    let keys = ["c:/".to_owned(), "e:/".to_owned()];
    state.note_caught_up(keys.iter(), 7);
    state.begin_full_scan(BTreeSet::from(keys));
    assert_eq!(pending(&state), [false, false]);
    state.publish_partial(SearchIndex::new(Vec::new()), "c:/");
    assert_eq!(pending(&state), [true, false]);
    assert_eq!(on(&state, "C:\\").last_caught_up_unix, None);
    assert_eq!(on(&state, "E:\\").last_caught_up_unix, Some(7));
    state.publish_partial(SearchIndex::new(Vec::new()), "e:/");
    assert_eq!(pending(&state), [true, true]);
    state.finish_full_scan(scan_of(&["c:/", "e:/"], Vec::new()));
    assert_eq!(pending(&state), [false, false]);
}

#[test]
fn a_resumed_volume_is_indexing_until_its_entries_are_revealed() {
    let mut state = scanned_mounts();
    let unit = two_mounts().remove(1);
    state.resume_unit(unit, Vec::new(), Some(5));
    let e = on(&state, "/mnt/e");
    assert_eq!((e.state, e.complete, e.files), (Indexing, false, 2));
    assert_eq!((e.followed, e.last_scan_unix), (Followed::Journal, Some(5)));
    write_index(&state.search).reveal("/mnt/e");
    assert_eq!(on(&state, "/mnt/e").state, Ready);
}

#[test]
fn a_scan_replaces_the_times_of_its_own_volume_alone() {
    let scan = |at: Option<i64>| {
        let mut scan = scan_of(&["e:/"], Vec::new());
        scan.scanned[0].1.followed = Followed::Journal;
        scan.scanned[0].1.scanned_unix = at;
        scan
    };
    let mut state = scanned_drives();
    state.set_scanned("c:/", Some(3));
    state.finish_full_scan(scan(Some(5)));
    state.note_caught_up(["c:/".to_owned(), "e:/".to_owned()].iter(), 9);
    let times = |state: &State, path| {
        let row = on(state, path);
        (
            row.last_scan_unix,
            row.last_caught_up_unix,
            row.last_update_unix.is_some(),
        )
    };
    assert_eq!(times(&state, "C:\\"), (Some(3), Some(9), false));
    assert_eq!(times(&state, "E:\\"), (Some(5), Some(9), true));
    assert_eq!(on(&state, "E:\\").followed, Followed::Journal);

    state.finish_full_scan(scan(Some(11)));
    assert_eq!(times(&state, "C:\\"), (Some(3), Some(9), false));
    assert_eq!(times(&state, "E:\\"), (Some(11), None, true));

    state.finish_full_scan(scan(None));
    assert_eq!(
        times(&state, "E:\\"),
        (None, None, false),
        "a withheld scan leaves nothing in the index"
    );
}
