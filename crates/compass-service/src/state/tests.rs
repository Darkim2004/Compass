use super::*;
use crate::changes::{Changes, Cleared};
use crate::delta::Delta;
use crate::test_support::entry;
use compass_core::Entry;
use std::path::Path;

fn denied(path: &str) -> Condition {
    Condition::warning(
        code::SCAN_ACCESS_DENIED,
        format!("cannot scan {path}: Access is denied"),
    )
    .with_path(path)
}

fn finished(complete: bool, conditions: Vec<Condition>) -> FullScan {
    FullScan {
        index: new_index_cell(SearchIndex::new(vec![entry("C:\\w\\a.txt")])),
        scanned: vec![(
            String::new(),
            UnitScan {
                complete,
                conditions,
                ..UnitScan::default()
            },
        )],
        whole: true,
        unreadable: Vec::new(),
        rescan_reason: None,
        awaiting: Vec::new(),
    }
}

fn scanned(state: &mut State) {
    state.scans.insert(
        String::new(),
        UnitScan {
            complete: true,
            conditions: Vec::new(),
            ..UnitScan::default()
        },
    );
}

fn denied_to(unreadable: Vec<Condition>) -> FullScan {
    FullScan {
        unreadable,
        ..finished(true, Vec::new())
    }
}

fn codes(conditions: &[Condition]) -> Vec<&str> {
    conditions
        .iter()
        .map(|condition| condition.code.as_str())
        .collect()
}

#[test]
fn path_issues_clear_when_the_path_is_indexed_or_removed() {
    let mut state = State::new(vec![entry("/mnt/c/w/a.txt"), entry("/mnt/c/w/b.txt")]);
    scanned(&mut state);
    assert!(state.complete());

    let mut delta = Delta::default();
    delta.issue(Path::new("/mnt/c/w/a.txt"), denied("/mnt/c/w/a.txt"));
    delta.issue(Path::new("/mnt/c/w/b.txt"), denied("/mnt/c/w/b.txt"));
    state.apply_delta(delta.finish());
    assert!(!state.complete());
    assert_eq!(state.conditions().len(), 2);

    let mut delta = Delta::default();
    delta.upsert(entry("/mnt/c/w/a.txt"));
    state.apply_delta(delta.finish());
    assert_eq!(state.conditions(), vec![denied("/mnt/c/w/b.txt")]);

    let mut delta = Delta::default();
    delta.remove(Path::new("/mnt/c/w"));
    state.apply_delta(delta.finish());
    assert!(state.complete());
    assert_eq!(state.index().len(), 0);
}

#[cfg(windows)]
#[test]
fn a_denied_path_is_known_by_its_identity_whatever_spelling_reads_it() {
    let mut state = State::new(Vec::new());
    state.finish_full_scan(denied_to(vec![denied("C:\\w\\Private")]));
    assert_eq!(
        state.unreadable_paths(),
        [("c:/w/private".to_owned(), "C:\\w\\Private".to_owned())]
    );
    let mut delta = Delta::default();
    delta.upsert(entry("c:/W/PRIVATE"));
    state.apply_delta(delta.finish());
    assert!(state.complete() && state.recovery().is_empty());
}

#[test]
fn only_reading_a_denied_folder_again_settles_it() {
    let folder = Entry {
        is_dir: true,
        ..entry("/mnt/c/w/private")
    };
    let mut state = State::new(vec![entry("/mnt/c/w/a.txt"), folder.clone()]);
    state.finish_full_scan(denied_to(vec![
        denied("/mnt/c/w/private"),
        denied("/mnt/c/w/private/deeper"),
    ]));
    let mut delta = Delta::default();
    delta.upsert(folder.clone());
    state.apply_delta(delta.finish());
    assert!(!state.complete());
    assert_eq!(state.recovery().len(), 2);

    let mut delta = Delta::default();
    delta.rescanned(Path::new("/mnt/c/w/private"));
    delta.upsert(folder);
    delta.issue(Path::new("/mnt/c/w/private"), denied("/mnt/c/w/private"));
    state.apply_delta(delta.finish());
    assert_eq!(state.recovery(), [denied("/mnt/c/w/private")]);

    let mut delta = Delta::default();
    delta.rescanned(Path::new("/mnt/c/w/private"));
    state.apply_delta(delta.finish());
    assert!(state.complete());
}

#[test]
fn reading_a_folder_again_settles_nothing_of_the_link_below_it_until_it_is_removed() {
    let mut units = two_mounts();
    units.push(Unit {
        key: "/mnt/c/w/box/mnt".into(),
        volume: "/mnt/c/w/box/mnt".into(),
        roots: vec!["/mnt/c/w/box/mnt".into()],
    });
    let mut state = State::new(Vec::new());
    state.set_units(units);
    let below = denied("/mnt/c/w/box/mnt/private");
    let mut delta = Delta::default();
    delta.issue(
        Path::new("/mnt/c/w/box/private"),
        denied("/mnt/c/w/box/private"),
    );
    delta.issue(Path::new("/mnt/c/w/box/mnt/private"), below.clone());
    state.apply_delta(delta.finish());
    assert_eq!(state.conditions().len(), 2);

    let mut delta = Delta::default();
    delta.rescanned(Path::new("/mnt/c/w/box"));
    state.apply_delta(delta.finish());
    assert_eq!(state.conditions(), [below]);
    let mut delta = Delta::default();
    delta.remove(Path::new("/mnt/c/w/box"));
    state.apply_delta(delta.finish());
    assert_eq!(state.conditions(), []);
}

