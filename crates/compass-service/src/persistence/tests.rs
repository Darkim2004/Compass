use super::*;
use crate::state::{read_index, State};
use crate::test_support::entry;
use crate::test_support::TempDir;
use compass_core::Entry;
use std::sync::{Arc, RwLock};

static NO_UNITS: UnitNotes = BTreeMap::new();

fn notes() -> Notes<'static> {
    Notes {
        units: &NO_UNITS,
        full_scan_unix: None,
        recovery: &[],
    }
}

#[test]
fn a_unit_that_cannot_be_parked_is_kept_unless_it_departed() {
    let note = UnitNote {
        scope: "e".into(),
        resumable: true,
        volume: None,
        scanned_unix: None,
    };
    let checkpoint = Checkpoint {
        volume: "/mnt/e".into(),
        root_id: 5,
        journal_id: 2,
        next_usn: 64,
        renames: Vec::new(),
    };
    let mut persistence = Persistence::new(Store::in_memory().unwrap());
    let units = UnitNotes::from([("/mnt/e".to_owned(), note.clone())]);
    persistence.save_for_test(
        vec![entry("/mnt/e/a.txt")],
        std::slice::from_ref(&checkpoint),
        &units,
    );
    let roots = [PathBuf::from("/mnt/e")];
    assert!(!persistence.park_unit_keeping("/mnt/e", &roots, &note, 1_800_000_000, &[]));
    assert!(persistence.is_kept("/mnt/e"));
    let as_saved = |persistence: &mut Persistence| {
        let saved = persistence.saved().unwrap();
        assert_eq!(saved.units.get("/mnt/e"), Some(&note));
        assert_eq!(saved.checkpoints, std::slice::from_ref(&checkpoint));
        let mut paths: Vec<String> = persistence
            .store()
            .unwrap()
            .load_entries()
            .unwrap()
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        paths.sort();
        paths
    };
    assert_eq!(as_saved(&mut persistence), ["/mnt/e/a.txt"]);

    let other = UnitNotes::from([(
        "/mnt/c".to_owned(),
        UnitNote {
            scope: "c".into(),
            resumable: false,
            volume: None,
            scanned_unix: None,
        },
    )]);
    persistence
        .replace_all(
            &SearchIndex::new(vec![entry("/mnt/c/b.txt")]),
            &mut [],
            &Notes {
                units: &other,
                ..notes()
            },
            &[],
        )
        .unwrap();
    assert_eq!(as_saved(&mut persistence), ["/mnt/c/b.txt", "/mnt/e/a.txt"]);
    assert!(persistence.saved().unwrap().units.contains_key("/mnt/c"));

    persistence.fail("cannot persist index updates; will retry: test".into());
    persistence.failing.as_mut().unwrap().retry_at = Instant::now();
    persistence.retry_snapshot(&loading(), &mut [], &[], |_, _| UnitNotes::new());
    assert!(!persistence.dirty());
    assert_eq!(as_saved(&mut persistence), ["/mnt/e/a.txt"]);

    assert!(!persistence.park_unit("/mnt/e", &roots, &note, 1_800_000_000));
    assert!(!persistence.is_kept("/mnt/e"));
    assert!(persistence.saved().unwrap().units.is_empty());
    persistence
        .replace_all(&SearchIndex::default(), &mut [], &notes(), &[])
        .unwrap();
    assert!(persistence.saved().unwrap().checkpoints.is_empty());
    assert!(persistence
        .store()
        .unwrap()
        .load_entries()
        .unwrap()
        .is_empty());
}

#[test]
fn a_kept_unit_followed_by_a_journal_is_saved_live() {
    let note = UnitNote {
        scope: "e".into(),
        resumable: true,
        volume: None,
        scanned_unix: None,
    };
    let mut persistence = Persistence::new(Store::in_memory().unwrap());
    let units = UnitNotes::from([("/mnt/e".to_owned(), note.clone())]);
    persistence.save_for_test(
        vec![entry("/mnt/e/old.txt")],
        &[Checkpoint {
            volume: "/mnt/e".into(),
            root_id: 5,
            journal_id: 2,
            next_usn: 64,
            renames: Vec::new(),
        }],
        &units,
    );
    let unit = Unit {
        key: "/mnt/e".into(),
        volume: PathBuf::from("/mnt/e"),
        roots: vec![PathBuf::from("/mnt/e")],
    };
    persistence.keep(&unit, &[]);
    let mut journals = vec![VolumeJournal::new(
        PathBuf::from("/mnt/e"),
        compass_windows::UsnCursor {
            journal_id: 2,
            next_usn: 512,
        },
        crate::volume::VolumeTree::new(PathBuf::from("/mnt/e"), 5),
    )];
    persistence.fail("cannot persist index updates; will retry: test".into());
    persistence.failing.as_mut().unwrap().retry_at = Instant::now();
    let shared = loading();
    shared
        .write()
        .unwrap()
        .publish_cached(SearchIndex::new(vec![entry("/mnt/e/new.txt")]));
    persistence.retry_snapshot(&shared, &mut journals, &[], |_, _| units.clone());
    assert!(!persistence.dirty());
    assert!(!persistence.is_kept("/mnt/e"));
    let saved = persistence.saved().unwrap();
    assert_eq!(saved.checkpoints[0].next_usn, 512);
    let paths: Vec<String> = persistence
        .store()
        .unwrap()
        .load_entries()
        .unwrap()
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    assert_eq!(paths, ["/mnt/e/new.txt"]);
}

