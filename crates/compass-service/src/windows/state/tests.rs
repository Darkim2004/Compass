use super::*;
use crate::test_support::entry;
use crate::windows::delta::Delta;
use compass_core::Entry;
use std::path::Path;

fn denied(path: &str) -> Condition {
    Condition::warning(
        code::SCAN_ACCESS_DENIED,
        format!("cannot scan {path}: Access is denied"),
    )
    .with_path(path)
}

/// A full scan of a state that has no units, which found `conditions`.
fn finished(complete: bool, conditions: Vec<Condition>) -> FullScan {
    FullScan {
        index: new_index_cell(SearchIndex::new(vec![entry("C:\\w\\a.txt")])),
        scanned: vec![(
            String::new(),
            UnitScan {
                complete,
                conditions,
            },
        )],
        whole: true,
        unreadable: Vec::new(),
        rescan_reason: None,
        awaiting: Vec::new(),
    }
}

/// The state as though a complete scan had been published.
fn scanned(state: &mut State) {
    state.scans.insert(
        String::new(),
        UnitScan {
            complete: true,
            conditions: Vec::new(),
        },
    );
}

/// A scan that covered everything but `unreadable`.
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
    let mut state = State::new(vec![entry("C:\\w\\a.txt"), entry("C:\\w\\b.txt")]);
    scanned(&mut state);
    assert!(state.complete());

    let mut delta = Delta::default();
    delta.issue(Path::new("C:\\w\\a.txt"), denied("C:\\w\\a.txt"));
    delta.issue(Path::new("C:\\w\\b.txt"), denied("C:\\w\\b.txt"));
    state.apply_delta(delta.finish());
    assert!(!state.complete());
    assert_eq!(state.conditions().len(), 2);

    let mut delta = Delta::default();
    delta.upsert(entry("C:\\W\\A.TXT"));
    state.apply_delta(delta.finish());
    assert_eq!(state.conditions(), vec![denied("C:\\w\\b.txt")]);

    let mut delta = Delta::default();
    delta.remove(Path::new("C:\\w"));
    state.apply_delta(delta.finish());
    assert!(state.complete());
    assert_eq!(state.index().len(), 0);
}

#[test]
fn only_reading_a_denied_folder_again_settles_it() {
    // Issue #51: a journal record about the folder reads its own
    // metadata, not what is in it.
    let folder = Entry {
        is_dir: true,
        ..entry("C:\\w\\private")
    };
    let mut state = State::new(vec![entry("C:\\w\\a.txt"), folder.clone()]);
    state.finish_full_scan(denied_to(vec![
        denied("C:\\w\\private"),
        denied("C:\\w\\private\\deeper"),
    ]));
    let mut delta = Delta::default();
    delta.upsert(folder.clone());
    state.apply_delta(delta.finish());
    assert!(!state.complete());
    assert_eq!(state.recovery().len(), 2);

    // Read again in full: everything under it is settled, and what is
    // still wrong is reported again.
    let mut delta = Delta::default();
    delta.rescanned(Path::new("C:\\w\\private"));
    delta.upsert(folder);
    delta.issue(Path::new("C:\\w\\private"), denied("C:\\w\\private"));
    state.apply_delta(delta.finish());
    assert_eq!(state.recovery(), [denied("C:\\w\\private")]);

    let mut delta = Delta::default();
    delta.rescanned(Path::new("C:\\w\\private"));
    state.apply_delta(delta.finish());
    assert!(state.complete());
}

#[test]
fn a_resumed_index_gets_its_unreadable_paths_back() {
    let mut state = State::loading();
    state.publish_cached(SearchIndex::new(vec![entry("C:\\w\\a.txt")]));
    state.resume(
        Some(42),
        vec![
            denied("C:\\w\\private"),
            // Not a path condition: dropped.
            Condition::warning(code::SCAN_ACCESS_DENIED, "no path"),
        ],
        &[String::new()],
    );
    state.set_issue(REPLAY_ISSUE, None);
    let response = state.query(&SearchRequest::default()).unwrap();
    // As incomplete as it was saved, but not indexing, and resumable.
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
    // Still incomplete: no scan has confirmed the cache yet.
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

    state.begin_full_scan();
    assert!(indexing(&state));
    state.finish_full_scan(denied_to(vec![denied("C:\\w\\private")]));
    // A folder that cannot be read: incomplete, but nothing is under way.
    let response = state.query(&SearchRequest::default()).unwrap();
    assert!(!response.complete && !response.indexing);
    assert_eq!(codes(&response.conditions), [code::SCAN_ACCESS_DENIED]);

    state.publish_partial(SearchIndex::new(Vec::new()));
    assert!(indexing(&state));
}