#[test]
fn a_resumed_index_gets_its_unreadable_paths_back() {
    let mut state = State::loading();
    state.publish_cached(SearchIndex::new(vec![entry("C:\\w\\a.txt")]));
    state.resume(
        Some(42),
        vec![
            denied("C:\\w\\private"),
            Condition::warning(code::SCAN_ACCESS_DENIED, "no path"),
        ],
        &[String::new()],
    );
    state.set_issue(REPLAY_ISSUE, None);
    let response = state.query(&SearchRequest::default()).unwrap();
    assert!(!response.complete && !response.indexing);
    assert_eq!(response.conditions, [denied("C:\\w\\private")]);
    assert!(!state.needs_full_scan());
    assert_eq!(state.recovery(), [denied("C:\\w\\private")]);
}

#[test]
fn a_loading_state_answers_as_incomplete_until_the_cache_is_published() {
    let mut state = State::loading();
    let response = state.query(&SearchRequest::default()).unwrap();
    assert!(response.entries.is_empty() && !response.complete && response.indexing);
    assert_eq!(codes(&response.conditions), [code::INDEX_LOADING]);
    assert_eq!(response.conditions[0].severity, Severity::Info);
    assert!(response.warnings[0].contains("loading the cached index"));

    state.publish_cached(SearchIndex::new(vec![entry("C:\\w\\a.txt")]));
    let response = state.query(&SearchRequest::default()).unwrap();
    assert_eq!(response.entries.len(), 1);
    assert!(!response.complete);
    assert!(response.warnings.is_empty() && response.conditions.is_empty());
}

#[test]
fn replies_are_indexing_while_the_index_changes_on_its_own_and_not_for_a_lasting_gap() {
    let indexing = |state: &State| state.query(&SearchRequest::default()).unwrap().indexing;
    let mut state = State::loading();
    assert!(indexing(&state));
    state.publish_cached(SearchIndex::new(vec![entry("C:\\w\\a.txt")]));
    state.resume(None, Vec::new(), &[String::new()]);
    assert!(indexing(&state));
    state.set_issue(REPLAY_ISSUE, None);
    assert!(!indexing(&state));

    state.begin_full_scan(BTreeSet::new());
    assert!(indexing(&state));
    state.finish_full_scan(denied_to(vec![denied("C:\\w\\private")]));
    let response = state.query(&SearchRequest::default()).unwrap();
    assert!(!response.complete && !response.indexing);
    assert_eq!(codes(&response.conditions), [code::SCAN_ACCESS_DENIED]);

    state.publish_partial(SearchIndex::new(Vec::new()), "");
    assert!(indexing(&state));
}

#[test]
fn completeness_is_derived_from_indexing_the_scan_and_the_conditions() {
    let path_issue = |state: &mut State| {
        let mut delta = Delta::default();
        delta.issue(Path::new("C:\\w\\x"), denied("C:\\w\\x"));
        state.apply_delta(delta.finish());
    };
    let notice = |state: &mut State| {
        state.set_issue(
            "note",
            Some(Condition::info(
                code::SCAN_JOURNAL_UNAVAILABLE,
                "no journal",
            )),
        );
    };
    for scanning in [false, true] {
        for loading in [false, true] {
            for replaying in [false, true] {
                for with_path_issue in [false, true] {
                    for with_notice in [false, true] {
                        let mut state = State::new(vec![entry("C:\\w\\a.txt")]);
                        state.finish_full_scan(finished(true, Vec::new()));
                        if scanning {
                            state.begin_full_scan(BTreeSet::new());
                        }
                        if loading {
                            state.issues.insert(
                                LOADING_ISSUE.into(),
                                Condition::info(code::INDEX_LOADING, "loading"),
                            );
                        }
                        if replaying {
                            state.resume(None, Vec::new(), &[String::new()]);
                        }
                        if with_path_issue {
                            path_issue(&mut state);
                        }
                        if with_notice {
                            notice(&mut state);
                        }
                        let response = state.query(&SearchRequest::default()).unwrap();
                        let indexing = scanning || loading || replaying;
                        let case = format!(
                            "scanning {scanning}, loading {loading}, replaying {replaying}, \
                                 path issue {with_path_issue}, notice {with_notice}"
                        );
                        assert_eq!(response.indexing, indexing, "{case}");
                        assert_eq!(response.complete, !indexing && !with_path_issue, "{case}");
                        let gap = response.conditions.iter().any(is_gap);
                        assert_eq!(response.complete, !indexing && !gap, "{case}");
                        assert_eq!(state.status().complete, response.complete, "{case}");
                    }
                }
            }
        }
    }
}

#[test]
fn a_failing_store_is_reported_but_leaves_the_index_complete() {
    let mut state = State::new(vec![entry("C:\\w\\a.txt")]);
    state.finish_full_scan(finished(true, Vec::new()));
    state.set_issue(
        PERSIST_ISSUE,
        Some(Condition::error(code::STORE_WRITE_FAILED, "cannot persist")),
    );
    state.set_issue(
        CORRUPT_ISSUE,
        Some(Condition::warning(code::STORE_CORRUPT, "set aside")),
    );
    let response = state.query(&SearchRequest::default()).unwrap();
    assert!(response.complete);
    assert_eq!(
        codes(&response.conditions),
        [code::STORE_WRITE_FAILED, code::STORE_CORRUPT]
    );
    assert!(!state.needs_full_scan());
    state.finish_full_scan(finished(true, Vec::new()));
    assert_eq!(state.conditions().len(), 2);
}