#[test]
fn a_unit_note_without_a_volume_identity_or_a_scan_time_reads_as_unknown() {
    let old: UnitNotes =
        serde_json::from_str(r#"{"e:":{"scope":"format 3","resumable":true}}"#).unwrap();
    assert_eq!(
        old["e:"],
        UnitNote {
            scope: "format 3".into(),
            resumable: true,
            volume: None,
            scanned_unix: None,
        }
    );
    assert_eq!(
        encode_units(&old),
        r#"{"e:":{"scope":"format 3","resumable":true}}"#
    );
    let mut known = old.clone();
    known.get_mut("e:").unwrap().volume = Some(Fingerprint {
        guid: "\\\\?\\Volume{e}\\".into(),
        serial: 7,
    });
    known.get_mut("e:").unwrap().scanned_unix = Some(1_800_000_000);
    let back: UnitNotes = serde_json::from_str(&encode_units(&known)).unwrap();
    assert_eq!(back, known);
}

#[cfg(windows)]
#[test]
fn a_parked_unit_leaves_the_store_and_comes_back_with_its_note() {
    let temp = TempDir::new();
    let mut persistence = Persistence::at(temp.0.join("index.db"));
    let index = SearchIndex::new(vec![entry("C:\\a.txt"), entry("D:\\w\\b.txt")]);
    let names = |visit: &mut NameVisitor<'_>| visit(10, 5, "w", true);
    let image = |volume: &str, journal_id| VolumeImage {
        checkpoint: Checkpoint {
            volume: volume.into(),
            root_id: 5,
            journal_id,
            next_usn: 64,
            renames: Vec::new(),
        },
        names: &names,
    };
    let note = UnitNote {
        scope: "d".into(),
        resumable: true,
        volume: Some(Fingerprint {
            guid: "\\\\?\\Volume{0000000d-0000-0000-0000-000000000000}\\".into(),
            serial: 0xd,
        }),
        scanned_unix: None,
    };
    let units = UnitNotes::from([
        ("c:".to_owned(), note.clone()),
        ("d:".to_owned(), note.clone()),
    ]);
    persistence
        .store()
        .unwrap()
        .save_index(
            &index,
            &[image("c:", 1), image("d:", 2)],
            &[(UNITS, &encode_units(&units))],
        )
        .unwrap();
    assert!(persistence.saved().is_some());

    let roots = [PathBuf::from("D:\\")];
    assert!(persistence.park_unit("d:", &roots, &note, 1_800_000_000));
    let stored = |persistence: &mut Persistence| -> Vec<String> {
        let store = persistence.store().unwrap();
        store
            .load_entries()
            .unwrap()
            .into_iter()
            .map(|e| e.path)
            .collect()
    };
    assert_eq!(stored(&mut persistence), ["C:\\a.txt"]);
    assert_eq!(persistence.saved().unwrap().units.len(), 1);
    let fingerprint = note.volume.as_ref();
    let now = 1_800_000_000;
    let other = Fingerprint {
        guid: "\\\\?\\Volume{0000000e-0000-0000-0000-000000000000}\\".into(),
        serial: 0xe,
    };
    assert!(persistence.find_parked("d:", 2, None, now).is_none());
    assert!(persistence
        .find_parked("d:", 2, Some(&other), now)
        .is_none());
    assert!(persistence.find_parked("f:", 9, fingerprint, now).is_some());
    let parked = persistence
        .find_parked("d:", 2, fingerprint, now)
        .expect("parked");
    assert_eq!(parked.note, note);
    assert_eq!(parked.departed_unix, 1_800_000_000);
    assert_eq!(parked.checkpoint.next_usn, 64);

    persistence.unpark(&parked, &roots, "d:", &note).unwrap();
    assert!(parked.path.exists());
    parked::remove(&parked.path);
    assert_eq!(stored(&mut persistence), ["C:\\a.txt", "D:\\w\\b.txt"]);
    let saved = persistence.saved().unwrap();
    assert_eq!(saved.units.get("d:"), Some(&note));
    assert!(saved.checkpoints.iter().any(|saved| saved.volume == "d:"));
    let mut back = Vec::new();
    persistence
        .entries_under(&roots, |entry| {
            back.push(entry.path);
            true
        })
        .unwrap();
    assert_eq!(back, ["D:\\w\\b.txt"]);

    assert!(persistence.park_unit("d:", &roots, &note, now));
    let parked = persistence.find_parked("f:", 9, fingerprint, now).unwrap();
    let on_f = UnitNote {
        scope: "f".into(),
        ..note.clone()
    };
    persistence
        .unpark(&parked, &[PathBuf::from("F:\\")], "f:", &on_f)
        .unwrap();
    assert_eq!(stored(&mut persistence), ["C:\\a.txt", "F:\\w\\b.txt"]);
    let saved = persistence.saved().unwrap();
    assert_eq!(saved.units.get("f:"), Some(&on_f));
    assert!(!saved.units.contains_key("d:"));
    let volumes: Vec<&str> = saved
        .checkpoints
        .iter()
        .map(|c| c.volume.as_str())
        .collect();
    assert_eq!(volumes, ["c:", "f:"]);

    assert!(persistence.park_unit("f:", &[PathBuf::from("F:\\")], &on_f, now));
    let folder = persistence.parked_folder().unwrap();
    let first = persistence.find_parked("f:", 7, fingerprint, now).unwrap();
    let older = folder.join(parked::file_name("d:", 2));
    std::fs::copy(&first.path, &older).unwrap();
    assert!(persistence.find_parked("f:", 7, fingerprint, now).is_none());
    persistence
        .unpark(&first, &[PathBuf::from("F:\\")], "f:", &on_f)
        .unwrap();
    assert!(persistence.park_unit("f:", &[PathBuf::from("F:\\")], &on_f, now));
    let left = parked::list(&folder);
    assert_eq!(left.len(), 1);
    assert_ne!(left[0].path, older);

    assert!(persistence
        .unpark(&left[0], &[PathBuf::from("F:\\")], "f:", &on_f)
        .is_ok());
    parked::remove(&left[0].path);
    persistence.fail("test".into());
    assert!(!persistence.park_unit("f:", &roots, &note, now));
    assert!(persistence.find_parked("f:", 7, fingerprint, now).is_none());
}

#[test]
fn a_unit_not_indexed_any_more_is_never_published() {
    let temp = TempDir::new();
    let path = temp.0.join("index.db");
    let index = SearchIndex::new(vec![
        entry("/mnt/c/a.txt"),
        entry("/mnt/c/mnt/vol/c.txt"),
        entry("/mnt/z/w/b.txt"),
    ]);
    let names = |visit: &mut NameVisitor<'_>| visit(10, 5, "w", true);
    let image = |volume: &str| VolumeImage {
        checkpoint: Checkpoint {
            volume: volume.into(),
            root_id: 5,
            journal_id: 1,
            next_usn: 64,
            renames: Vec::new(),
        },
        names: &names,
    };
    let note = |resumable| UnitNote {
        scope: "test".into(),
        resumable,
        volume: None,
        scanned_unix: None,
    };
    let units = UnitNotes::from([
        ("/mnt/c".to_owned(), note(true)),
        ("/mnt/c/mnt/vol".to_owned(), note(false)),
        ("/mnt/z".to_owned(), note(false)),
    ]);
    Persistence::at(path.clone())
        .store()
        .unwrap()
        .save_index(
            &index,
            &[image("/mnt/c"), image("/mnt/z")],
            &[(UNITS, &encode_units(&units))],
        )
        .unwrap();
    let indexed = [Unit {
        key: "/mnt/c".into(),
        volume: PathBuf::from("/mnt/c"),
        roots: vec![PathBuf::from("/mnt/c")],
    }];

    let shared = loading();
    let mut persistence = Persistence::at(path.clone());
    let resuming = BTreeSet::from(["/mnt/c".to_owned()]);
    assert!(persistence.load_into(&shared, &indexed, &mut resuming.clone(), |_| true, || true));
    let published = |shared: &SharedState| -> Vec<String> {
        let state = shared.read().unwrap();
        let mut paths: Vec<String> = read_index(&state.index_cell())
            .active_entries()
            .map(|entry| entry.path)
            .collect();
        paths.sort();
        paths
    };
    assert_eq!(published(&shared), ["/mnt/c/a.txt", "/mnt/c/mnt/vol/c.txt"]);
    let saved = persistence.saved().unwrap();
    assert_eq!(
        saved.units.keys().collect::<Vec<_>>(),
        ["/mnt/c", "/mnt/c/mnt/vol"]
    );
    assert_eq!(
        saved
            .checkpoints
            .iter()
            .map(|saved| saved.volume.as_str())
            .collect::<Vec<_>>(),
        ["/mnt/c"]
    );

    drop(persistence);
    let again = loading();
    assert!(Persistence::at(path.clone()).load_into(
        &again,
        &indexed,
        &mut resuming.clone(),
        |_| true,
        || true
    ));
    assert_eq!(published(&again), ["/mnt/c/a.txt", "/mnt/c/mnt/vol/c.txt"]);

    let changed = loading();
    let mut asked = resuming.clone();
    assert!(Persistence::at(path.clone()).load_into(
        &changed,
        &indexed,
        &mut asked,
        |_| false,
        || true
    ));
    assert_eq!(published(&changed), Vec::<String>::new());
    assert!(asked.is_empty());

    let scanned = loading();
    assert!(Persistence::at(path).load_into(
        &scanned,
        &indexed,
        &mut BTreeSet::new(),
        |_| true,
        || true
    ));
    assert_eq!(published(&scanned), Vec::<String>::new());
}

#[test]
fn nothing_is_published_of_a_unit_that_is_not_resumed() {
    let temp = TempDir::new();
    let path = temp.0.join("index.db");
    save(&path, &[entry("/mnt/c/a.txt"), entry("/mnt/z/w/b.txt")]);
    let shared = loading();
    let mut persistence = Persistence::at(path);
    assert!(persistence.load_into(&shared, &drive().0, &mut BTreeSet::new(), |_| true, || true));
    let state = shared.read().unwrap();
    assert_eq!(read_index(&state.index_cell()).len(), 0);
    assert!(state.status().conditions.is_empty());
    drop(state);
    assert_eq!(
        persistence.store().unwrap().load_entries().unwrap().len(),
        2
    );
}

fn resumed() -> BTreeSet<String> {
    BTreeSet::from(["/mnt/c".to_owned()])
}

fn drive() -> (Vec<Unit>, UnitNotes) {
    let unit = Unit {
        key: "/mnt/c".into(),
        volume: PathBuf::from("/mnt/c"),
        roots: vec![PathBuf::from("/mnt/c")],
    };
    let note = UnitNote {
        scope: "test".into(),
        resumable: true,
        volume: None,
        scanned_unix: None,
    };
    (vec![unit], BTreeMap::from([("/mnt/c".to_owned(), note)]))
}

fn journal_on(volume: &str) -> VolumeJournal {
    VolumeJournal::new(
        PathBuf::from(volume),
        compass_windows::UsnCursor {
            journal_id: 2,
            next_usn: 64,
        },
        crate::volume::VolumeTree::new(PathBuf::from(volume), 5),
    )
}

fn loading() -> SharedState {
    Arc::new(RwLock::new(State::loading()))
}

fn save(path: &Path, entries: &[Entry]) {
    Store::open(path).unwrap().save_entries(entries).unwrap();
}

fn persist_warnings(shared: &SharedState) -> Vec<String> {
    shared.read().unwrap().status().warnings
}

fn store_codes(shared: &SharedState) -> Vec<String> {
    shared
        .read()
        .unwrap()
        .status()
        .conditions
        .into_iter()
        .map(|condition| condition.code)
        .filter(|code| code.starts_with("store."))
        .collect()
}

#[test]
fn retries_back_off_and_a_lasting_failure_becomes_an_error() {
    assert_eq!(retry_delay(1), PERSIST_RETRY_FIRST);
    assert_eq!(retry_delay(2), PERSIST_RETRY_FIRST * 2);
    assert_eq!(retry_delay(4), PERSIST_RETRY_FIRST * 8);
    assert_eq!(
        retry_delay(5),
        PERSIST_RETRY_MAX.min(PERSIST_RETRY_FIRST * 16)
    );
    assert_eq!(retry_delay(u32::MAX), PERSIST_RETRY_MAX);
    let attempts_before_escalation = (1..)
        .scan(Duration::ZERO, |elapsed, attempt| {
            *elapsed += retry_delay(attempt);
            (*elapsed < PERSIST_ESCALATION).then_some(attempt)
        })
        .count();
    assert!(
        attempts_before_escalation >= 5,
        "{attempts_before_escalation}"
    );

    let shared = loading();
    let mut persistence = Persistence::new(Store::in_memory().unwrap());
    persistence.fail("cannot persist index updates; will retry: disk full".into());
    persistence.fail("cannot persist index updates; will retry: disk full".into());
    let failing = persistence.failing.as_ref().unwrap();
    assert_eq!(failing.attempts, 2);
    assert!(failing.retry_at >= Instant::now() + PERSIST_RETRY_FIRST);
    persistence.report(&mut shared.write().unwrap());
    let severity = |shared: &SharedState| {
        shared
            .read()
            .unwrap()
            .status()
            .conditions
            .iter()
            .find(|condition| condition.code == code::STORE_WRITE_FAILED)
            .map(|condition| condition.severity)
    };
    assert_eq!(severity(&shared), Some(compass_core::Severity::Warning));

    let since = Instant::now()
        .checked_sub(PERSIST_ESCALATION + Duration::from_secs(1))
        .unwrap();
    persistence.failing.as_mut().unwrap().since = since;
    persistence.report(&mut shared.write().unwrap());
    assert_eq!(severity(&shared), Some(compass_core::Severity::Error));

    persistence
        .replace_all(&SearchIndex::default(), &mut [], &notes(), &[])
        .unwrap();
    persistence.report(&mut shared.write().unwrap());
    assert_eq!(severity(&shared), None);
    assert!(!persistence.dirty());
}

#[test]
fn a_healthy_cache_is_published_and_clears_the_loading_condition() {
    let dir = TempDir::new();
    let path = dir.0.join("index.db");
    save(
        &path,
        &[entry("/mnt/c/a/one.txt"), entry("/mnt/c/a/two.txt")],
    );
    let shared = loading();
    assert_eq!(persist_warnings(&shared).len(), 1, "loading is reported");
    let mut persistence = Persistence::at(path.clone());
    assert!(persistence.load_into(&shared, &drive().0, &mut resumed(), |_| true, || true));
    let status = shared.read().unwrap().status();
    assert_eq!(status.indexed_entries, 2);
    assert!(status.warnings.is_empty(), "{:?}", status.warnings);
    assert!(!with_suffix(&path, ".bad").exists());
}

#[test]
fn a_corrupt_cache_is_set_aside_and_rebuilt() {
    let dir = TempDir::new();
    let path = dir.0.join("index.db");
    let bad = with_suffix(&path, ".bad");
    std::fs::write(&path, vec![0x5a; 8192]).unwrap();
    std::fs::write(&bad, b"older").unwrap();
    std::fs::write(with_suffix(&path, "-wal"), b"stale log").unwrap();

    let shared = loading();
    let mut persistence = Persistence::at(path.clone());
    assert!(persistence.load_into(&shared, &drive().0, &mut resumed(), |_| true, || true));
    let status = shared.read().unwrap().status();
    assert_eq!(status.indexed_entries, 0);
    assert_eq!(store_codes(&shared), [code::STORE_CORRUPT]);
    assert_eq!(std::fs::read(&bad).unwrap(), vec![0x5a; 8192]);

    persistence
        .replace_all(
            &SearchIndex::new(vec![entry("/mnt/c/a/fresh.txt")]),
            &mut [],
            &notes(),
            &[],
        )
        .unwrap();
    persistence.report(&mut shared.write().unwrap());
    assert!(store_codes(&shared).is_empty());
    drop(persistence);
    let reloaded = loading();
    assert!(Persistence::at(path).load_into(
        &reloaded,
        &drive().0,
        &mut resumed(),
        |_| true,
        || true
    ));
    assert_eq!(reloaded.read().unwrap().status().indexed_entries, 1);
}

#[test]
fn a_cache_from_a_newer_version_is_set_aside_and_rebuilt() {
    let dir = TempDir::new();
    let path = dir.0.join("index.db");
    save(&path, &[entry("/mnt/c/a/from-the-future.txt")]);
    mark_as_newer_schema(&path);

    let shared = loading();
    let mut persistence = Persistence::at(path.clone());
    assert!(persistence.load_into(&shared, &drive().0, &mut resumed(), |_| true, || true));
    let status = shared.read().unwrap().status();
    assert_eq!(status.indexed_entries, 0);
    assert_eq!(store_codes(&shared), [code::STORE_CORRUPT]);
    assert!(with_suffix(&path, ".bad").exists());
    persistence
        .replace_all(
            &SearchIndex::new(vec![entry("/mnt/c/a/rebuilt.txt")]),
            &mut [],
            &notes(),
            &[],
        )
        .unwrap();
}

fn mark_as_newer_schema(path: &Path) {
    drop(Store::open(path).unwrap());
    assert!(!with_suffix(path, "-wal").exists());
    let mut bytes = std::fs::read(path).unwrap();
    let newer = (compass_core::SCHEMA_VERSION + 1) as u32;
    bytes[60..64].copy_from_slice(&newer.to_be_bytes());
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn a_cache_that_cannot_be_opened_for_other_reasons_is_left_alone_and_retried() {
    let dir = TempDir::new();
    let path = dir.0.join("index.db");
    std::fs::create_dir(&path).unwrap();
    std::fs::write(path.join("keep.txt"), b"untouched").unwrap();

    let shared = loading();
    let mut persistence = Persistence::at(path.clone());
    assert!(persistence.load_into(&shared, &drive().0, &mut resumed(), |_| true, || true));
    let warnings = persist_warnings(&shared);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("cannot load the cached index"));
    assert!(path.join("keep.txt").exists());
    assert!(!with_suffix(&path, ".bad").exists());
    assert!(persistence.dirty());

    let mut delta = Delta::default();
    delta.upsert(entry("/mnt/c/a/live.txt"));
    commit_delta(&shared, &mut persistence, delta, &mut [], &[], "/mnt/c");
    assert_eq!(shared.read().unwrap().status().indexed_entries, 1);

    std::fs::remove_dir_all(&path).unwrap();
    persistence.failing.as_mut().unwrap().retry_at = Instant::now();
    persistence.retry_snapshot(&shared, &mut [], &[], |_, _| UnitNotes::new());
    assert!(!persistence.dirty());
    assert!(persist_warnings(&shared).is_empty());
    drop(persistence);
    let reloaded = loading();
    assert!(Persistence::at(path).load_into(
        &reloaded,
        &drive().0,
        &mut resumed(),
        |_| true,
        || true
    ));
    assert_eq!(reloaded.read().unwrap().status().indexed_entries, 1);
}

#[test]
fn denied_paths_are_saved_as_recovery_state_and_keep_the_index_resumable() {
    let denied = |path: &str| {
        Condition::warning(
            code::SCAN_ACCESS_DENIED,
            format!("{path}: Access is denied"),
        )
        .with_path(path)
    };
    let dir = TempDir::new();
    let path = dir.0.join("index.db");
    let shared: SharedState = Arc::new(RwLock::new(State::new(Vec::new())));
    let (units, saved_units) = drive();
    let resumable =
        |persistence: &mut Persistence| persistence.saved().unwrap().units["/mnt/c"].resumable;
    let mut persistence = Persistence::at(path.clone());
    persistence
        .replace_all(
            &SearchIndex::new(vec![entry("/mnt/c/a/one.txt")]),
            &mut [journal_on("/mnt/c")],
            &Notes {
                units: &saved_units,
                recovery: &[denied("/mnt/c/a/private")],
                ..notes()
            },
            &units,
        )
        .unwrap();
    assert_eq!(
        persistence.saved().unwrap().recovery,
        [denied("/mnt/c/a/private")]
    );

    let mut delta = Delta::default();
    delta.issue(Path::new("/mnt/c/a/locked"), denied("/mnt/c/a/locked"));
    commit_delta(&shared, &mut persistence, delta, &mut [], &units, "/mnt/c");
    assert!(resumable(&mut persistence));
    assert_eq!(
        persistence.saved().unwrap().recovery,
        [denied("/mnt/c/a/locked"), denied("/mnt/c/a/private")]
    );
    let mut delta = Delta::default();
    delta.issue(
        Path::new("/mnt/c/a/busy"),
        Condition::warning(code::SCAN_FAILED, "busy").with_path("/mnt/c/a/busy"),
    );
    commit_delta(&shared, &mut persistence, delta, &mut [], &units, "/mnt/c");
    assert!(!resumable(&mut persistence));
    persistence
        .units
        .as_mut()
        .unwrap()
        .get_mut("/mnt/c")
        .unwrap()
        .resumable = true;
    let mut delta = Delta::default();
    delta.issue(
        Path::new("/mnt/d/busy"),
        Condition::warning(code::SCAN_FAILED, "busy").with_path("/mnt/d/busy"),
    );
    commit_delta(&shared, &mut persistence, delta, &mut [], &units, "/mnt/c");
    assert!(!resumable(&mut persistence));

    let folder = Entry {
        is_dir: true,
        ..entry("/mnt/c/a/locked")
    };
    let mut delta = Delta::default();
    delta.upsert(folder.clone());
    commit_delta(&shared, &mut persistence, delta, &mut [], &units, "/mnt/c");
    assert_eq!(
        persistence.saved().unwrap().recovery,
        [denied("/mnt/c/a/locked"), denied("/mnt/c/a/private")]
    );
    assert_eq!(
        shared.read().unwrap().recovery(),
        [denied("/mnt/c/a/locked")]
    );

    let mut delta = Delta::default();
    delta.rescanned(Path::new("/mnt/c/a/locked"));
    delta.upsert(folder);
    commit_delta(&shared, &mut persistence, delta, &mut [], &units, "/mnt/c");
    assert_eq!(
        persistence.saved().unwrap().recovery,
        [denied("/mnt/c/a/private")]
    );
    assert!(shared.read().unwrap().recovery().is_empty());
    drop(persistence);

    let reloaded = loading();
    let mut persistence = Persistence::at(path);
    let mut resuming = units.iter().map(|unit| unit.key.clone()).collect();
    assert!(persistence.load_into(&reloaded, &units, &mut resuming, |_| true, || true));
    assert_eq!(
        persistence.saved().unwrap().recovery,
        [denied("/mnt/c/a/private")]
    );
}

#[test]
fn something_outstanding_on_one_unit_keeps_only_that_unit_from_being_resumed() {
    let (mut units, mut saved) = drive();
    units.push(Unit {
        key: "/mnt/e".into(),
        volume: PathBuf::from("/mnt/e"),
        roots: vec![PathBuf::from("/mnt/e")],
    });
    saved.insert("/mnt/e".into(), saved["/mnt/c"].clone());
    let shared: SharedState = Arc::new(RwLock::new(State::new(Vec::new())));
    let mut persistence = Persistence::new(Store::in_memory().unwrap());
    persistence
        .replace_all(
            &SearchIndex::default(),
            &mut [],
            &Notes {
                units: &saved,
                ..notes()
            },
            &[],
        )
        .unwrap();
    let mut delta = Delta::default();
    delta.issue(
        Path::new("/mnt/e/busy"),
        Condition::warning(code::SCAN_FAILED, "busy").with_path("/mnt/e/busy"),
    );
    commit_delta(&shared, &mut persistence, delta, &mut [], &units, "/mnt/c");
    let saved = persistence.saved().unwrap();
    assert!(saved.units["/mnt/c"].resumable && !saved.units["/mnt/e"].resumable);
}

#[test]
fn a_stop_request_ends_the_load_without_publishing() {
    let dir = TempDir::new();
    let path = dir.0.join("index.db");
    let entries: Vec<Entry> = (0..10_000)
        .map(|i| entry(&format!("/mnt/c/a/{i}.txt")))
        .collect();
    save(&path, &entries);
    let shared = loading();
    let mut checks = 0;
    assert!(!Persistence::at(path).load_into(
        &shared,
        &drive().0,
        &mut resumed(),
        |_| true,
        || {
            checks += 1;
            false
        }
    ));
    assert_eq!(checks, 1);
    let status = shared.read().unwrap().status();
    assert_eq!(status.indexed_entries, 0);
    assert_eq!(status.warnings.len(), 1, "still loading");
}

fn letter_unit(letter: char) -> Unit {
    let volume = PathBuf::from(format!("/mnt/{letter}"));
    Unit {
        key: crate::scope::identity(&volume),
        roots: vec![volume.clone()],
        volume,
    }
}

fn notes_of(units: &[Unit]) -> UnitNotes {
    units
        .iter()
        .map(|unit| {
            let note = UnitNote {
                scope: unit.key.clone(),
                resumable: false,
                volume: None,
                scanned_unix: None,
            };
            (unit.key.clone(), note)
        })
        .collect()
}

fn denied_at(path: &str) -> Condition {
    Condition::warning(code::SCAN_ACCESS_DENIED, "denied").with_path(path)
}

fn stored_paths(persistence: &mut Persistence) -> Vec<String> {
    let mut paths: Vec<String> = persistence
        .store()
        .unwrap()
        .load_entries()
        .unwrap()
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    paths.sort();
    paths
}

fn stored_volumes(persistence: &mut Persistence) -> Vec<String> {
    persistence.store().unwrap().volume_keys().unwrap()
}

#[test]
fn only_units_followed_by_a_journal_have_entries_and_denied_paths_stored() {
    let units = [letter_unit('c'), letter_unit('e')];
    let unit_notes = notes_of(&units);
    let mut persistence = Persistence::new(Store::in_memory().unwrap());
    persistence.save_for_test(vec![entry("/mnt/e/old.txt")], &[], &UnitNotes::new());
    let index = SearchIndex::new(vec![entry("/mnt/c/a.txt"), entry("/mnt/e/b.txt")]);
    let recovery = [denied_at("/mnt/c/locked"), denied_at("/mnt/e/locked")];
    let notes = Notes {
        units: &unit_notes,
        recovery: &recovery,
        ..notes()
    };
    let save = |persistence: &mut Persistence, journals: &mut [VolumeJournal]| {
        persistence
            .replace_all(&index, journals, &notes, &units)
            .unwrap();
    };

    save(&mut persistence, &mut [journal_on("/mnt/c")]);
    assert_eq!(stored_paths(&mut persistence), ["/mnt/c/a.txt"]);
    assert_eq!(stored_volumes(&mut persistence), ["/mnt/c"]);
    let saved = persistence.saved().unwrap();
    assert_eq!(saved.recovery, [denied_at("/mnt/c/locked")]);
    assert_eq!(saved.units, unit_notes);

    save(&mut persistence, &mut []);
    assert!(stored_paths(&mut persistence).is_empty());
    assert!(stored_volumes(&mut persistence).is_empty());
    assert!(persistence.saved().unwrap().recovery.is_empty());

    save(&mut persistence, &mut [journal_on("/mnt/c")]);
    assert_eq!(stored_paths(&mut persistence), ["/mnt/c/a.txt"]);
    assert_eq!(stored_volumes(&mut persistence), ["/mnt/c"]);
    assert_eq!(
        persistence.saved().unwrap().recovery,
        [denied_at("/mnt/c/locked")]
    );
}

#[test]
fn a_kept_unit_without_a_journal_stays_as_stored() {
    let units = [letter_unit('c'), letter_unit('e')];
    let unit_notes = notes_of(&units);
    let mut persistence = Persistence::new(Store::in_memory().unwrap());
    persistence.save_for_test(vec![entry("/mnt/e/kept.txt")], &[], &unit_notes);
    persistence.keep(&units[1], &units);
    persistence
        .replace_all(
            &SearchIndex::new(vec![entry("/mnt/c/a.txt"), entry("/mnt/e/live.txt")]),
            &mut [journal_on("/mnt/c")],
            &Notes {
                units: &unit_notes,
                ..notes()
            },
            &units,
        )
        .unwrap();
    assert_eq!(
        stored_paths(&mut persistence),
        ["/mnt/c/a.txt", "/mnt/e/kept.txt"]
    );
}

#[test]
fn a_store_replaced_during_a_save_gets_nothing_of_a_unit_no_journal_follows() {
    let dir = TempDir::new();
    let path = dir.0.join("index.db");
    let many: Vec<Entry> = (0..2000)
        .map(|n| entry(&format!("/mnt/c/old/{n:04}-a-long-enough-name.txt")))
        .collect();
    Store::open(&path).unwrap().save_entries(&many).unwrap();
    let mut bytes = std::fs::read(&path).unwrap();
    assert!(bytes.len() > 8 * 4096, "{}", bytes.len());
    let damaged = bytes.len() - 4 * 4096;
    bytes[damaged..].fill(0x5a);
    std::fs::write(&path, bytes).unwrap();

    let units = [letter_unit('c'), letter_unit('e')];
    let unit_notes = notes_of(&units);
    let mut persistence = Persistence::at(path.clone());
    persistence.keep(&units[1], &units);
    let saved = persistence.replace_all(
        &SearchIndex::new(vec![entry("/mnt/c/a.txt"), entry("/mnt/e/unconfirmed.txt")]),
        &mut [journal_on("/mnt/c")],
        &Notes {
            units: &unit_notes,
            ..notes()
        },
        &units,
    );
    assert!(saved.is_ok(), "{saved:?}");
    assert!(
        with_suffix(&path, ".bad").exists(),
        "the store was replaced"
    );
    assert!(!persistence.is_kept(&units[1].key));
    assert_eq!(stored_paths(&mut persistence), ["/mnt/c/a.txt"]);
}

#[test]
fn changes_of_a_unit_no_journal_follows_are_not_stored() {
    let units = [letter_unit('c'), letter_unit('e')];
    let unit_notes = notes_of(&units);
    let shared: SharedState = Arc::new(RwLock::new(State::new(Vec::new())));
    let mut persistence = Persistence::new(Store::in_memory().unwrap());
    persistence.save_for_test(vec![entry("/mnt/e/gone/old.txt")], &[], &UnitNotes::new());
    persistence
        .replace_all(
            &SearchIndex::new(vec![entry("/mnt/e/gone/old.txt")]),
            &mut [journal_on("/mnt/c")],
            &Notes {
                units: &unit_notes,
                ..notes()
            },
            &units,
        )
        .unwrap();
    assert!(stored_paths(&mut persistence).is_empty());

    let mut delta = Delta::default();
    delta.upsert(entry("/mnt/e/new.txt"));
    delta.issue(Path::new("/mnt/e/locked"), denied_at("/mnt/e/locked"));
    commit_delta(&shared, &mut persistence, delta, &mut [], &units, "/mnt/c");
    assert!(stored_paths(&mut persistence).is_empty());
    assert!(persistence.saved().unwrap().recovery.is_empty());
    let live: Vec<String> = read_index(&shared.read().unwrap().index_cell())
        .active_entries()
        .map(|entry| entry.path)
        .collect();
    assert_eq!(live, ["/mnt/e/new.txt"]);

    let mut delta = Delta::default();
    delta.upsert(entry("/mnt/c/new.txt"));
    delta.issue(Path::new("/mnt/c/locked"), denied_at("/mnt/c/locked"));
    commit_delta(&shared, &mut persistence, delta, &mut [], &units, "/mnt/c");
    assert_eq!(stored_paths(&mut persistence), ["/mnt/c/new.txt"]);
    assert_eq!(
        persistence.saved().unwrap().recovery,
        [denied_at("/mnt/c/locked")]
    );

    let mut delta = Delta::default();
    delta.upsert(entry("/mnt/e/followed.txt"));
    commit_delta(
        &shared,
        &mut persistence,
        delta,
        &mut [journal_on("/mnt/e")],
        &units,
        "/mnt/c",
    );
    assert_eq!(
        stored_paths(&mut persistence),
        ["/mnt/c/new.txt", "/mnt/e/followed.txt"]
    );
    assert_eq!(stored_volumes(&mut persistence), ["/mnt/c", "/mnt/e"]);
}

#[test]
fn a_store_whose_journal_positions_cannot_be_read_takes_no_change_and_is_replaced() {
    const VOLUMES_PAGE: usize = 3;
    const PAGE: usize = 4096;
    let dir = TempDir::new();
    let path = dir.0.join("index.db");
    let units = [letter_unit('c'), letter_unit('e')];
    let unit_notes = notes_of(&units);
    {
        let mut persistence = Persistence::at(path.clone());
        persistence
            .replace_all(
                &SearchIndex::new(vec![entry("/mnt/c/a.txt")]),
                &mut [journal_on("/mnt/c")],
                &Notes {
                    units: &unit_notes,
                    ..notes()
                },
                &units,
            )
            .unwrap();
    }
    assert!(!with_suffix(&path, "-wal").exists());
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[(VOLUMES_PAGE - 1) * PAGE..VOLUMES_PAGE * PAGE].fill(0x5a);
    std::fs::write(&path, bytes).unwrap();

    let shared: SharedState = Arc::new(RwLock::new(State::new(Vec::new())));
    let mut persistence = Persistence::at(path.clone());
    let mut delta = Delta::default();
    delta.upsert(entry("/mnt/e/watched.txt"));
    commit_delta(&shared, &mut persistence, delta, &mut [], &units, "/mnt/c");

    assert!(
        with_suffix(&path, ".bad").exists(),
        "the store was set aside"
    );
    assert!(persistence.dirty());
    assert!(stored_paths(&mut persistence).is_empty());
    let live: Vec<String> = read_index(&shared.read().unwrap().index_cell())
        .active_entries()
        .map(|entry| entry.path)
        .collect();
    assert_eq!(live, ["/mnt/e/watched.txt"]);
}
