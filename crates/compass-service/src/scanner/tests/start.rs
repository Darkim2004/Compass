use super::*;
use crate::drives::Found;
use crate::journal::{replay_journal, Interrupted};
#[cfg(windows)]
use crate::parked;
use crate::persistence::commit_delta;
use crate::scanner::start::{resume_unit, standing, Standing};
use crate::scope::Scope;
#[cfg(windows)]
use crate::state::write_index;
use compass_core::Checkpoint;
#[cfg(windows)]
use compass_windows::UsnJournal;
use compass_windows::{JournalState, UsnCursor, VolumeIdentity};
use std::collections::HashSet;

fn volume_numbered(n: u32, journal: u64) -> VolumeIdentity {
    VolumeIdentity {
        guid: Some(fingerprint(n).guid),
        serial: n,
        root_id: 5,
        journal: JournalState::Active(journal),
    }
}

#[cfg(windows)]
#[test]
fn a_start_resumes_and_serves_only_units_verified_on_their_letter() {
    let temp = TempDir::new();
    let mut persistence = Persistence::at(temp.0.join("index.db"));
    let letters = ["e", "f", "g", "h", "i", "j", "k", "l", "m"];
    let unit = |letter: &str| units_of(&[PathBuf::from(format!("{letter}:\\"))]).remove(0);
    let number = |letter: &str| letters.iter().position(|l| *l == letter).unwrap() as u32 + 1;
    let journal_of = |letter: &str| 10 + u64::from(number(letter));
    let note = |letter: &str, resumable: bool| UnitNote {
        scope: match letter {
            "m" => "roots and exclusions of before".into(),
            _ => scope_note(&unit(letter), &[], &[], true),
        },
        resumable,
        volume: (letter != "l").then(|| fingerprint(number(letter))),
        scanned_unix: None,
    };
    let resumable: BTreeMap<&str, bool> = [
        ("e", true),  // here, journal carries on: resumed
        ("f", true),  // here, journal replaced: scanned
        ("g", true),  // another volume: parked
        ("h", false), // another volume: forgotten
        ("i", true),  // cannot be told: parked, waits
        ("j", false), // cannot be told: kept, scanned
        ("k", true),  // gone, not indexed now: parked
        ("l", true),  // saved before identities, checks hold: resumed
        ("m", true),  // here, but its scope changed: scanned
    ]
    .into();
    let units_saved: UnitNotes = letters
        .iter()
        .map(|letter| (unit(letter).key, note(letter, resumable[letter])))
        .collect();
    let checkpoints: Vec<Checkpoint> = letters
        .iter()
        .map(|letter| Checkpoint {
            volume: unit(letter).key,
            root_id: 5,
            journal_id: journal_of(letter),
            next_usn: 64,
            renames: Vec::new(),
        })
        .collect();
    let entries = letters
        .iter()
        .map(|letter| crate::test_support::entry(&format!("{}:\\a.txt", letter.to_uppercase())))
        .collect();
    persistence.save_for_test(entries, &checkpoints, &units_saved);

    let found = move |root: &Path| -> Found {
        let letter = root.to_string_lossy()[..1].to_lowercase();
        let n = number(&letter);
        match letter.as_str() {
            "e" | "f" | "l" | "m" => Found::Mounted(volume_numbered(n, 10 + u64::from(n))),
            "g" | "h" => Found::Mounted(volume_numbered(n + 100, 99)),
            "i" | "j" => Found::Unclear,
            _ => Found::Absent,
        }
    };
    let journal = move |root: &Path| -> Option<UsnJournal> {
        let letter = root.to_string_lossy()[..1].to_lowercase();
        let id = match letter.as_str() {
            "f" => 77,
            "g" | "h" => 99,
            "i" | "j" | "k" => return None,
            _ => 10 + u64::from(number(&letter)),
        };
        Some(UsnJournal {
            journal_id: id,
            first_usn: 0,
            next_usn: 100,
        })
    };
    let probe = StartProbe {
        found: Box::new(found),
        journal: Box::new(journal),
    };
    let indexed: Vec<Unit> = letters
        .iter()
        .filter(|letter| **letter != "k")
        .map(|letter| unit(letter))
        .collect();
    let plan = plan_start(
        &mut persistence,
        &indexed,
        &[],
        true,
        &probe,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(
        plan.resuming,
        BTreeSet::from([unit("e").key, unit("l").key])
    );
    assert_eq!(plan.unverified, BTreeSet::from([unit("i").key]));
    assert_eq!(
        plan.fingerprints,
        BTreeMap::from([
            (unit("e").key, fingerprint(number("e"))),
            (unit("l").key, fingerprint(number("l"))),
        ])
    );
    let saved = persistence.saved().unwrap();
    let left: Vec<&str> = saved.units.keys().map(String::as_str).collect();
    assert_eq!(left, ["e:", "f:", "j:", "l:", "m:"]);
    let mut parked: Vec<String> = std::fs::read_dir(temp.0.join("parked"))
        .unwrap()
        .map(|file| file.unwrap().file_name().to_string_lossy()[..1].to_owned())
        .collect();
    parked.sort();
    assert_eq!(parked, ["g", "i", "k"]);

    let shared = Arc::new(RwLock::new(State::loading()));
    assert!(persistence.load_into(
        &shared,
        &indexed,
        &mut plan.resuming.clone(),
        |_| true,
        || true
    ));
    let state = shared.read().unwrap();
    let mut served: Vec<String> = crate::state::read_index(&state.index_cell())
        .active_entries()
        .map(|entry| entry.path)
        .collect();
    served.sort();
    assert_eq!(served, ["E:\\a.txt", "L:\\a.txt"]);
    let cell = state.index_cell();
    let index = crate::state::read_index(&cell);
    assert_eq!(index.hidden(), ["e:", "l:"]);
    let hits = index
        .search(&SearchRequest {
            query: Some("a.txt".into()),
            ..SearchRequest::default()
        })
        .unwrap();
    assert!(hits.is_empty(), "{hits:?}");
}

#[cfg(windows)]
#[test]
fn staged_entries_are_served_only_once_their_volume_is_checked_again() {
    let temp = TempDir::new();
    let (mut scanner, shared, volume) = scanned_root(&temp);
    let unit = scanner.units[0].clone();
    let real = compass_windows::volume_identity(&volume, false).unwrap();
    let parked_file = temp.0.join("parked.db");
    let stage = |scanner: &mut Scanner, fingerprint: Option<Fingerprint>| {
        std::fs::write(&parked_file, "parked").unwrap();
        let index = shared.read().unwrap().index_cell();
        for root in &unit.roots {
            write_index(&index).hide(&root.to_string_lossy());
        }
        scanner.staged.insert(
            unit.key.clone(),
            Staged {
                fingerprint,
                saved_root_id: real.root_id,
                parked: Some(parked_file.clone()),
            },
        );
    };
    stage(&mut scanner, Fingerprint::of(&real));
    assert_eq!(found_complete(&shared, &["here.txt"]), [0]);
    scanner.caught_up = BTreeSet::from(["z:".to_owned()]);
    scanner.reveal_staged(&mut Vec::new());
    assert_eq!(found_complete(&shared, &["here.txt"]), [0]);
    assert!(scanner.staged.contains_key(&unit.key));
    let times = |scanner: &Scanner| {
        scanner.note_caught_up(7);
        let row = shared.read().unwrap().status().volumes.remove(0);
        (row.last_scan_unix.is_some(), row.last_caught_up_unix)
    };
    scanner.caught_up = BTreeSet::from([unit.key.clone()]);
    assert_eq!(times(&scanner), (true, None), "not served yet");
    scanner.reveal_staged(&mut Vec::new());
    assert_eq!(times(&scanner), (true, Some(7)));
    assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
    assert!(!parked_file.exists());

    let other = Fingerprint {
        serial: real.serial.wrapping_add(1),
        ..Fingerprint::of(&real).unwrap()
    };
    stage(&mut scanner, Some(other));
    let mut journals = vec![VolumeJournal::new(
        volume.clone(),
        UsnCursor {
            journal_id: 1,
            next_usn: 0,
        },
        crate::volume::VolumeTree::new(volume.clone(), 5),
    )];
    let scan_time = || shared.read().unwrap().scanned_unix(&unit.key);
    let index = shared.read().unwrap().index_cell();
    std::thread::scope(|scope| {
        let (guarded, holds) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        scope.spawn(move || {
            let _entries = crate::state::read_index(&index);
            guarded.send(()).unwrap();
            let _ = released.recv();
        });
        holds.recv().unwrap();
        let rejecting = scope.spawn(|| scanner.reveal_staged(&mut journals));
        let until = Instant::now() + Duration::from_secs(5);
        while scan_time().is_some() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        let told_first = scan_time().is_none();
        drop(release);
        rejecting.join().unwrap();
        assert!(told_first, "its entries went before the state said so");
    });
    assert_eq!(times(&scanner), (false, None));
    assert!(journals.is_empty());
    assert!(scanner.persistence.is_kept(&unit.key));
    assert!(scanner.staged.is_empty());
    assert!(scanner.held.contains(&unit.key));
    let state = shared.read().unwrap();
    assert!(state.status().indexing);
    let cell = state.index_cell();
    let index = crate::state::read_index(&cell);
    assert!(index.hidden().is_empty());
    let here = temp.0.join("root").join("here.txt");
    assert!(!index.contains_path(&here.to_string_lossy()));
    drop(index);
    drop(state);
    assert!(parked_file.exists());
}

#[cfg(windows)]
#[test]
fn volumes_on_other_letters_resume_there_when_nothing_else_changed() {
    let temp = TempDir::new();
    let mut persistence = Persistence::at(temp.0.join("index.db"));
    let unit = |letter: &str| units_of(&[PathBuf::from(format!("{letter}:\\"))]).remove(0);
    let exclusions = [PathBuf::from("K:\\tmp")];
    let saved: Vec<(&str, u32)> = vec![("e", 1), ("f", 2), ("k", 3)];
    let units_saved: UnitNotes = saved
        .iter()
        .map(|(letter, n)| {
            let note = UnitNote {
                scope: scope_note(&unit(letter), &[], &exclusions, true),
                resumable: true,
                volume: Some(fingerprint(*n)),
                scanned_unix: None,
            };
            (unit(letter).key, note)
        })
        .collect();
    let checkpoints: Vec<Checkpoint> = saved
        .iter()
        .map(|(letter, n)| Checkpoint {
            volume: unit(letter).key,
            root_id: 5,
            journal_id: 10 + u64::from(*n),
            next_usn: 64,
            renames: Vec::new(),
        })
        .collect();
    let entries = saved
        .iter()
        .map(|(letter, _)| {
            crate::test_support::entry(&format!("{}:\\v.txt", letter.to_uppercase()))
        })
        .collect();
    persistence.save_for_test(entries, &checkpoints, &units_saved);

    let on = |letter: &str| -> Option<u32> {
        match letter {
            "e" => Some(2),
            "f" => Some(1),
            "m" => Some(3),
            _ => None,
        }
    };
    let letter = |root: &Path| root.to_string_lossy()[..1].to_lowercase();
    let probe = StartProbe {
        found: Box::new(move |root| match on(&letter(root)) {
            Some(n) => Found::Mounted(volume_numbered(n, 10 + u64::from(n))),
            None => Found::Absent,
        }),
        journal: Box::new(move |root| {
            on(&letter(root)).map(|n| UsnJournal {
                journal_id: 10 + u64::from(n),
                first_usn: 0,
                next_usn: 100,
            })
        }),
    };
    let indexed = [unit("e"), unit("f"), unit("m")];
    let plan = plan_start(
        &mut persistence,
        &indexed,
        &exclusions,
        true,
        &probe,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(
        plan.resuming,
        BTreeSet::from([unit("e").key, unit("f").key])
    );
    assert_eq!(plan.fingerprints[&unit("e").key], fingerprint(2));
    assert_eq!(plan.fingerprints[&unit("f").key], fingerprint(1));
    let saved = persistence.saved().unwrap();
    let journal_of = |key: &str| {
        saved
            .checkpoints
            .iter()
            .find(|checkpoint| checkpoint.volume == key)
            .map(|checkpoint| checkpoint.journal_id)
    };
    assert_eq!(journal_of("e:"), Some(12));
    assert_eq!(journal_of("f:"), Some(11));
    assert_eq!(
        saved.units[&unit("e").key].scope,
        scope_note(&unit("e"), &[], &exclusions, true)
    );
    assert!(!saved.units.contains_key("m:"));
    let read_back: Vec<&String> = plan.unparked.keys().collect();
    assert_eq!(read_back, [&unit("e").key, &unit("f").key]);
    for path in plan.unparked.values() {
        parked::remove(path);
    }
    assert_eq!(parked::list(&temp.0.join("parked")).len(), 1);

    let shared = Arc::new(RwLock::new(State::loading()));
    assert!(persistence.load_into(
        &shared,
        &indexed,
        &mut plan.resuming.clone(),
        |_| true,
        || true
    ));
    let state = shared.read().unwrap();
    let mut served: Vec<String> = crate::state::read_index(&state.index_cell())
        .active_entries()
        .map(|entry| entry.path)
        .collect();
    served.sort();
    assert_eq!(served, ["E:\\v.txt", "F:\\v.txt"]);
}

#[test]
fn a_saved_unit_stands_by_its_fingerprint_or_by_the_checks_of_its_time() {
    let saved = UnitNote {
        scope: String::new(),
        resumable: true,
        volume: Some(fingerprint(1)),
        scanned_unix: None,
    };
    let legacy = UnitNote {
        volume: None,
        ..saved.clone()
    };
    let checkpoint = Checkpoint {
        volume: "e:".into(),
        root_id: 5,
        journal_id: 11,
        next_usn: 64,
        renames: Vec::new(),
    };
    let here = Found::Mounted(volume_numbered(1, 11));
    let recreated = Found::Mounted(volume_numbered(1, 12));
    let other = Found::Mounted(volume_numbered(2, 11));
    let unread = Found::Mounted(VolumeIdentity {
        guid: None,
        ..volume_numbered(1, 11)
    });
    let stand = |note: &UnitNote, found: &Found| standing(note, Some(&checkpoint), found);
    assert_eq!(stand(&saved, &here), Standing::Here);
    assert_eq!(stand(&saved, &recreated), Standing::Here);
    assert_eq!(stand(&saved, &other), Standing::Replaced);
    assert_eq!(stand(&saved, &unread), Standing::Unknown);
    assert_eq!(stand(&saved, &Found::Unclear), Standing::Unknown);
    assert_eq!(stand(&saved, &Found::Absent), Standing::Gone);
    assert_eq!(stand(&legacy, &here), Standing::Here);
    assert_eq!(stand(&legacy, &recreated), Standing::Replaced);
    let unknown_journal = Found::Mounted(VolumeIdentity {
        journal: JournalState::Unknown("access denied".into()),
        ..volume_numbered(1, 11)
    });
    assert_eq!(stand(&legacy, &unknown_journal), Standing::Unknown);
}

#[test]
#[ignore = "requires an administrator; enumerates the temporary directory's volume"]
fn live_resume_replays_what_changed_while_nothing_was_running() {
    use crate::persistence::{Notes, UnitNote};
    use crate::state::{new_index_cell, read_index, write_index};
    use crate::volume::{index_snapshot, VolumeTree};
    use compass_core::SearchIndex;
    use compass_windows::enumerate_volume;
    use std::path::Path;

    let temp = TempDir::new();
    let database = TempDir::new();
    let root = std::fs::canonicalize(&temp.0).unwrap();
    let root = root.to_string_lossy();
    let root = PathBuf::from(root.strip_prefix(r"\\?\").unwrap_or(&root));
    let on_disk = |relative: &str| native::path(&root.join(relative)).into_owned();
    let write = |relative: &str, text: &str| {
        let path = on_disk(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let odd = |rest: &str| format!("odd\u{10f000}{rest}");
    write(&odd("\\f.txt"), "f");
    write(&odd("\\old\\g.txt"), "g");
    write("keep\\a.txt", "a");
    write("gone\\b.txt", "b");
    write("dir-old\\inner\\c.txt", "c");
    write("keep\\rewritten.txt", "before");

    let coverage = OwnedScope {
        roots: vec![root.clone()],
        exclusions: Vec::new(),
        stop: Arc::new(AtomicBool::new(false)),
    };
    let units = units_of(&coverage.roots);
    let unit = &units[0];
    let note = scope_note(unit, &[], &[], true);
    let store_path = database.0.join("index.db");
    let volume = volume_root(&root).unwrap();

    {
        let scope = coverage.scope();
        let cursor = query_usn_cursor(&volume).unwrap();
        let snapshot = enumerate_volume(&volume, &coverage.stop).unwrap();
        let root_id = snapshot.root_file_reference_number;
        let index = new_index_cell(SearchIndex::default());
        index_snapshot(
            &mut write_index(&index),
            snapshot,
            |path| scope.contains(path),
            false,
        );
        scope
            .walk_into(|entry| write_index(&index).insert(entry))
            .unwrap();
        let tree = VolumeTree::in_index(Arc::clone(&index), volume.clone(), root_id);
        let mut journals = vec![VolumeJournal::new(volume.clone(), cursor, tree)];
        let saved_units = UnitNotes::from([(
            unit.key.clone(),
            UnitNote {
                scope: note.clone(),
                resumable: true,
                volume: None,
                scanned_unix: None,
            },
        )]);
        let notes = Notes {
            units: &saved_units,
            full_scan_unix: Some(1_700_000_000),
            recovery: &[],
        };
        Persistence::at(store_path.clone())
            .replace_all(&read_index(&index), &mut journals, &notes, &[])
            .unwrap();
    }

    write("new\\d.txt", "dd");
    write(&odd("\\added\u{10f400}.txt"), "added");
    rename_with_retry(on_disk(&odd("\\old")), on_disk(&odd("\\new\u{10f401}"))).unwrap();
    std::fs::remove_file(on_disk(&odd("\\f.txt"))).unwrap();
    rename_with_retry(root.join("dir-old"), root.join("dir-new")).unwrap();
    std::fs::remove_dir_all(root.join("gone")).unwrap();
    std::fs::hard_link(root.join("keep\\a.txt"), root.join("keep\\a-again.txt")).unwrap();
    write("keep\\rewritten.txt", "after, and longer");
    write("new\\short-lived.txt", "x");
    std::fs::remove_file(root.join("new\\short-lived.txt")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    write("keep\\added.txt", "e");

    {
        use std::sync::atomic::Ordering;
        let shared = Arc::new(RwLock::new(State::loading()));
        let mut persistence = Persistence::at(store_path.clone());
        assert!(persistence.load_into(&shared, &units, &mut keys(&units), |_| true, || true));
        let index = shared.read().unwrap().index_cell();
        let saved = persistence.saved().unwrap();
        let mut journal = resume_unit(&mut persistence, &saved, &index, unit, &note, &coverage)
            .expect("the saved state resumes");
        let before = journal.checkpoint();
        coverage.stop.store(true, Ordering::SeqCst);
        let replayed = replay_journal(&mut journal, &coverage.scope(), &HashSet::new());
        coverage.stop.store(false, Ordering::SeqCst);
        let Err(error) = replayed else {
            panic!("a stopped replay returned a delta");
        };
        assert!(error.is::<Interrupted>(), "{error:#}");
        assert_eq!(journal.checkpoint(), before);
        assert_eq!(persistence.saved().unwrap().checkpoints, vec![before]);
    }

    let shared = Arc::new(RwLock::new(State::loading()));
    let mut persistence = Persistence::at(store_path.clone());
    assert!(persistence.load_into(&shared, &units, &mut keys(&units), |_| true, || true));
    let index = shared.read().unwrap().index_cell();
    let saved = persistence.saved().unwrap();
    assert_eq!(saved.full_scan_unix, Some(1_700_000_000));
    let journal = resume_unit(&mut persistence, &saved, &index, unit, &note, &coverage)
        .expect("the saved state resumes");
    let mut journals = vec![journal];
    let target = query_usn_cursor(&volume).unwrap().next_usn;
    let scope = coverage.scope();
    for _ in 0..4096 {
        let (delta, _) = replay_journal(&mut journals[0], &scope, &HashSet::new()).unwrap();
        commit_delta(
            &shared,
            &mut persistence,
            delta,
            &mut journals,
            &units,
            "c:",
        );
        if journals[0].checkpoint().next_usn >= target {
            break;
        }
    }
    let describe = |entry: &compass_core::Entry| {
        let relative = Path::new(&entry.path).strip_prefix(&root).unwrap();
        let modified = entry.is_dir.then_some(entry.modified);
        (identity(relative), entry.size, modified)
    };
    let mut indexed: Vec<_> = shared
        .read()
        .unwrap()
        .index()
        .active_entries()
        .map(|entry| describe(&entry))
        .collect();
    let mut on_disk: Vec<_> = scope
        .walk(&coverage.roots)
        .unwrap()
        .entries
        .iter()
        .map(describe)
        .collect();
    indexed.sort();
    on_disk.sort();
    assert_eq!(indexed, on_disk);
    assert!(indexed
        .iter()
        .any(|(path, size, _)| path.ends_with("dir-new/inner/c.txt") && *size == Some(1)));
    let moved = identity(Path::new(&odd("\\new\u{10f401}\\g.txt")));
    assert!(indexed.iter().any(|(path, _, _)| *path == moved));

    drop(journals);
    drop(persistence);
    let again = Arc::new(RwLock::new(State::loading()));
    let mut persistence = Persistence::at(store_path);
    assert!(persistence.load_into(&again, &units, &mut keys(&units), |_| true, || true));
    assert_eq!(
        again.read().unwrap().status().indexed_entries,
        indexed.len()
    );
    let index = again.read().unwrap().index_cell();
    let saved = persistence.saved().unwrap();
    let journal = resume_unit(&mut persistence, &saved, &index, unit, &note, &coverage)
        .expect("the replayed state resumes");
    assert!(journal.checkpoint().next_usn >= target);
    assert_eq!(
        resume_unit(
            &mut persistence,
            &saved,
            &index,
            unit,
            "another scope",
            &coverage
        )
        .err(),
        Some(Some("its roots, its exclusions or the version changed"))
    );
}

#[test]
#[ignore = "requires an administrator; reads the temporary directory's volume's journal"]
fn live_a_failed_journal_keeps_what_the_others_committed() {
    use crate::persistence::{Notes, UnitNote};
    use crate::state::{new_index_cell, read_index, write_index};
    use crate::volume::{index_snapshot, VolumeTree};
    use compass_core::SearchIndex;
    use compass_windows::enumerate_volume;

    let temp = TempDir::new();
    let database = TempDir::new();
    let root = std::fs::canonicalize(&temp.0).unwrap();
    let root = root.to_string_lossy();
    let root = PathBuf::from(root.strip_prefix(r"\\?\").unwrap_or(&root));
    std::fs::write(root.join("before.txt"), "b").unwrap();
    let absent = ('D'..='Z')
        .rev()
        .map(|letter| PathBuf::from(format!("{letter}:\\")))
        .find(|volume| !volume.exists())
        .expect("a free drive letter");
    let roots = vec![root.clone(), absent.join("compass-test")];
    let coverage = || OwnedScope {
        roots: roots.clone(),
        exclusions: Vec::new(),
        stop: Arc::new(AtomicBool::new(false)),
    };
    let units = units_of(&roots);
    let (healthy, broken) = (units[0].clone(), units[1].clone());
    let note = scope_note(&healthy, &[], &[], true);
    let volume = volume_root(&root).unwrap();
    let store_path = database.0.join("index.db");

    {
        let coverage = coverage();
        let scope = coverage.scope();
        let cursor = query_usn_cursor(&volume).unwrap();
        let snapshot = enumerate_volume(&volume, &coverage.stop).unwrap();
        let root_id = snapshot.root_file_reference_number;
        let index = new_index_cell(SearchIndex::default());
        index_snapshot(
            &mut write_index(&index),
            snapshot,
            |path| scope.contains(path),
            false,
        );
        Scope {
            roots: std::slice::from_ref(&root),
            ..scope
        }
        .walk_into(|entry| write_index(&index).insert(entry))
        .unwrap();
        let tree = VolumeTree::in_index(Arc::clone(&index), volume.clone(), root_id);
        let mut journals = vec![VolumeJournal::new(volume.clone(), cursor, tree)];
        let resumable = |unit: &Unit| UnitNote {
            scope: scope_note(unit, &[], &[], true),
            resumable: true,
            volume: None,
            scanned_unix: None,
        };
        let saved_units = UnitNotes::from([
            (healthy.key.clone(), resumable(&healthy)),
            (broken.key.clone(), resumable(&broken)),
        ]);
        let notes = Notes {
            units: &saved_units,
            full_scan_unix: Some(1_700_000_000),
            recovery: &[],
        };
        Persistence::at(store_path.clone())
            .replace_all(&read_index(&index), &mut journals, &notes, &[])
            .unwrap();
    }
    std::fs::write(root.join("after.txt"), "a").unwrap();
    let target = query_usn_cursor(&volume).unwrap().next_usn;

    let shared = Arc::new(RwLock::new(State::loading()));
    let mut persistence = Persistence::at(store_path.clone());
    assert!(persistence.load_into(&shared, &units, &mut keys(&units), |_| true, || true));
    let index = shared.read().unwrap().index_cell();
    let saved = persistence.saved().unwrap();
    let journal = resume_unit(
        &mut persistence,
        &saved,
        &index,
        &healthy,
        &note,
        &coverage(),
    )
    .expect("the saved state resumes");
    let lost = VolumeJournal::new(
        absent.clone(),
        UsnCursor {
            journal_id: 1,
            next_usn: 0,
        },
        VolumeTree::new(absent.clone(), 5),
    );
    {
        let mut state = shared.write().unwrap();
        state.set_units(units.clone());
        state.resume(
            saved.full_scan_unix,
            Vec::new(),
            &[healthy.key.clone(), broken.key.clone()],
        );
    }
    let (watches, watch_rx) = WatchSet::new(database.0.join("data"), WatchLimits::default());
    let (_scan_tx, scan_rx) = mpsc::channel();
    let mut scanner = Scanner {
        shared: Arc::clone(&shared),
        persistence,
        coverage: coverage(),
        units: units.clone(),
        data_directory: database.0.join("data"),
        ntfs_enabled: true,
        create_journals: false,
        watches,
        scan_rx,
        watch_rx,
        unreadable: UnreadableRetry::default(),
        attached: Attached::start(Roots::Listed(roots.clone()), false).0,
        unreachable_journals: BTreeSet::new(),
        next_drive_poll: Instant::now(),
        parked_unit_resumed: false,
        held: BTreeSet::new(),
        being_removed: BTreeSet::new(),
        unloaded: BTreeSet::new(),
        held_back_reasons: Vec::new(),
        unverified: BTreeMap::new(),
        undecided: BTreeSet::new(),
        waiting_arrivals: Vec::new(),
        staged: BTreeMap::new(),
        caught_up: BTreeSet::new(),
        encrypted: EncryptedFolders::default(),
    };
    let mut journals = vec![lost, journal];
    let (more, mut failures) = scanner
        .drain_journals(&mut journals)
        .expect_err("the first journal cannot be read");
    assert!(!more, "the healthy journal was read to its end");
    assert_eq!(failures.len(), 1);
    let (failed, err) = failures.remove(0);
    assert_eq!(failed, 0);
    let reached = journals[1].checkpoint().next_usn;
    assert!(reached >= target, "one buffer did not reach the new file");
    assert_eq!(scanner.caught_up, BTreeSet::from([healthy.key.clone()]));
    let (plan, _) = scanner.journal_failed(&mut journals, failed, &err);
    let only_broken = BTreeSet::from([broken.key.clone()]);
    assert_eq!(plan, Plan::Units(only_broken.clone()));
    assert_eq!(shared.read().unwrap().due().units, only_broken);
    assert_eq!(journals.len(), 1);
    drop(journals);
    drop(scanner);

    let again = Arc::new(RwLock::new(State::loading()));
    let mut persistence = Persistence::at(store_path);
    assert!(persistence.load_into(&again, &units, &mut keys(&units), |_| true, || true));
    let cell = again.read().unwrap().index_cell();
    let loaded = crate::state::read_index(&cell)
        .active_entries()
        .filter(|entry| entry.name == "after.txt" && healthy.contains(Path::new(&entry.path)))
        .count();
    assert_eq!(loaded, 1);
    let saved = persistence.saved().unwrap();
    let checkpoint = saved
        .checkpoints
        .iter()
        .find(|checkpoint| checkpoint.volume == healthy.key)
        .unwrap();
    assert_eq!(checkpoint.next_usn, reached);
    let index = again.read().unwrap().index_cell();
    let resumed = resume_unit(
        &mut persistence,
        &saved,
        &index,
        &healthy,
        &note,
        &coverage(),
    )
    .expect("the replayed state resumes");
    let file = file_reference_number(&root.join("after.txt")).unwrap();
    let folder = file_reference_number(&root).unwrap();
    let mut named = false;
    resumed.names_in(&read_index(&index), &mut |id, parent, name| {
        named |= id == file && parent == folder && name == "after.txt";
    });
    assert!(named, "the new file's name was not saved");
}