#[test]
fn only_conditions_a_scan_can_settle_ask_for_reconciliation() {
    let mut state = State::new(vec![entry("C:\\w\\a.txt")]);
    assert!(state.needs_full_scan());
    scanned(&mut state);
    assert!(!state.needs_full_scan());

    state.set_issue(
        PERSIST_ISSUE,
        Some(Condition::warning(
            code::STORE_WRITE_FAILED,
            "cannot persist",
        )),
    );
    state.set_issue(
        REPLAY_ISSUE,
        Some(Condition::info(code::INDEX_REPLAYING, "replaying")),
    );
    assert!(!state.complete());
    assert!(!state.needs_full_scan());
    state.set_issue(
        "note",
        Some(Condition::info(
            code::SCAN_JOURNAL_UNAVAILABLE,
            "no journal",
        )),
    );
    assert!(!state.needs_full_scan());

    state.set_issue(
        format!("{JOURNAL_ISSUE}c:"),
        Some(Condition::warning(code::JOURNAL_UNPLACEABLE, "3 unplaced")),
    );
    assert!(state.needs_full_scan());
    state.set_issue(format!("{JOURNAL_ISSUE}c:"), None);
    state.set_issue(
        format!("{WATCH_ISSUE}d:/data"),
        Some(Condition::warning(code::WATCH_UNAVAILABLE, "cannot watch")),
    );
    assert!(state.needs_full_scan());
    state.set_issue(format!("{WATCH_ISSUE}d:/data"), None);

    let mut delta = Delta::default();
    delta.issue(
        Path::new("C:\\w\\b.txt"),
        Condition::warning(code::SCAN_FAILED, "metadata unavailable"),
    );
    state.apply_delta(delta.finish());
    assert!(state.needs_full_scan());
}

#[test]
fn denied_paths_leave_the_index_incomplete_but_resumable() {
    let mut state = State::new(Vec::new());
    state.finish_full_scan(FullScan {
        unreadable: vec![denied("/mnt/c/w/private"), denied("/mnt/c/w/b/locked")],
        ..finished(
            true,
            vec![Condition::info(
                code::SCAN_JOURNAL_UNAVAILABLE,
                "no journal",
            )],
        )
    });
    assert!(!state.complete() && !state.indexing());
    assert!(!state.needs_full_scan());
    assert_eq!(
        state.recovery(),
        [denied("/mnt/c/w/b/locked"), denied("/mnt/c/w/private")]
    );
    assert_eq!(
        state.unreadable_paths(),
        [
            (
                "/mnt/c/w/b/locked".to_owned(),
                "/mnt/c/w/b/locked".to_owned()
            ),
            ("/mnt/c/w/private".to_owned(), "/mnt/c/w/private".to_owned()),
        ]
    );

    let mut state = State::new(Vec::new());
    state.finish_full_scan(finished(true, Vec::new()));
    let mut delta = Delta::default();
    delta.issue(Path::new("/mnt/c/w/x"), denied("/mnt/c/w/x"));
    state.apply_delta(delta.finish());
    assert!(!state.complete() && !state.needs_full_scan());
    let mut delta = Delta::default();
    delta.upsert(entry("/mnt/c/w/x"));
    state.apply_delta(delta.finish());
    assert!(state.complete() && state.recovery().is_empty());

    let mut delta = Delta::default();
    delta.issue(Path::new("/mnt/c/w/y"), denied("/mnt/c/w/y"));
    state.apply_delta(delta.finish());
    state.set_issue(
        format!("{JOURNAL_ISSUE}/mnt/c"),
        Some(Condition::warning(code::JOURNAL_UNPLACEABLE, "3 unplaced")),
    );
    assert!(state.needs_full_scan());

    let mut state = State::new(Vec::new());
    state.finish_full_scan(FullScan {
        unreadable: vec![denied("/mnt/c/w/private")],
        ..finished(
            false,
            vec![Condition::warning(
                code::SCAN_FAILED,
                "cannot scan /mnt/c/w/busy",
            )],
        )
    });
    assert!(state.needs_full_scan());

    let mut state = State::new(Vec::new());
    state.finish_full_scan(finished(false, Vec::new()));
    assert!(state.needs_full_scan());
}

pub(super) fn two_units() -> Vec<Unit> {
    let unit = |key: &str, volume: &str, root: &str| Unit {
        key: key.into(),
        volume: volume.into(),
        roots: vec![root.into()],
    };
    vec![unit("c:/", "C:\\", "C:\\w"), unit("e:/", "E:\\", "E:\\")]
}

pub(super) fn two_mounts() -> Vec<Unit> {
    let unit = |volume: &str, root: &str| Unit {
        key: volume.into(),
        volume: volume.into(),
        roots: vec![root.into()],
    };
    vec![unit("/mnt/c", "/mnt/c/w"), unit("/mnt/e", "/mnt/e")]
}

pub(super) fn scan_of(keys: &[&str], conditions: Vec<Condition>) -> FullScan {
    FullScan {
        scanned: keys
            .iter()
            .map(|key| {
                let scan = UnitScan {
                    complete: true,
                    conditions: conditions.clone(),
                    ..UnitScan::default()
                };
                (key.to_string(), scan)
            })
            .collect(),
        whole: false,
        ..finished(true, Vec::new())
    }
}

fn due_units(state: &State) -> Vec<String> {
    let due = state.due();
    assert!(!due.all, "{due:?}");
    due.units.into_iter().collect()
}

