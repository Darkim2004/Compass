use super::*;
use crate::test_support::entry;
use crate::windows::state::{read_index, State};
use crate::windows::test_support::TempDir;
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

/// A unit whose volume could not be told, and that cannot be parked,
/// stays in the store (issue #39): nothing says it is gone. It stays
/// through every save of the whole index, a scan's or a retry's after a
/// failed write, though the live index does not hold it, with its
/// entries, checkpoint and note, until it departs, which forgets it as
/// before.
#[test]
fn a_unit_that_cannot_be_parked_is_kept_unless_it_departed() {
    let note = UnitNote {
        scope: "e".into(),
        resumable: true,
        volume: None,
    };
    let checkpoint = Checkpoint {
        volume: "e:".into(),
        root_id: 5,
        journal_id: 2,
        next_usn: 64,
        renames: Vec::new(),
    };
    // In memory: there is no folder to park in.
    let mut persistence = Persistence::new(Store::in_memory().unwrap());
    let units = UnitNotes::from([("e:".to_owned(), note.clone())]);
    persistence.save_for_test(
        vec![entry("E:\\a.txt")],
        std::slice::from_ref(&checkpoint),
        &units,
    );
    let roots = [PathBuf::from("E:\\")];
    assert!(!persistence.park_unit_keeping("e:", &roots, &note, 1_800_000_000, &[]));
    assert!(persistence.is_kept("e:"));
    let as_saved = |persistence: &mut Persistence| {
        let saved = persistence.saved().unwrap();
        assert_eq!(saved.units.get("e:"), Some(&note));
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
    assert_eq!(as_saved(&mut persistence), ["E:\\a.txt"]);

    // A scan of another volume saves the whole index, without it.
    let other = UnitNotes::from([(
        "c:".to_owned(),
        UnitNote {
            scope: "c".into(),
            resumable: false,
            volume: None,
        },
    )]);
    persistence
        .replace_all(
            &SearchIndex::new(vec![entry("C:\\b.txt")]),
            &mut [],
            &Notes {
                units: &other,
                ..notes()
            },
        )
        .unwrap();
    assert_eq!(as_saved(&mut persistence), ["C:\\b.txt", "E:\\a.txt"]);
    assert!(persistence.saved().unwrap().units.contains_key("c:"));

    // So does the retry after a failed write, from the live index.
    persistence.fail("cannot persist index updates; will retry: test".into());
    persistence.failing.as_mut().unwrap().retry_at = Instant::now();
    persistence.retry_snapshot(&loading(), &mut [], |_, _| UnitNotes::new());
    assert!(!persistence.dirty());
    assert_eq!(as_saved(&mut persistence), ["E:\\a.txt"]);

    // Gone: forgotten, and the next save does not bring it back.
    assert!(!persistence.park_unit("e:", &roots, &note, 1_800_000_000));
    assert!(!persistence.is_kept("e:"));
    assert!(persistence.saved().unwrap().units.is_empty());
    persistence
        .replace_all(&SearchIndex::default(), &mut [], &notes())
        .unwrap();
    assert!(persistence.saved().unwrap().checkpoints.is_empty());
    assert!(persistence
        .store()
        .unwrap()
        .load_entries()
        .unwrap()
        .is_empty());
}

/// A kept unit that a journal follows again (resumed from where it was
/// parked) is the live state's (issue #39): the next save, a retry
/// after a failed write included, writes its live entries, names and
/// position instead of leaving what was kept, so the saved position never
/// runs ahead of what the store holds.
#[test]
fn a_kept_unit_followed_by_a_journal_is_saved_live() {
    let note = UnitNote {
        scope: "e".into(),
        resumable: true,
        volume: None,
    };
    let mut persistence = Persistence::new(Store::in_memory().unwrap());
    let units = UnitNotes::from([("e:".to_owned(), note.clone())]);
    persistence.save_for_test(
        vec![entry("E:\\old.txt")],
        &[Checkpoint {
            volume: "e:".into(),
            root_id: 5,
            journal_id: 2,
            next_usn: 64,
            renames: Vec::new(),
        }],
        &units,
    );
    let unit = Unit {
        key: "e:".into(),
        volume: PathBuf::from("E:\\"),
        roots: vec![PathBuf::from("E:\\")],
    };
    persistence.keep(&unit, &[]);
    let mut journals = vec![VolumeJournal::new(
        PathBuf::from("E:\\"),
        compass_windows::UsnCursor {
            journal_id: 2,
            next_usn: 512,
        },
        crate::windows::volume::VolumeTree::new(PathBuf::from("E:\\"), 5),
    )];
    persistence.fail("cannot persist index updates; will retry: test".into());
    persistence.failing.as_mut().unwrap().retry_at = Instant::now();
    let shared = loading();
    shared
        .write()
        .unwrap()
        .publish_cached(SearchIndex::new(vec![entry("E:\\new.txt")]));
    persistence.retry_snapshot(&shared, &mut journals, |_, _| units.clone());
    assert!(!persistence.dirty());
    assert!(!persistence.is_kept("e:"));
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
    assert_eq!(paths, ["E:\\new.txt"]);
}

/// Notes saved before the volume's identity was kept (issue #39) read as
/// "not known", so an upgrade needs no rebuild; one with it keeps it,
/// and none is written for a volume that has none.
#[test]
fn a_unit_note_without_a_volume_identity_reads_as_unknown() {
    let old: UnitNotes =
        serde_json::from_str(r#"{"e:":{"scope":"format 3","resumable":true}}"#).unwrap();
    assert_eq!(
        old["e:"],
        UnitNote {
            scope: "format 3".into(),
            resumable: true,
            volume: None,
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
    let back: UnitNotes = serde_json::from_str(&encode_units(&known)).unwrap();
    assert_eq!(back, known);
}

/// A volume parked when it goes away leaves the store for a file of its
/// own, is found again by its unit and journal, and comes back whole,
/// with its note, when it is unparked; the file is then gone.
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
    // Who the volume was goes with it (issue #39).
    let note = UnitNote {
        scope: "d".into(),
        resumable: true,
        volume: Some(Fingerprint {
            guid: "\\\\?\\Volume{0000000d-0000-0000-0000-000000000000}\\".into(),
            serial: 0xd,
        }),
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
    // Found by its fingerprint from any letter (issue #39); not by its
    // letter and journal alone, which only a file parked before
    // fingerprints were kept is found by.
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
    // Kept until the resume is accepted, which deletes it.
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

    // Parked again, then back on F: (issue #39): under F:'s paths and
    // key, with the note given, in place of what F: held.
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

    // Two files of one volume (one left from when it was parked from
    // D:, say) say nothing: neither is found.
    assert!(persistence.park_unit("f:", &[PathBuf::from("F:\\")], &on_f, now));
    let folder = persistence.parked_folder().unwrap();
    let first = persistence.find_parked("f:", 7, fingerprint, now).unwrap();
    let older = folder.join(parked::file_name("d:", 2));
    std::fs::copy(&first.path, &older).unwrap();
    assert!(persistence.find_parked("f:", 7, fingerprint, now).is_none());
    // Parked anew, it replaces what was parked of it before.
    persistence
        .unpark(&first, &[PathBuf::from("F:\\")], "f:", &on_f)
        .unwrap();
    assert!(persistence.park_unit("f:", &[PathBuf::from("F:\\")], &on_f, now));
    let left = parked::list(&folder);
    assert_eq!(left.len(), 1);
    assert_ne!(left[0].path, older);

    // A failing store parks nothing, but still forgets the unit.
    assert!(persistence
        .unpark(&left[0], &[PathBuf::from("F:\\")], "f:", &on_f)
        .is_ok());
    parked::remove(&left[0].path);
    persistence.fail("test".into());
    assert!(!persistence.park_unit("f:", &roots, &note, now));
    assert!(persistence.find_parked("f:", 7, fingerprint, now).is_none());
}

/// A saved unit that is not indexed any more is not in the index the
/// start publishes, and leaves the store, so no rebuild is needed to
/// drop it (issue #97). Here it could not be parked: it may not be
/// resumed. One sharing paths with a unit indexed now waits for the
/// rebuild.
#[test]
fn a_unit_not_indexed_any_more_is_never_published() {
    let temp = TempDir::new();
    let path = temp.0.join("index.db");
    let index = SearchIndex::new(vec![
        entry("C:\\a.txt"),
        entry("C:\\mnt\\vol\\c.txt"),
        entry("Z:\\w\\b.txt"),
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
    };
    let units = UnitNotes::from([
        ("c:".to_owned(), note(true)),
        ("c:/mnt/vol".to_owned(), note(false)),
        ("z:".to_owned(), note(false)),
    ]);
    Persistence::at(path.clone())
        .store()
        .unwrap()
        .save_index(
            &index,
            &[image("c:"), image("z:")],
            &[(UNITS, &encode_units(&units))],
        )
        .unwrap();
    let indexed = [Unit {
        key: "c:".into(),
        volume: PathBuf::from("C:\\"),
        roots: vec![PathBuf::from("C:\\")],
    }];

    let shared = loading();
    let mut persistence = Persistence::at(path.clone());
    let resuming = BTreeSet::from(["c:".to_owned()]);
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
    assert_eq!(published(&shared), ["C:\\a.txt", "C:\\mnt\\vol\\c.txt"]);
    let saved = persistence.saved().unwrap();
    assert_eq!(saved.units.keys().collect::<Vec<_>>(), ["c:", "c:/mnt/vol"]);
    assert_eq!(
        saved
            .checkpoints
            .iter()
            .map(|saved| saved.volume.as_str())
            .collect::<Vec<_>>(),
        ["c:"]
    );

    // The next start loads it without them from the store.
    drop(persistence);
    let again = loading();
    assert!(Persistence::at(path.clone()).load_into(
        &again,
        &indexed,
        &mut resuming.clone(),
        |_| true,
        || true
    ));
    assert_eq!(published(&again), ["C:\\a.txt", "C:\\mnt\\vol\\c.txt"]);

    // Its drive changed while the cache was read: nothing of it, and it
    // is not resumed (issue #39).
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

    // Indexed but not resumed: nothing of it either (issue #39).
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

/// Nothing is published of a unit the start does not resume (user
/// decision, 2026-11-28, issue #39), whatever the store holds of it: it
/// waits for its scan, and the store keeps it until then.
#[test]
fn nothing_is_published_of_a_unit_that_is_not_resumed() {
    let temp = TempDir::new();
    let path = temp.0.join("index.db");
    save(&path, &[entry("C:\\a.txt"), entry("Z:\\w\\b.txt")]);
    let shared = loading();
    let mut persistence = Persistence::at(path);
    assert!(persistence.load_into(&shared, &drive().0, &mut BTreeSet::new(), |_| true, || true));
    let state = shared.read().unwrap();
    assert_eq!(read_index(&state.index_cell()).len(), 0);
    // Not loading any more, though.
    assert!(state.status().conditions.is_empty());
    drop(state);
    assert_eq!(
        persistence.store().unwrap().load_entries().unwrap().len(),
        2
    );
}

/// The units `drive` gives, as resumed.
fn resumed() -> BTreeSet<String> {
    BTreeSet::from(["c:/".to_owned()])
}

/// `C:\` as the one unit, and a note saying it may be resumed.
fn drive() -> (Vec<Unit>, UnitNotes) {
    let unit = Unit {
        key: "c:/".into(),
        volume: PathBuf::from("C:\\"),
        roots: vec![PathBuf::from("C:\\")],
    };
    let note = UnitNote {
        scope: "test".into(),
        resumable: true,
        volume: None,
    };
    (vec![unit], BTreeMap::from([("c:/".to_owned(), note)]))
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

/// The codes of the store's conditions in `shared`.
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
    // At least a handful of attempts before a failure becomes an error.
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

    // Failing for longer than the escalation threshold: an error.
    let since = Instant::now()
        .checked_sub(PERSIST_ESCALATION + Duration::from_secs(1))
        .unwrap();
    persistence.failing.as_mut().unwrap().since = since;
    persistence.report(&mut shared.write().unwrap());
    assert_eq!(severity(&shared), Some(compass_core::Severity::Error));

    // A save that succeeds clears it.
    persistence
        .replace_all(&SearchIndex::default(), &mut [], &notes())
        .unwrap();
    persistence.report(&mut shared.write().unwrap());
    assert_eq!(severity(&shared), None);
    assert!(!persistence.dirty());
}

#[test]
fn a_healthy_cache_is_published_and_clears_the_loading_condition() {
    let dir = TempDir::new();
    let path = dir.0.join("index.db");
    save(&path, &[entry("C:\\a\\one.txt"), entry("C:\\a\\two.txt")]);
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
    // An earlier quarantined file is replaced, not accumulated.
    std::fs::write(&bad, b"older").unwrap();
    std::fs::write(with_suffix(&path, "-wal"), b"stale log").unwrap();

    let shared = loading();
    let mut persistence = Persistence::at(path.clone());
    assert!(persistence.load_into(&shared, &drive().0, &mut resumed(), |_| true, || true));
    let status = shared.read().unwrap().status();
    assert_eq!(status.indexed_entries, 0);
    assert_eq!(store_codes(&shared), [code::STORE_CORRUPT]);
    assert_eq!(std::fs::read(&bad).unwrap(), vec![0x5a; 8192]);

    // The new database works and is the one a later start loads. Once
    // it holds the whole index, the database is rebuilt.
    persistence
        .replace_all(
            &SearchIndex::new(vec![entry("C:\\a\\fresh.txt")]),
            &mut [],
            &notes(),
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
    save(&path, &[entry("C:\\a\\from-the-future.txt")]);
    // What a downgrade finds: a schema version this build does not know.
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
            &SearchIndex::new(vec![entry("C:\\a\\rebuilt.txt")]),
            &mut [],
            &notes(),
        )
        .unwrap();
}

/// Raise the schema version in the database header (`PRAGMA
/// user_version` is the big-endian integer at offset 60), as a newer
/// Compass would have.
fn mark_as_newer_schema(path: &Path) {
    // Closing the last connection folds the write-ahead log into the
    // file and removes it.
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
    // A directory in the database's place: opening fails, but not
    // because of anything a rebuild would fix.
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

    // The index works from memory meanwhile.
    let mut delta = Delta::default();
    delta.upsert(entry("C:\\a\\live.txt"));
    commit_delta(&shared, &mut persistence, delta, &mut [], &[]);
    assert_eq!(shared.read().unwrap().status().indexed_entries, 1);

    // Once the obstacle is gone, the retry writes the whole index.
    std::fs::remove_dir_all(&path).unwrap();
    persistence.failing.as_mut().unwrap().retry_at = Instant::now();
    persistence.retry_snapshot(&shared, &mut [], |_, _| UnitNotes::new());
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
        |persistence: &mut Persistence| persistence.saved().unwrap().units["c:/"].resumable;
    let mut persistence = Persistence::at(path.clone());
    persistence
        .replace_all(
            &SearchIndex::new(vec![entry("C:\\a\\one.txt")]),
            &mut [],
            &Notes {
                units: &saved_units,
                recovery: &[denied("C:\\a\\private")],
                ..notes()
            },
        )
        .unwrap();
    assert_eq!(
        persistence.saved().unwrap().recovery,
        [denied("C:\\a\\private")]
    );

    // A delta that is denied a path saves it, and does not mark the
    // saved unit as not to be resumed from.
    let mut delta = Delta::default();
    delta.issue(Path::new("C:\\a\\locked"), denied("C:\\a\\locked"));
    commit_delta(&shared, &mut persistence, delta, &mut [], &units);
    assert!(resumable(&mut persistence));
    assert_eq!(
        persistence.saved().unwrap().recovery,
        [denied("C:\\a\\locked"), denied("C:\\a\\private")]
    );
    // Any other failure does.
    let mut delta = Delta::default();
    delta.issue(
        Path::new("C:\\a\\busy"),
        Condition::warning(code::SCAN_FAILED, "busy").with_path("C:\\a\\busy"),
    );
    commit_delta(&shared, &mut persistence, delta, &mut [], &units);
    assert!(!resumable(&mut persistence));
    // A path on no unit marks every unit.
    persistence
        .units
        .as_mut()
        .unwrap()
        .get_mut("c:/")
        .unwrap()
        .resumable = true;
    let mut delta = Delta::default();
    delta.issue(
        Path::new("D:\\busy"),
        Condition::warning(code::SCAN_FAILED, "busy").with_path("D:\\busy"),
    );
    commit_delta(&shared, &mut persistence, delta, &mut [], &units);
    assert!(!resumable(&mut persistence));

    // The folder's own metadata read again (a journal record about it):
    // what is in it was not, so it stays, live and saved (issue #51).
    let folder = Entry {
        is_dir: true,
        ..entry("C:\\a\\locked")
    };
    let mut delta = Delta::default();
    delta.upsert(folder.clone());
    commit_delta(&shared, &mut persistence, delta, &mut [], &units);
    assert_eq!(
        persistence.saved().unwrap().recovery,
        [denied("C:\\a\\locked"), denied("C:\\a\\private")]
    );
    assert_eq!(shared.read().unwrap().recovery(), [denied("C:\\a\\locked")]);

    // Read at last (as a retry would): the path leaves the recovery
    // state, live and saved.
    let mut delta = Delta::default();
    delta.rescanned(Path::new("C:\\a\\locked"));
    delta.upsert(folder);
    commit_delta(&shared, &mut persistence, delta, &mut [], &units);
    assert_eq!(
        persistence.saved().unwrap().recovery,
        [denied("C:\\a\\private")]
    );
    assert!(shared.read().unwrap().recovery().is_empty());
    drop(persistence);

    // What a later start restores.
    let reloaded = loading();
    let mut persistence = Persistence::at(path);
    let mut resuming = units.iter().map(|unit| unit.key.clone()).collect();
    assert!(persistence.load_into(&reloaded, &units, &mut resuming, |_| true, || true));
    assert_eq!(
        persistence.saved().unwrap().recovery,
        [denied("C:\\a\\private")]
    );
}

#[test]
fn something_outstanding_on_one_unit_keeps_only_that_unit_from_being_resumed() {
    let (mut units, mut saved) = drive();
    units.push(Unit {
        key: "e:/".into(),
        volume: PathBuf::from("E:\\"),
        roots: vec![PathBuf::from("E:\\")],
    });
    saved.insert("e:/".into(), saved["c:/"].clone());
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
        )
        .unwrap();
    let mut delta = Delta::default();
    delta.issue(
        Path::new("E:\\busy"),
        Condition::warning(code::SCAN_FAILED, "busy").with_path("E:\\busy"),
    );
    commit_delta(&shared, &mut persistence, delta, &mut [], &units);
    let saved = persistence.saved().unwrap();
    assert!(saved.units["c:/"].resumable && !saved.units["e:/"].resumable);
}

#[test]
fn a_stop_request_ends_the_load_without_publishing() {
    let dir = TempDir::new();
    let path = dir.0.join("index.db");
    let entries: Vec<Entry> = (0..10_000)
        .map(|i| entry(&format!("C:\\a\\{i}.txt")))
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
    // Stopped by the load itself, not only before publishing.
    assert_eq!(checks, 1);
    let status = shared.read().unwrap().status();
    assert_eq!(status.indexed_entries, 0);
    assert_eq!(status.warnings.len(), 1, "still loading");
}
