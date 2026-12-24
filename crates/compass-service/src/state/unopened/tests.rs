use super::*;
use crate::state::tests::{scan_of, two_units};
use crate::state::{FullScan, JOURNAL_ISSUE, WATCH_ISSUE};
#[cfg(windows)]
use compass_core::SearchIndex;

const E: &str = "E:\\";

fn at_e(code: &str) -> Condition {
    Condition::warning(code, "not there").with_path(E)
}

fn withheld() -> FullScan {
    let mut scan = FullScan {
        whole: true,
        awaiting: vec!["e:/".into()],
        ..scan_of(&["c:/", "e:/"], Vec::new())
    };
    scan.scanned[1].1.complete = false;
    scan
}

fn cold_start() -> State {
    let mut state = State::new(Vec::new());
    state.set_units(two_units());
    state.finish_full_scan(withheld());
    unread(&mut state, &[E]);
    state
}

fn unread(state: &mut State, drives: &[&str]) {
    let unreadable = |drive: &&str| at_e(code::SCAN_DRIVE_UNREADABLE).with_path(*drive);
    state.set_unreadable_drives(drives.iter().map(unreadable).collect());
    let unopened = |drive: &&str| UnopenedDrive {
        path: (*drive).into(),
        device: format!("device of {drive}"),
    };
    state.set_unopened(drives.iter().map(unopened).collect());
}

fn offered(state: &State) -> Vec<String> {
    let status = state.status().unopened;
    let search = state.query(&Default::default()).unwrap().unopened;
    assert_eq!(status, search);
    let drives = status.into_iter().flat_map(|unopened| unopened.drives);
    drives.map(|drive| drive.path).collect()
}

fn complete_without(state: &State) -> bool {
    state.status().unopened.unwrap().complete_without
}

#[cfg(windows)] // Only drives are probed.
#[test]
fn a_drive_never_served_is_offered_with_its_device_and_what_is_complete_without_it() {
    let mut state = cold_start();
    assert_eq!(offered(&state), [E]);
    let unopened = state.status().unopened.unwrap();
    assert_eq!(unopened.drives[0].device, "device of E:\\");
    assert!(!state.complete() && unopened.complete_without);

    state.set_issue(
        format!("{WATCH_ISSUE}e:"),
        Some(at_e(code::WATCH_UNAVAILABLE)),
    );
    assert_eq!(offered(&state), [E]);
    assert!(complete_without(&state));

    let mut never_scanned = State::new(Vec::new());
    never_scanned.set_units(two_units());
    never_scanned.finish_full_scan(scan_of(&["c:/"], Vec::new()));
    unread(&mut never_scanned, &[E]);
    assert!(complete_without(&never_scanned));

    let mut gone = cold_start();
    unread(&mut gone, &[]);
    assert_eq!(gone.status().unopened, None);
}

#[test]
fn a_gap_elsewhere_and_an_index_at_work_are_not_complete_without_the_drive() {
    let mut state = cold_start();
    state.set_issue(
        format!("{WATCH_ISSUE}c:/w"),
        Some(at_e(code::WATCH_UNAVAILABLE).with_path("C:\\w")),
    );
    assert_eq!(offered(&state), [E]);
    assert!(!complete_without(&state));

    let mut state = cold_start();
    state.await_probe("c:/");
    assert!(!complete_without(&state));

    let mut state = State::new(Vec::new());
    state.set_units(two_units());
    unread(&mut state, &[E]);
    assert!(!complete_without(&state), "C has not been scanned");

    let mut state = cold_start();
    unread(&mut state, &[E, "G:\\"]);
    state.set_unopened(state.unopened[..1].to_vec());
    assert_eq!(offered(&state), [E]);
    assert!(!complete_without(&state), "G is a gap of its own");
}

#[cfg(windows)] // Only drives are probed.
#[test]
fn a_drive_whose_entries_were_ever_published_is_not_offered_until_it_departs() {
    let scanned = |state: &mut State| {
        state.finish_full_scan(scan_of(&["e:/"], Vec::new()));
    };
    let resumed = |state: &mut State| state.resume(None, Vec::new(), &["e:/".into()]);
    let staged = |state: &mut State| {
        let unit = two_units().remove(1);
        state.resume_unit(unit, Vec::new(), None);
    };
    let names = |state: &mut State| state.publish_partial(SearchIndex::default(), "e:/");
    type Publish<'a> = &'a dyn Fn(&mut State);
    let publish: [(&str, Publish); 4] = [
        ("scanned", &scanned),
        ("resumed", &resumed),
        ("staged", &staged),
        ("its names alone", &names),
    ];
    for (how, publish) in publish {
        let mut state = cold_start();
        publish(&mut state);
        assert!(offered(&state).is_empty(), "{how}");
        state.finish_full_scan(withheld());
        assert!(offered(&state).is_empty(), "{how}, then withheld");
        let unit = two_units().remove(1);
        state.depart(&unit, None, Vec::new());
        state.arrive(unit);
        assert_eq!(offered(&state), [E], "{how}, then away and back");
    }
}

#[test]
fn a_drive_with_anything_a_client_could_not_take_away_is_not_offered() {
    let mut journal = cold_start();
    journal.set_issue(
        format!("{JOURNAL_ISSUE}e:"),
        Some(at_e(code::JOURNAL_UNPLACEABLE)),
    );
    assert!(offered(&journal).is_empty());

    let mut events = cold_start();
    events.set_issue(
        format!("{WATCH_ISSUE}e:"),
        Some(at_e(code::WATCH_EVENTS_LOST)),
    );
    assert!(offered(&events).is_empty());

    let mut denied = cold_start();
    denied.add_path_issues(vec![at_e(code::SCAN_ACCESS_DENIED).with_path("E:\\x")]);
    assert!(offered(&denied).is_empty());
}

#[test]
fn a_drive_whose_warnings_the_reply_leaves_out_is_not_offered() {
    let mut state = State::new(Vec::new());
    state.set_units(two_units());
    let letters: Vec<String> = ('E'..='P').map(|letter| format!("{letter}:\\")).collect();
    let drives: Vec<&str> = letters.iter().map(String::as_str).collect();
    unread(&mut state, &drives);
    let told = state.status().conditions;
    let told: Vec<&str> = told.iter().filter_map(|at| at.path.as_deref()).collect();
    assert!(!told.is_empty() && told.len() < drives.len());
    assert_eq!(offered(&state), told);

    let mut state = cold_start();
    for letter in 'F'..='P' {
        state.set_issue(
            format!("{WATCH_ISSUE}{letter}:/a"),
            Some(at_e(code::WATCH_UNAVAILABLE).with_path(format!("{letter}:\\a"))),
        );
    }
    assert_eq!(offered(&state), [E]);
    state.set_issue(
        format!("{WATCH_ISSUE}e:"),
        Some(at_e(code::WATCH_UNAVAILABLE)),
    );
    let shown = state.status().conditions;
    assert!(!shown.contains(&at_e(code::WATCH_UNAVAILABLE)), "{shown:?}");
    assert!(offered(&state).is_empty());
}