#[test]
fn a_departed_unit_leaves_silently_and_a_missing_root_asks_for_no_scan() {
    let units = two_mounts();
    let mut state = State::new(Vec::new());
    state.set_units(units.clone());
    state.finish_full_scan(FullScan {
        whole: true,
        index: new_index_cell(SearchIndex::new(vec![
            entry("/mnt/c/w/a.txt"),
            entry("/mnt/e/b.txt"),
            entry("/mnt/e/sub/c.txt"),
        ])),
        ..scan_of(&["/mnt/c", "/mnt/e"], Vec::new())
    });
    let mut delta = Delta::default();
    let busy = Condition::warning(code::SCAN_FAILED, "busy").with_path("/mnt/e/sub");
    delta.issue(Path::new("/mnt/e/sub"), busy);
    state.apply_delta(delta.finish());
    state.set_issue(
        format!("{JOURNAL_READ_ISSUE}/mnt/e"),
        Some(Condition::error(code::JOURNAL_READ_FAILED, "gone")),
    );
    assert_eq!(due_units(&state), ["/mnt/e"]);
    let volume = {
        let mut index = write_index(&state.search);
        let volume = index.add_volume("/mnt/e", 5);
        index.add_name(volume, 10, 5, "sub");
        volume
    };

    assert_eq!(state.depart(&units[1], None, Vec::new()), 2);
    let paths: Vec<String> = state.index().active_entries().map(|e| e.path).collect();
    assert_eq!(paths, ["/mnt/c/w/a.txt"]);
    assert_eq!(state.index().file_count(volume), 0);
    assert!(state.due().is_empty());
    assert!(state.complete(), "{:?}", state.conditions());

    state.arrive(units[1].clone());
    state.finish_full_scan(FullScan {
        whole: true,
        ..scan_of(&["/mnt/c", "/mnt/e"], Vec::new())
    });
    let missing =
        Condition::warning(code::SCAN_DRIVE_MISSING, "/mnt/e is not connected").with_path("/mnt/e");
    state.depart(&units[1], None, vec![missing]);
    assert!(state.due().is_empty());
    assert!(!state.complete());
    state.finish_full_scan(FullScan {
        whole: true,
        ..scan_of(&["/mnt/c"], Vec::new())
    });
    let codes: Vec<String> = state.conditions().into_iter().map(|c| c.code).collect();
    assert_eq!(codes, [code::SCAN_DRIVE_MISSING]);
    state.depart(&units[0], None, Vec::new());
    assert!(state.due().is_empty());

    state.arrive(units[1].clone());
    assert!(state.conditions().is_empty());
    assert_eq!(due_units(&state), ["/mnt/e"]);
}

#[test]
fn a_unit_waiting_for_a_drive_probe_is_being_indexed() {
    let units = two_units();
    let mut state = State::new(Vec::new());
    state.set_units(units.clone());
    state.finish_full_scan(FullScan {
        whole: true,
        ..scan_of(&["c:/", "e:/"], Vec::new())
    });
    assert!(state.complete() && !state.indexing());
    state.await_probe("e:/");
    assert!(!state.complete() && state.indexing());
    state.finish_full_scan(FullScan {
        awaiting: vec!["e:/".into()],
        ..scan_of(&["e:/"], Vec::new())
    });
    assert!(state.indexing());
    state.finish_full_scan(scan_of(&["e:/"], Vec::new()));
    assert!(state.complete() && !state.indexing());
    state.await_probe("e:/");
    state.depart(&units[1], None, Vec::new());
    assert!(state.complete() && !state.indexing());
}

#[cfg(windows)] // Only drives are probed.
#[test]
fn an_unreadable_drive_is_a_gap_that_asks_for_no_scan_and_not_indexing() {
    let unreadable = |drive: &str| {
        Condition::warning(code::SCAN_DRIVE_UNREADABLE, "cannot be read").with_path(drive)
    };
    let gap = |state: &State| {
        assert!(!state.indexing() && !state.complete());
        assert_eq!(codes(&state.conditions()), [code::SCAN_DRIVE_UNREADABLE]);
    };
    let mut state = State::new(Vec::new());
    state.set_units(two_units());
    let withheld = || {
        let mut scan = FullScan {
            whole: true,
            awaiting: vec!["e:/".into()],
            ..scan_of(&["c:/", "e:/"], Vec::new())
        };
        scan.scanned[1].1.complete = false;
        scan
    };
    state.finish_full_scan(withheld());
    assert!(state.indexing());
    state.set_unreadable_drives(vec![unreadable("E:\\")]);
    gap(&state);
    assert_eq!(due_units(&state), ["e:/"], "its scan is still to be made");
    state.await_probe("e:/");
    gap(&state);
    state.finish_full_scan(withheld());
    state.finish_full_scan(scan_of(&["c:/"], Vec::new()));
    gap(&state);

    state.set_unreadable_drives(Vec::new());
    assert!(state.indexing() && state.conditions().is_empty());
    state.finish_full_scan(scan_of(&["e:/"], Vec::new()));
    assert!(state.complete());

    for drive in ["E:\\", "G:\\"] {
        state.set_unreadable_drives(vec![unreadable(drive)]);
        gap(&state);
        assert!(state.due().is_empty(), "{drive}");
    }
    let missing = Condition::warning(code::SCAN_DRIVE_MISSING, "G:\\ is not connected");
    state.set_missing(vec![missing.with_path("G:\\data")]);
    gap(&state);
    state.set_unreadable_drives(Vec::new());
    assert_eq!(codes(&state.conditions()), [code::SCAN_DRIVE_MISSING]);
}