/// `complete` is: not indexing, the last scan complete, and no
/// condition of severity warning or above that is not the store's.
#[test]
fn completeness_is_derived_from_indexing_the_scan_and_the_conditions() {
    let path_issue = |state: &mut State| {
        let mut delta = Delta::default();
        delta.issue(Path::new("C:\\w\\x"), denied("C:\\w\\x"));
        state.apply_delta(delta.finish());
    };
    let notice = |state: &mut State| {
        state.set_issue(
            format!("{NON_UNICODE_NOTICE}c:"),
            Some(Condition::info(code::SCAN_NON_UNICODE, "skipped 2 entries")),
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
                            state.begin_full_scan();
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
                        // The relation, from the list itself.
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
    // A full scan does not settle the store's conditions.
    state.finish_full_scan(finished(true, Vec::new()));
    assert_eq!(state.conditions().len(), 2);
}

#[test]
fn only_conditions_a_scan_can_settle_ask_for_reconciliation() {
    let mut state = State::new(vec![entry("C:\\w\\a.txt")]);
    // No full scan has completed yet.
    assert!(state.needs_full_scan());
    scanned(&mut state);
    assert!(!state.needs_full_scan());

    // The store is retried on its own, and a replay is under way.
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
    // Notices describe policy, not a gap.
    state.set_issue(
        "non-unicode:c:",
        Some(Condition::info(code::SCAN_NON_UNICODE, "skipped 2 entries")),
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
    // A scan that could read everything but folders it was denied:
    // incomplete for searches, no reason to scan again, and the paths
    // are its recovery state.
    let mut state = State::new(Vec::new());
    state.finish_full_scan(FullScan {
        unreadable: vec![denied("C:\\w\\private"), denied("C:\\w\\b\\locked")],
        ..finished(
            true,
            vec![Condition::info(code::SCAN_NON_UNICODE, "skipped")],
        )
    });
    assert!(!state.complete() && !state.indexing());
    assert!(!state.needs_full_scan());
    assert_eq!(
        state.recovery(),
        [denied("C:\\w\\b\\locked"), denied("C:\\w\\private")]
    );
    assert_eq!(
        state.unreadable_paths(),
        [
            ("c:/w/b/locked".to_owned(), "C:\\w\\b\\locked".to_owned()),
            ("c:/w/private".to_owned(), "C:\\w\\private".to_owned()),
        ]
    );

    // The same from a delta, after a complete scan; reading the path
    // later settles it.
    let mut state = State::new(Vec::new());
    state.finish_full_scan(finished(true, Vec::new()));
    let mut delta = Delta::default();
    delta.issue(Path::new("C:\\w\\x"), denied("C:\\w\\x"));
    state.apply_delta(delta.finish());
    assert!(!state.complete() && !state.needs_full_scan());
    let mut delta = Delta::default();
    delta.upsert(entry("C:\\w\\x"));
    state.apply_delta(delta.finish());
    assert!(state.complete() && state.recovery().is_empty());

    // Anything else outstanding asks for a scan as before.
    let mut delta = Delta::default();
    delta.issue(Path::new("C:\\w\\y"), denied("C:\\w\\y"));
    state.apply_delta(delta.finish());
    state.set_issue(
        format!("{JOURNAL_ISSUE}c:"),
        Some(Condition::warning(code::JOURNAL_UNPLACEABLE, "3 unplaced")),
    );
    assert!(state.needs_full_scan());

    let mut state = State::new(Vec::new());
    state.finish_full_scan(FullScan {
        unreadable: vec![denied("C:\\w\\private")],
        ..finished(
            false,
            vec![Condition::warning(
                code::SCAN_FAILED,
                "cannot scan C:\\w\\busy",
            )],
        )
    });
    assert!(state.needs_full_scan());

    // An interrupted scan, or none yet, names no cause: due at once.
    let mut state = State::new(Vec::new());
    state.finish_full_scan(finished(false, Vec::new()));
    assert!(state.needs_full_scan());
}

/// Units `c:/` (root `C:\w`) and `e:/` (root `E:\`).
fn two_units() -> Vec<Unit> {
    let unit = |key: &str, volume: &str, root: &str| Unit {
        key: key.into(),
        volume: volume.into(),
        roots: vec![root.into()],
    };
    vec![unit("c:/", "C:\\", "C:\\w"), unit("e:/", "E:\\", "E:\\")]
}

/// A scan of the units `keys` only, which found `conditions` on each.
fn scan_of(keys: &[&str], conditions: Vec<Condition>) -> FullScan {
    FullScan {
        scanned: keys
            .iter()
            .map(|key| {
                let scan = UnitScan {
                    complete: true,
                    conditions: conditions.clone(),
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
    let units = two_units();
    let mut state = State::new(Vec::new());
    state.set_units(units.clone());
    state.finish_full_scan(FullScan {
        whole: true,
        index: new_index_cell(SearchIndex::new(vec![
            entry("C:\\w\\a.txt"),
            entry("E:\\b.txt"),
            entry("E:\\sub\\c.txt"),
        ])),
        ..scan_of(&["c:/", "e:/"], Vec::new())
    });
    let mut delta = Delta::default();
    let busy = Condition::warning(code::SCAN_FAILED, "busy").with_path("E:\\sub");
    delta.issue(Path::new("E:\\sub"), busy);
    state.apply_delta(delta.finish());
    state.set_issue(
        format!("{JOURNAL_READ_ISSUE}e:/"),
        Some(Condition::error(code::JOURNAL_READ_FAILED, "gone")),
    );
    assert_eq!(due_units(&state), ["e:/"]);
    // Its files known by ID, with no journal to say which volume that
    // is (one dropped before it left).
    let volume = {
        let mut index = write_index(&state.search);
        let volume = index.add_volume("E:\\", 5);
        index.add_name(volume, 10, 5, "sub", true);
        volume
    };

    // An automatic drive: gone without a trace, and nothing is due.
    assert_eq!(state.depart(&units[1], None, Vec::new()), 2);
    let paths: Vec<String> = state.index().active_entries().map(|e| e.path).collect();
    assert_eq!(paths, ["C:\\w\\a.txt"]);
    assert_eq!(state.index().file_count(volume), 0);
    assert!(state.due().is_empty());
    assert!(state.complete(), "{:?}", state.conditions());

    // A configured root: a warning that keeps the index incomplete and
    // is not due, not even by a full scan's settling.
    state.arrive(units[1].clone());
    state.finish_full_scan(FullScan {
        whole: true,
        ..scan_of(&["c:/", "e:/"], Vec::new())
    });
    let missing =
        Condition::warning(code::SCAN_DRIVE_MISSING, "E:\\ is not connected").with_path("E:\\");
    state.depart(&units[1], None, vec![missing]);
    assert!(state.due().is_empty());
    assert!(!state.complete());
    state.finish_full_scan(FullScan {
        whole: true,
        ..scan_of(&["c:/"], Vec::new())
    });
    let codes: Vec<String> = state.conditions().into_iter().map(|c| c.code).collect();
    assert_eq!(codes, [code::SCAN_DRIVE_MISSING]);
    // With no unit left there is still nothing to scan.
    state.depart(&units[0], None, Vec::new());
    assert!(state.due().is_empty());

    // Back: not missing any more, and to be scanned.
    state.arrive(units[1].clone());
    assert!(state.conditions().is_empty());
    assert_eq!(due_units(&state), ["e:/"]);
}

/// A unit whose drive changed while it was read is being indexed until
/// it leaves or a scan of it is published (issue #94).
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
    // A scan that ended unconfirmed again leaves it waiting.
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

#[test]
fn what_is_due_and_what_a_scan_settles_go_unit_by_unit() {
    let mut state = State::new(Vec::new());
    state.set_units(two_units());
    // Neither unit has been scanned.
    assert_eq!(due_units(&state), ["c:/", "e:/"]);
    state.finish_full_scan(FullScan {
        whole: true,
        ..scan_of(&["c:/", "e:/"], Vec::new())
    });
    assert!(state.due().is_empty() && state.complete());
    let full_scan = state.status().last_full_scan_unix;

    // Each kind of gap belongs to its unit: by path, by journal key, by
    // watched root.
    let mut delta = Delta::default();
    let busy = |path: &str| Condition::warning(code::SCAN_FAILED, "busy").with_path(path);
    delta.issue(Path::new("C:\\w\\busy"), busy("C:\\w\\busy"));
    delta.issue(Path::new("E:\\denied"), denied("E:\\denied"));
    state.apply_delta(delta.finish());
    assert_eq!(due_units(&state), ["c:/"]);
    state.set_issue(
        format!("{JOURNAL_READ_ISSUE}e:/"),
        Some(Condition::error(code::JOURNAL_READ_FAILED, "gone")),
    );
    assert_eq!(due_units(&state), ["c:/", "e:/"]);
    state.set_issue(
        format!("{WATCH_ISSUE}e:/"),
        Some(Condition::warning(code::WATCH_UNAVAILABLE, "cannot watch")),
    );
    state.set_issue(
        format!("{JOURNAL_ISSUE}c:/"),
        Some(Condition::warning(code::JOURNAL_UNPLACEABLE, "3 unplaced")),
    );
    // What belongs to no unit makes every unit due.
    state.set_issue(
        format!("{JOURNAL_ISSUE}f:/"),
        Some(Condition::warning(code::JOURNAL_UNPLACEABLE, "elsewhere")),
    );
    assert!(state.due().all);
    state.set_issue(format!("{JOURNAL_ISSUE}f:/"), None);

    // A scan of `e:/` settles what is on it and leaves `c:/` as it was;
    // the watch is re-evaluated by the watcher, not by the scan.
    state.finish_full_scan(scan_of(&["e:/"], Vec::new()));
    assert_eq!(due_units(&state), ["c:/", "e:/"]);
    state.set_issue(format!("{WATCH_ISSUE}e:/"), None);
    assert_eq!(due_units(&state), ["c:/"]);
    assert_eq!(state.recovery(), []);
    let codes: Vec<String> = state.conditions().into_iter().map(|c| c.code).collect();
    assert_eq!(codes, [code::JOURNAL_UNPLACEABLE, code::SCAN_FAILED]);
    // It is not a full scan.
    assert_eq!(state.status().last_full_scan_unix, full_scan);

    // What a scan of a unit finds is that unit's until it is scanned again.
    state.finish_full_scan(scan_of(
        &["c:/"],
        vec![Condition::warning(
            code::SCAN_FAILED,
            "metadata unavailable",
        )],
    ));
    assert_eq!(due_units(&state), ["c:/"]);
    assert!(!state.complete());
    state.finish_full_scan(scan_of(&["e:/"], Vec::new()));
    assert_eq!(due_units(&state), ["c:/"]);
    state.finish_full_scan(scan_of(&["c:/"], Vec::new()));
    assert!(state.due().is_empty() && state.complete());
}

#[test]
fn a_resumed_unit_is_complete_and_one_not_yet_scanned_is_not() {
    let mut state = State::loading();
    state.set_units(two_units());
    state.publish_cached(SearchIndex::new(vec![entry("C:\\w\\a.txt")]));
    state.resume(Some(42), vec![denied("C:\\w\\private")], &["c:/".into()]);
    state.set_issue(REPLAY_ISSUE, None);
    // `e:/` is still to be scanned.
    assert_eq!(due_units(&state), ["e:/"]);
    assert!(!state.complete());
    state.begin_full_scan();
    state.finish_full_scan(scan_of(&["e:/"], Vec::new()));
    assert!(state.due().is_empty());
    // The resumed unit's denied path is still there; only it is missing.
    assert_eq!(state.recovery(), [denied("C:\\w\\private")]);
    assert!(!state.complete() && !state.indexing());
    assert_eq!(state.status().last_full_scan_unix, Some(42));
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
            code::SCAN_NON_UNICODE,
            "skipped 1 entry with a non-Unicode name",
        )],
    ));
    state.set_issue(
        "non-unicode:c:",
        Some(Condition::info(
            code::SCAN_NON_UNICODE,
            "skipped 2 changed entries",
        )),
    );
    let mut delta = Delta::default();
    delta.notice(
        Path::new("C:\\w"),
        Condition::info(code::SCAN_NON_UNICODE, "skipped an entry under C:\\w"),
    );
    state.apply_delta(delta.finish());
    assert!(state.complete());
    let status = state.status();
    assert_eq!(status.warnings.len(), 3);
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
        "non-unicode:c:",
        Some(Condition::info(code::SCAN_NON_UNICODE, "skipped")),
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
    // Info comes after the warnings.
    assert_eq!(conditions.last().unwrap().code, code::SCAN_NON_UNICODE);
    assert!(!state.complete());
}

#[test]
fn conditions_beyond_the_limit_are_counted_instead_of_listed() {
    // Forty distinct codes: none aggregates, so the reply bound applies.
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
    // The warning comes first, whatever its source.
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