#[test]
fn what_is_due_and_what_a_scan_settles_go_unit_by_unit() {
    let mut state = State::new(Vec::new());
    state.set_units(two_mounts());
    assert_eq!(due_units(&state), ["/mnt/c", "/mnt/e"]);
    state.finish_full_scan(FullScan {
        whole: true,
        ..scan_of(&["/mnt/c", "/mnt/e"], Vec::new())
    });
    assert!(state.due().is_empty() && state.complete());
    let full_scan = state.status().last_full_scan_unix;

    let mut delta = Delta::default();
    let busy = |path: &str| Condition::warning(code::SCAN_FAILED, "busy").with_path(path);
    delta.issue(Path::new("/mnt/c/w/busy"), busy("/mnt/c/w/busy"));
    delta.issue(Path::new("/mnt/e/denied"), denied("/mnt/e/denied"));
    state.apply_delta(delta.finish());
    assert_eq!(due_units(&state), ["/mnt/c"]);
    state.set_issue(
        format!("{JOURNAL_READ_ISSUE}/mnt/e"),
        Some(Condition::error(code::JOURNAL_READ_FAILED, "gone")),
    );
    assert_eq!(due_units(&state), ["/mnt/c", "/mnt/e"]);
    state.set_issue(
        format!("{WATCH_ISSUE}/mnt/e"),
        Some(Condition::warning(code::WATCH_UNAVAILABLE, "cannot watch")),
    );
    state.set_issue(
        format!("{JOURNAL_ISSUE}/mnt/c"),
        Some(Condition::warning(code::JOURNAL_UNPLACEABLE, "3 unplaced")),
    );
    state.set_issue(
        format!("{JOURNAL_ISSUE}/mnt/f"),
        Some(Condition::warning(code::JOURNAL_UNPLACEABLE, "elsewhere")),
    );
    assert!(state.due().all);
    state.set_issue(format!("{JOURNAL_ISSUE}/mnt/f"), None);

    state.finish_full_scan(scan_of(&["/mnt/e"], Vec::new()));
    assert_eq!(due_units(&state), ["/mnt/c", "/mnt/e"]);
    state.set_issue(format!("{WATCH_ISSUE}/mnt/e"), None);
    assert_eq!(due_units(&state), ["/mnt/c"]);
    assert_eq!(state.recovery(), []);
    let codes: Vec<String> = state.conditions().into_iter().map(|c| c.code).collect();
    assert_eq!(codes, [code::JOURNAL_UNPLACEABLE, code::SCAN_FAILED]);
    assert_eq!(state.status().last_full_scan_unix, full_scan);

    state.finish_full_scan(scan_of(
        &["/mnt/c"],
        vec![Condition::warning(
            code::SCAN_FAILED,
            "metadata unavailable",
        )],
    ));
    assert_eq!(due_units(&state), ["/mnt/c"]);
    assert!(!state.complete());
    state.finish_full_scan(scan_of(&["/mnt/e"], Vec::new()));
    assert_eq!(due_units(&state), ["/mnt/c"]);
    state.finish_full_scan(scan_of(&["/mnt/c"], Vec::new()));
    assert!(state.due().is_empty() && state.complete());
}

#[test]
fn a_resumed_unit_is_complete_and_one_not_yet_scanned_is_not() {
    let mut state = State::loading();
    state.set_units(two_mounts());
    state.publish_cached(SearchIndex::new(vec![entry("/mnt/c/w/a.txt")]));
    state.resume(
        Some(42),
        vec![denied("/mnt/c/w/private")],
        &["/mnt/c".into()],
    );
    state.set_issue(REPLAY_ISSUE, None);
    assert_eq!(due_units(&state), ["/mnt/e"]);
    assert!(!state.complete());
    state.begin_full_scan(BTreeSet::new());
    state.finish_full_scan(scan_of(&["/mnt/e"], Vec::new()));
    assert!(state.due().is_empty());
    assert_eq!(state.recovery(), [denied("/mnt/c/w/private")]);
    assert!(!state.complete() && !state.indexing());
    assert_eq!(state.status().last_full_scan_unix, Some(42));
}

#[test]
fn a_start_is_indexing_until_every_unit_is_resumed_or_scanned() {
    let mut state = State::loading();
    state.set_units(two_mounts());
    assert!(state.indexing());
    state.publish_cached(SearchIndex::new(Vec::new()));
    assert!(state.indexing(), "no scan has begun");
    state.resume(None, Vec::new(), &["/mnt/c".into()]);
    state.set_issue(REPLAY_ISSUE, None);
    assert!(state.indexing(), "one unit was never scanned");
    state.finish_full_scan(scan_of(&["/mnt/e"], Vec::new()));
    assert!(state.complete() && !state.indexing());
}

#[cfg(windows)] // Only drives are probed.
#[test]
fn a_unit_never_scanned_is_not_indexing_on_a_drive_that_cannot_be_read() {
    let mut state = State::new(Vec::new());
    state.set_units(two_units());
    state.finish_full_scan(scan_of(&["c:/"], Vec::new()));
    assert!(state.indexing());
    let unreadable = Condition::warning(code::SCAN_DRIVE_UNREADABLE, "cannot be read");
    state.set_unreadable_drives(vec![unreadable.with_path("E:\\")]);
    assert!(!state.indexing() && !state.complete());
}

#[test]
fn deltas_update_the_index_time_but_not_the_full_scan_time() {
    let mut state = State::new(Vec::new());
    assert_eq!(state.status().last_full_scan_unix, None);
    assert_eq!(state.status().last_update_unix, None);

    let mut delta = Delta::default();
    delta.upsert(entry("C:\\w\\a.txt"));
    state.apply_delta(delta.finish());
    assert_eq!(state.status().last_full_scan_unix, None);
    assert!(state.status().last_update_unix.is_some());

    state.finish_full_scan(finished(true, Vec::new()));
    let status = state.status();
    assert!(status.last_full_scan_unix.is_some());
    assert_eq!(status.last_update_unix, status.last_full_scan_unix);
}

#[test]
fn notices_are_reported_without_making_the_index_incomplete() {
    let mut state = State::new(vec![entry("C:\\w\\a.txt")]);
    state.finish_full_scan(finished(
        true,
        vec![Condition::info(
            code::SCAN_JOURNAL_UNAVAILABLE,
            "no journal",
        )],
    ));
    state.set_issue(
        "note",
        Some(Condition::info(
            code::SCAN_JOURNAL_CREATED,
            "journal created",
        )),
    );
    assert!(state.complete());
    let status = state.status();
    assert_eq!(status.warnings.len(), 2);
    assert!(status
        .conditions
        .iter()
        .all(|condition| condition.severity == Severity::Info));
}

#[test]
fn many_conditions_of_one_code_become_a_few_paths_and_a_count() {
    let many: Vec<Condition> = (0..1000).map(|i| denied(&format!("C:\\w\\{i}"))).collect();
    let mut state = State::new(Vec::new());
    state.finish_full_scan(denied_to(many));
    state.set_issue(
        "note",
        Some(Condition::info(
            code::SCAN_JOURNAL_UNAVAILABLE,
            "no journal",
        )),
    );
    let conditions = state.conditions();
    assert_eq!(conditions.len(), MAX_CONDITIONS_PER_CODE + 2);
    assert!(conditions[..MAX_CONDITIONS_PER_CODE]
        .iter()
        .all(|condition| condition.path.is_some() && condition.count == 1));
    let rest = &conditions[MAX_CONDITIONS_PER_CODE];
    assert_eq!(rest.code, code::SCAN_ACCESS_DENIED);
    assert_eq!(rest.severity, Severity::Warning);
    assert_eq!(rest.count as usize, 1000 - MAX_CONDITIONS_PER_CODE);
    assert_eq!(rest.path, None);
    assert_eq!(
        conditions.last().unwrap().code,
        code::SCAN_JOURNAL_UNAVAILABLE
    );
    assert!(!state.complete());
}

#[test]
fn conditions_beyond_the_limit_are_counted_instead_of_listed() {
    let codes: Vec<String> = (0..40).map(|i| format!("test.code_{i}")).collect();
    let many: Vec<Condition> = codes
        .iter()
        .map(|code| Condition::info(code, format!("notice {code}")))
        .collect();
    let mut state = State::new(Vec::new());
    state.finish_full_scan(finished(true, many));
    state.set_issue(
        PERSIST_ISSUE,
        Some(Condition::warning(
            code::STORE_WRITE_FAILED,
            "cannot persist",
        )),
    );
    let status = state.status();
    assert_eq!(status.conditions.len(), MAX_REPLY_CONDITIONS);
    assert_eq!(status.warnings.len(), MAX_REPLY_CONDITIONS);
    assert_eq!(status.conditions[0].code, code::STORE_WRITE_FAILED);
    let truncated = status.conditions.last().unwrap();
    assert_eq!(truncated.code, code::CONDITIONS_TRUNCATED);
    assert_eq!(truncated.count, 41 - (MAX_REPLY_CONDITIONS as u32 - 1));
    assert_eq!(truncated.severity, Severity::Info);
    assert_eq!(
        status.warnings.last().unwrap(),
        &format!("{} additional warnings omitted", truncated.count)
    );
}

fn no_journal(volume: &str) -> Condition {
    Condition::warning(
        code::SCAN_JOURNAL_UNAVAILABLE,
        format!("USN unavailable for {volume}; using watcher and periodic scans"),
    )
    .with_path(volume)
}

fn unit_scan(key: &str, conditions: Vec<Condition>) -> (String, UnitScan) {
    let scan = UnitScan {
        complete: true,
        conditions,
        ..UnitScan::default()
    };
    (key.to_owned(), scan)
}

fn scan_e(conditions: Vec<Condition>, unreadable: Vec<Condition>, indexed: &[&str]) -> FullScan {
    FullScan {
        index: new_index_cell(SearchIndex::new(
            indexed.iter().map(|path| entry(path)).collect(),
        )),
        unreadable,
        ..scan_of(&["/mnt/e"], conditions)
    }
}

fn units_c_and_e() -> State {
    let mut state = State::new(Vec::new());
    state.set_units(two_mounts());
    state
}

fn resolved(code: &str, subject: &str) -> Cleared {
    Cleared::Resolved {
        code: code.into(),
        subject: Some(subject.into()),
    }
}

fn readable(path: &str) -> Cleared {
    Cleared::Readable {
        code: code::SCAN_ACCESS_DENIED.into(),
        path: path.into(),
    }
}

#[test]
fn an_unchanged_rescan_of_a_unit_logs_nothing_again() {
    let mut state = units_c_and_e();
    let scan = || {
        scan_e(
            vec![no_journal("/mnt/e")],
            vec![denied("/mnt/e/private")],
            &[],
        )
    };
    let first = state.finish_full_scan(scan());
    assert_eq!(
        first.appeared,
        [no_journal("/mnt/e"), denied("/mnt/e/private")]
    );
    assert!(first.cleared.is_empty());
    assert_eq!(state.finish_full_scan(scan()), Changes::default());
}

#[test]
fn two_denials_reported_for_one_path_are_compared_as_the_one_kept() {
    let mut state = units_c_and_e();
    let entry_error = |name: &str| {
        Condition::warning(
            code::SCAN_ACCESS_DENIED,
            format!("cannot read an entry of /mnt/e/dir ({name}): Access is denied"),
        )
        .with_path("/mnt/e/dir")
    };
    let scan = || scan_e(Vec::new(), vec![entry_error("a"), entry_error("b")], &[]);
    let first = state.finish_full_scan(scan());
    assert_eq!(first.appeared, [entry_error("b")]);
    assert_eq!(state.finish_full_scan(scan()), Changes::default());
}

#[test]
fn a_partial_scan_settles_only_the_units_it_scanned() {
    let mut state = units_c_and_e();
    state.finish_full_scan(FullScan {
        whole: true,
        scanned: vec![
            unit_scan("/mnt/c", vec![no_journal("/mnt/c")]),
            unit_scan("/mnt/e", vec![no_journal("/mnt/e")]),
        ],
        unreadable: vec![denied("/mnt/c/w/private"), denied("/mnt/e/private")],
        ..finished(true, Vec::new())
    });
    let unplaced = Condition::warning(code::JOURNAL_UNPLACEABLE, "3 unplaced");
    state.set_issue(format!("{JOURNAL_ISSUE}/mnt/c"), Some(unplaced));

    let changes = state.finish_full_scan(scan_e(Vec::new(), Vec::new(), &["/mnt/e/private"]));
    assert!(changes.appeared.is_empty());
    assert_eq!(
        changes.cleared,
        [
            resolved(code::SCAN_JOURNAL_UNAVAILABLE, "/mnt/e"),
            readable("/mnt/e/private"),
        ]
    );
    assert_eq!(state.recovery(), [denied("/mnt/c/w/private")]);
    let codes: Vec<String> = state.conditions().into_iter().map(|c| c.code).collect();
    assert!(codes.contains(&code::JOURNAL_UNPLACEABLE.to_owned()));
}

#[test]
fn a_unit_whose_scan_is_withheld_settles_nothing() {
    let mut state = units_c_and_e();
    state.finish_full_scan(scan_e(
        vec![no_journal("/mnt/e")],
        vec![denied("/mnt/e/private")],
        &[],
    ));
    let changes = state.finish_full_scan(FullScan {
        awaiting: vec!["/mnt/e".into()],
        ..scan_e(Vec::new(), Vec::new(), &["/mnt/e/private"])
    });
    assert_eq!(changes, Changes::default());
}

#[test]
fn a_path_under_a_newly_denied_folder_is_not_said_to_be_readable() {
    let mut state = units_c_and_e();
    state.finish_full_scan(scan_e(Vec::new(), vec![denied("/mnt/e/parent/child")], &[]));
    let changes = state.finish_full_scan(scan_e(
        Vec::new(),
        vec![denied("/mnt/e/parent")],
        &["/mnt/e/parent/child"],
    ));
    assert_eq!(changes.appeared, [denied("/mnt/e/parent")]);
    assert!(changes.cleared.is_empty());
}

#[test]
fn a_denied_folder_that_becomes_a_listing_notice_is_a_change_not_a_recovery() {
    let mut state = units_c_and_e();
    state.finish_full_scan(scan_e(Vec::new(), vec![denied("/mnt/e/folder")], &[]));
    let listing = Condition {
        severity: Severity::Info,
        ..denied("/mnt/e/folder")
    };
    let changes = state.finish_full_scan(scan_e(
        vec![listing.clone()],
        Vec::new(),
        &["/mnt/e/folder"],
    ));
    assert_eq!(changes.appeared, [listing]);
    assert!(changes.cleared.is_empty());
}

#[test]
fn a_denied_path_the_scan_no_longer_finds_is_resolved_without_a_claim() {
    let mut state = units_c_and_e();
    state.finish_full_scan(scan_e(Vec::new(), vec![denied("/mnt/e/gone")], &[]));
    let changes = state.finish_full_scan(scan_e(Vec::new(), Vec::new(), &[]));
    assert_eq!(
        changes.cleared,
        [resolved(code::SCAN_ACCESS_DENIED, "/mnt/e/gone")]
    );
}

#[test]
fn roots_that_appear_resolve_the_no_roots_warning() {
    let mut state = State::new(Vec::new());
    let no_roots = Condition::warning(code::SCAN_NO_ROOTS, "no scan roots are configured");
    state.finish_full_scan(finished(false, vec![no_roots]));
    state.set_units(two_mounts()[1..].to_vec());
    let changes = state.finish_full_scan(FullScan {
        whole: true,
        ..scan_e(Vec::new(), Vec::new(), &[])
    });
    assert_eq!(
        changes.cleared,
        [Cleared::Resolved {
            code: code::SCAN_NO_ROOTS.into(),
            subject: None,
        }]
    );
}

#[test]
fn a_scan_resolves_unplaced_journal_entries_but_not_a_journal_reader() {
    let mut state = units_c_and_e();
    state.finish_full_scan(scan_e(Vec::new(), Vec::new(), &[]));
    let unplaced = Condition::warning(code::JOURNAL_UNPLACEABLE, "3 unplaced");
    let unread = Condition::error(code::JOURNAL_READ_FAILED, "gone");
    let set = |state: &mut State| {
        state.set_issue(format!("{JOURNAL_ISSUE}/mnt/e"), Some(unplaced.clone()));
        state.set_issue(format!("{JOURNAL_READ_ISSUE}/mnt/e"), Some(unread.clone()));
    };
    set(&mut state);
    let withheld = state.finish_full_scan(FullScan {
        awaiting: vec!["/mnt/e".into()],
        ..scan_e(Vec::new(), Vec::new(), &[])
    });
    assert!(withheld.cleared.is_empty());
    set(&mut state);
    let changes = state.finish_full_scan(scan_e(Vec::new(), Vec::new(), &[]));
    assert_eq!(changes.cleared, [Cleared::Issue("journal:/mnt/e".into())]);
    assert!(state.conditions().is_empty());
}

#[test]
fn only_new_conditions_are_grouped_for_the_log() {
    let mut state = units_c_and_e();
    let paths: Vec<String> = (0..20).map(|at| format!("/mnt/e/denied{at}")).collect();
    let all: Vec<Condition> = paths.iter().map(|path| denied(path)).collect();
    let first = state.finish_full_scan(scan_e(Vec::new(), all.clone(), &[]));
    assert_eq!(first.appeared.len(), 20);
    assert_eq!(aggregated(first.appeared.iter().collect()).len(), 9);
    let mut more = all;
    more.push(denied("/mnt/e/denied20"));
    let second = state.finish_full_scan(scan_e(Vec::new(), more, &[]));
    assert_eq!(second.appeared, [denied("/mnt/e/denied20")]);
}

#[test]
fn a_journal_record_about_a_file_that_stays_unreadable_logs_nothing_again() {
    let mut state = State::new(Vec::new());
    let file = Path::new("E:\\locked.txt");
    let record = |condition: Condition| {
        let mut delta = Delta::default();
        delta.remove(file);
        delta.issue(file, condition);
        delta.finish()
    };
    let first = state.apply_delta(record(denied("E:\\locked.txt")));
    assert_eq!(first.appeared, [denied("E:\\locked.txt")]);
    assert_eq!(
        state.apply_delta(record(denied("E:\\locked.txt"))),
        Changes::default()
    );
    let in_use = Condition::warning(code::SCAN_FAILED, "in use").with_path("E:\\locked.txt");
    let changed = state.apply_delta(record(in_use.clone()));
    assert_eq!(changed.appeared, [in_use]);
    assert!(changed.cleared.is_empty());
}

#[test]
fn a_rescan_of_a_newly_denied_parent_says_nothing_of_its_child() {
    let mut state = State::new(vec![entry("/mnt/e/parent/child")]);
    let mut delta = Delta::default();
    delta.issue(
        Path::new("/mnt/e/parent/child"),
        denied("/mnt/e/parent/child"),
    );
    state.apply_delta(delta.finish());

    let mut delta = Delta::default();
    delta.rescanned(Path::new("/mnt/e/parent"));
    delta.issue(Path::new("/mnt/e/parent"), denied("/mnt/e/parent"));
    let changes = state.apply_delta(delta.finish());
    assert_eq!(changes.appeared, [denied("/mnt/e/parent")]);
    assert!(changes.cleared.is_empty());
}

#[test]
fn only_a_path_the_delta_read_can_be_read_again() {
    let child = "/mnt/e/parent/child";
    let known = || {
        let mut state = State::new(vec![entry(child)]);
        let mut delta = Delta::default();
        delta.issue(Path::new(child), denied(child));
        state.apply_delta(delta.finish());
        state
    };

    let mut stale = known();
    let mut delta = Delta::default();
    delta.rescanned(Path::new("/mnt/e/parent"));
    delta.upsert(entry("/mnt/e/parent/other"));
    let changes = stale.apply_delta(delta.finish());
    assert_eq!(changes.cleared, [resolved(code::SCAN_ACCESS_DENIED, child)]);

    let mut retried = known();
    let mut delta = Delta::default();
    delta.upsert(entry(child));
    let changes = retried.apply_delta(delta.finish());
    assert_eq!(changes.cleared, [readable(child)]);
}

#[test]
fn a_summary_that_only_counts_more_of_the_same_logs_nothing_again() {
    let mut state = State::new(Vec::new());
    let first = "cannot read E:\\root\\1\\A: Access is denied";
    let summary = |count: u32| {
        let message = match count {
            1 => first.to_owned(),
            count => format!("{first} (and {} more)", count - 1),
        };
        Condition::warning(code::SCAN_ACCESS_DENIED, message)
            .with_path("E:\\root")
            .with_count(count)
    };
    let rescan = |condition: Condition| {
        let mut delta = Delta::default();
        delta.rescanned(Path::new("E:\\root"));
        delta.issue(Path::new("E:\\root"), condition);
        delta.finish()
    };
    state.apply_delta(rescan(summary(1)));
    assert_eq!(state.apply_delta(rescan(summary(2))), Changes::default());
    assert_eq!(state.recovery()[0].count, 2);
}

#[test]
fn a_count_that_alone_changes_is_stored_but_not_logged() {
    let mut state = State::new(Vec::new());
    let unplaced = |count: usize, volume: &str| {
        Condition::warning(
            code::JOURNAL_UNPLACEABLE,
            crate::changes::UNPLACEABLE.message(count, volume),
        )
        .with_count(count as u32)
    };
    let key = format!("{JOURNAL_ISSUE}e:/");
    assert!(state.set_issue(key.clone(), Some(unplaced(3, "E:\\"))));
    assert!(!state.set_issue(key.clone(), Some(unplaced(5, "E:\\"))));
    assert!(!state.set_issue(key.clone(), Some(unplaced(5, "E:\\"))));
    assert_eq!(state.conditions(), [unplaced(5, "E:\\")]);
    assert!(state.set_issue(key.clone(), Some(unplaced(5, "F:\\"))));
    assert!(state.set_issue(key, None));
}
