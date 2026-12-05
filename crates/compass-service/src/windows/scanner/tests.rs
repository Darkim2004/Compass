use super::*;
use crate::windows::drives::Probed;
use crate::windows::state::State;
use crate::windows::test_support::{junction, rename_with_retry, TempDir};
use crate::windows::units::units_of;
use crate::windows::watch::{Stage, RECOVERY_RETRY};
use compass_core::{SearchRequest, Store};
use compass_windows::file_reference_number;
use std::sync::{Mutex, RwLock};

/// The keys of `units`, as resumed.
fn keys(units: &[Unit]) -> BTreeSet<String> {
    units.iter().map(|unit| unit.key.clone()).collect()
}

fn fingerprint(n: u32) -> Fingerprint {
    Fingerprint {
        guid: format!("\\\\?\\volume{{{n:08x}-0000-0000-0000-000000000000}}\\"),
        serial: n,
    }
}

/// The volume `fingerprint(n)`, with the journal `journal`.
fn volume_numbered(n: u32, journal: u64) -> VolumeIdentity {
    VolumeIdentity {
        guid: Some(fingerprint(n).guid),
        serial: n,
        root_id: 5,
        journal: JournalState::Active(journal),
    }
}

/// What a start makes of each saved unit from what is on its letter
/// (issue #39, user decisions 2026-11-28): only a unit verified to be
/// its volume, whose journal carries on, is resumed, and only its
/// entries are served. Another volume on a letter has what was saved
/// parked, or dropped when it could not be resumed anyway; a letter that
/// cannot be told has it parked and waits, and drops nothing.
#[test]
fn a_start_resumes_and_serves_only_units_verified_on_their_letter() {
    let temp = TempDir::new();
    let mut persistence = Persistence::at(temp.0.join("index.db"));
    let letters = ["e", "f", "g", "h", "i", "j", "k", "l", "m"];
    let unit = |letter: &str| units_of(&[PathBuf::from(format!("{letter}:\\"))]).remove(0);
    let number = |letter: &str| letters.iter().position(|l| *l == letter).unwrap() as u32 + 1;
    let journal_of = |letter: &str| 10 + u64::from(number(letter));
    let note = |letter: &str, resumable: bool| UnitNote {
        // `m`'s roots or exclusions changed since (issue #101).
        scope: match letter {
            "m" => "roots and exclusions of before".into(),
            _ => scope_note(&unit(letter), &[], true),
        },
        resumable,
        // `l` was saved before identities were kept.
        volume: (letter != "l").then(|| fingerprint(number(letter))),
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
    // `l`'s, from its letter's checks, which just held.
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

    // Only what is resumed is served.
    let shared = Arc::new(RwLock::new(State::loading()));
    assert!(persistence.load_into(
        &shared,
        &indexed,
        &mut plan.resuming.clone(),
        |_| true,
        || true
    ));
    let state = shared.read().unwrap();
    let mut served: Vec<String> = crate::windows::state::read_index(&state.index_cell())
        .active_entries()
        .map(|entry| entry.path)
        .collect();
    served.sort();
    assert_eq!(served, ["E:\\a.txt", "L:\\a.txt"]);
    // Loaded, but staged: nothing is served before their journals have
    // caught up and their letters are checked again.
    let cell = state.index_cell();
    let index = crate::windows::state::read_index(&cell);
    assert_eq!(index.hidden(), ["e:", "l:"]);
    let hits = index
        .search(&SearchRequest {
            query: Some("a.txt".into()),
            ..SearchRequest::default()
        })
        .unwrap();
    assert!(hits.is_empty(), "{hits:?}");
}

/// Staged entries are served once their journals have caught up only
/// when the letter still holds the volume they were saved as (issue
/// #39): then the parked file is deleted. Otherwise they are dropped
/// unserved, the parked file stays, and the unit is scanned.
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
                root_id: real.root_id,
                parked: Some(parked_file.clone()),
            },
        );
    };
    stage(&mut scanner, Fingerprint::of(&real));
    assert_eq!(found_complete(&shared, &["here.txt"]), [0]);
    // Its journal has not caught up (another one did): still hidden.
    scanner.caught_up = BTreeSet::from(["z:".to_owned()]);
    scanner.reveal_staged(&mut Vec::new());
    assert_eq!(found_complete(&shared, &["here.txt"]), [0]);
    assert!(scanner.staged.contains_key(&unit.key));
    // Its own has: served, and the parked file deleted.
    scanner.caught_up = BTreeSet::from([unit.key.clone()]);
    scanner.reveal_staged(&mut Vec::new());
    assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
    assert!(!parked_file.exists());

    // Another volume by then: dropped unserved, the parked file kept,
    // and the unit indexing until a probe has it scanned.
    let other = Fingerprint {
        serial: real.serial.wrapping_add(1),
        ..Fingerprint::of(&real).unwrap()
    };
    stage(&mut scanner, Some(other));
    // Its journal goes with its entries, and what the store holds of it
    // may still be parked if the volume turns out to have gone.
    let mut journals = vec![VolumeJournal::new(
        volume.clone(),
        UsnCursor {
            journal_id: 1,
            next_usn: 0,
        },
        crate::windows::volume::VolumeTree::new(volume.clone(), 5),
    )];
    scanner.reveal_staged(&mut journals);
    assert!(journals.is_empty());
    assert!(scanner.persistence.is_kept(&unit.key));
    assert!(scanner.staged.is_empty());
    assert!(scanner.held.contains(&unit.key));
    let state = shared.read().unwrap();
    assert!(state.status().indexing);
    let cell = state.index_cell();
    let index = crate::windows::state::read_index(&cell);
    assert!(index.hidden().is_empty());
    let here = temp.0.join("root").join("here.txt");
    assert!(!index.contains_path(&here.to_string_lossy()));
    drop(index);
    drop(state);
    assert!(parked_file.exists());
}

/// Volumes that swapped letters while no host ran resume on their new
/// letters (issue #39): each saved one is parked, found again by its
/// fingerprint and read back under its new letter. One moved to a free
/// letter with an exclusion configured under its old one is not: the
/// configuration does not follow the drive, so it is scanned.
#[test]
fn volumes_on_other_letters_resume_there_when_nothing_else_changed() {
    let temp = TempDir::new();
    let mut persistence = Persistence::at(temp.0.join("index.db"));
    let unit = |letter: &str| units_of(&[PathBuf::from(format!("{letter}:\\"))]).remove(0);
    let exclusions = [PathBuf::from("K:\\tmp")];
    // E: held volume 1, F: volume 2, K: volume 3.
    let saved: Vec<(&str, u32)> = vec![("e", 1), ("f", 2), ("k", 3)];
    let units_saved: UnitNotes = saved
        .iter()
        .map(|(letter, n)| {
            let note = UnitNote {
                scope: scope_note(&unit(letter), &exclusions, true),
                resumable: true,
                volume: Some(fingerprint(*n)),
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

    // Now E: holds volume 2, F: volume 1, M: volume 3.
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
        scope_note(&unit("e"), &exclusions, true)
    );
    // Volume 3 stays parked, for a start that finds it where it can
    // resume. The files read back stay until their resumes are
    // accepted (`Scanner::resume` deletes them).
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
    let mut served: Vec<String> = crate::windows::state::read_index(&state.index_cell())
        .active_entries()
        .map(|entry| entry.path)
        .collect();
    served.sort();
    // Each under its new letter: E:'s file was F:'s, and F:'s E:'s.
    assert_eq!(served, ["E:\\v.txt", "F:\\v.txt"]);
}

#[test]
fn a_saved_unit_stands_by_its_fingerprint_or_by_the_checks_of_its_time() {
    let saved = UnitNote {
        scope: String::new(),
        resumable: true,
        volume: Some(fingerprint(1)),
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
    // A journal created again on the same volume leaves it the same.
    assert_eq!(stand(&saved, &recreated), Standing::Here);
    assert_eq!(stand(&saved, &other), Standing::Replaced);
    assert_eq!(stand(&saved, &unread), Standing::Unknown);
    assert_eq!(stand(&saved, &Found::Unclear), Standing::Unknown);
    assert_eq!(stand(&saved, &Found::Absent), Standing::Gone);
    // Before identities were kept: its journal and root ID.
    assert_eq!(stand(&legacy, &here), Standing::Here);
    assert_eq!(stand(&legacy, &recreated), Standing::Replaced);
    let unknown_journal = Found::Mounted(VolumeIdentity {
        journal: JournalState::Unknown("access denied".into()),
        ..volume_numbered(1, 11)
    });
    assert_eq!(stand(&legacy, &unknown_journal), Standing::Unknown);
}

#[test]
fn each_denied_path_is_retried_an_hour_after_it_is_seen_then_daily() {
    let start = Instant::now();
    let path = |name: &str| (format!("c:/w/{name}"), format!("C:\\w\\{name}"));
    let mut retry = UnreadableRetry::default();
    assert!(retry.due(&[path("a")], start).is_empty());
    let hour = start + UNREADABLE_FIRST_RETRY;
    // `b` is seen later, and is due an hour after that.
    assert!(retry
        .due(&[path("a"), path("b")], start + Duration::from_secs(600))
        .is_empty());
    assert_eq!(retry.due(&[path("a"), path("b")], hour), [path("a")]);

    // Still denied: a day later. `b`'s first retry comes on its own.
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

    // A path no longer unreadable is forgotten: seen again, it starts over.
    let later = hour + UNREADABLE_LATER_RETRIES * 3;
    assert!(retry.due(&[], later).is_empty());
    assert!(retry.due(&[path("a")], later).is_empty());
    assert_eq!(
        retry.due(&[path("a")], later + UNREADABLE_FIRST_RETRY),
        [path("a")]
    );
}

#[test]
fn the_scope_note_tells_apart_what_is_indexed_but_not_how_it_is_spelled() {
    let unit = |roots: &[&str]| Unit {
        key: "c:/".into(),
        volume: PathBuf::from("C:\\"),
        roots: roots.iter().map(PathBuf::from).collect(),
    };
    let paths = |paths: &[&str]| -> Vec<PathBuf> { paths.iter().map(PathBuf::from).collect() };
    let note = scope_note(
        &unit(&["C:\\Users", "C:\\Data"]),
        &paths(&["C:\\Users\\Temp", "D:\\Temp"]),
        true,
    );
    // Order, case and separators do not matter, nor exclusions on
    // other volumes.
    assert_eq!(
        note,
        scope_note(
            &unit(&["c:/data/", "c:\\users"]),
            &paths(&["c:\\USERS\\temp"]),
            true
        )
    );
    for other in [
        scope_note(&unit(&["C:\\Users"]), &paths(&["C:\\Users\\Temp"]), true),
        scope_note(&unit(&["C:\\Users", "C:\\Data"]), &[], true),
        scope_note(
            &unit(&["C:\\Users", "C:\\Data"]),
            &paths(&["C:\\Users\\Temp"]),
            false,
        ),
        // A root is not an exclusion.
        scope_note(
            &unit(&["C:\\Users", "C:\\Data", "C:\\Users\\Temp"]),
            &[],
            true,
        ),
        // An exclusion that holds a root matters too.
        scope_note(
            &unit(&["C:\\Users", "C:\\Data"]),
            &paths(&["C:\\Users\\Temp", "C:\\"]),
            true,
        ),
    ] {
        assert_ne!(note, other);
    }
}

#[test]
fn plans_cover_their_units_and_grow_to_everything() {
    let units = |keys: &[&str]| Plan::Units(keys.iter().map(|key| key.to_string()).collect());
    let mut plan = None;
    Plan::add(&mut plan, units(&["c:/"]));
    Plan::add(&mut plan, units(&["e:/"]));
    assert_eq!(plan, Some(units(&["c:/", "e:/"])));
    assert!(plan.as_ref().unwrap().covers("e:/") && !plan.as_ref().unwrap().covers("f:/"));
    // Only a plan that reads every unit is a full scan, which alone
    // puts off the periodic check of the others.
    let unit = |key: &str, root: &str| Unit {
        key: key.into(),
        volume: PathBuf::from(root),
        roots: vec![PathBuf::from(root)],
    };
    let indexed = [unit("c:/", "C:\\"), unit("e:/", "E:\\")];
    assert!(!units(&["c:/"]).reads_all(&indexed));
    assert!(units(&["c:/", "e:/"]).reads_all(&indexed));
    Plan::add(&mut plan, Plan::All);
    Plan::add(&mut plan, units(&["f:/"]));
    assert_eq!(plan, Some(Plan::All));
    assert!(Plan::All.covers("f:/") && Plan::All.reads_all(&indexed));
}

/// The whole restart path against the real journal: a scan is saved,
/// files change while nothing is running, and a second "run" resumes
/// from the store and replays the journal instead of scanning. The
/// index must then match the disk.
#[test]
#[ignore = "requires an administrator; enumerates the temporary directory's volume"]
fn live_resume_replays_what_changed_while_nothing_was_running() {
    use crate::windows::persistence::{Notes, UnitNote};
    use crate::windows::state::{new_index_cell, read_index, write_index};
    use crate::windows::volume::{index_snapshot, VolumeTree};
    use compass_core::SearchIndex;
    use compass_windows::enumerate_volume;
    use std::path::Path;

    let temp = TempDir::new();
    let database = TempDir::new();
    let root = std::fs::canonicalize(&temp.0).unwrap();
    let root = root.to_string_lossy();
    let root = PathBuf::from(root.strip_prefix(r"\\?\").unwrap_or(&root));
    let write = |relative: &str, text: &str| {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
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
    let note = scope_note(unit, &[], true);
    let store_path = database.0.join("index.db");
    let volume = volume_root(&root).unwrap();

    // First run: a full scan, saved as one to resume from.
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
            .walk_into(&coverage.roots, |entry| write_index(&index).insert(entry))
            .unwrap();
        let tree = VolumeTree::in_index(Arc::clone(&index), volume.clone(), root_id);
        let mut journals = vec![VolumeJournal::new(volume.clone(), cursor, tree)];
        let saved_units = UnitNotes::from([(
            unit.key.clone(),
            UnitNote {
                scope: note.clone(),
                resumable: true,
                volume: None,
            },
        )]);
        let notes = Notes {
            units: &saved_units,
            full_scan_unix: Some(1_700_000_000),
            recovery: &[],
        };
        Persistence::at(store_path.clone())
            .replace_all(&read_index(&index), &mut journals, &notes)
            .unwrap();
    }

    // Nothing is running; the files change.
    write("new\\d.txt", "dd");
    rename_with_retry(root.join("dir-old"), root.join("dir-new")).unwrap();
    std::fs::remove_dir_all(root.join("gone")).unwrap();
    std::fs::hard_link(root.join("keep\\a.txt"), root.join("keep\\a-again.txt")).unwrap();
    write("keep\\rewritten.txt", "after, and longer");
    write("new\\short-lived.txt", "x");
    std::fs::remove_file(root.join("new\\short-lived.txt")).unwrap();
    // A known directory that only gains an entry: no record names it,
    // yet its time changes (issue #110). The second's boundary is
    // crossed first, so that the change shows.
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    write("keep\\added.txt", "e");

    // A run stopped while it replays: the stop cuts short the walk of
    // `dir-new` that the rename needs, so the buffer is abandoned and
    // nothing of it is saved (`Interrupted`).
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

    // Second run: load, resume, replay.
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
        commit_delta(&shared, &mut persistence, delta, &mut journals, &units);
        if journals[0].checkpoint().next_usn >= target {
            break;
        }
    }
    // Directories with their modification times, which a walk reads
    // from each directory itself.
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

    // The replay was saved as it went: a third run starts from its end,
    // with the same index, and has nothing left to read.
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
    // Other roots, exclusions or versions do not resume from this state.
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

/// A poll in which one volume's journal is read and committed and the
/// next one's cannot be read keeps what the first read: its entries,
/// names and position are in the store, and only the second volume is
/// to be scanned again (issue #93).
#[test]
#[ignore = "requires an administrator; reads the temporary directory's volume's journal"]
fn live_a_failed_journal_keeps_what_the_others_committed() {
    use crate::windows::persistence::{Notes, UnitNote};
    use crate::windows::state::{new_index_cell, read_index, write_index};
    use crate::windows::volume::{index_snapshot, VolumeTree};
    use compass_core::SearchIndex;
    use compass_windows::enumerate_volume;

    let temp = TempDir::new();
    let database = TempDir::new();
    let root = std::fs::canonicalize(&temp.0).unwrap();
    let root = root.to_string_lossy();
    let root = PathBuf::from(root.strip_prefix(r"\\?\").unwrap_or(&root));
    std::fs::write(root.join("before.txt"), "b").unwrap();
    // A drive letter no volume has: its journal cannot be read.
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
    let note = scope_note(&healthy, &[], true);
    let volume = volume_root(&root).unwrap();
    let store_path = database.0.join("index.db");

    // A saved index to resume the healthy volume from.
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
        scope
            .walk_into(std::slice::from_ref(&root), |entry| {
                write_index(&index).insert(entry)
            })
            .unwrap();
        let tree = VolumeTree::in_index(Arc::clone(&index), volume.clone(), root_id);
        let mut journals = vec![VolumeJournal::new(volume.clone(), cursor, tree)];
        let resumable = |unit: &Unit| UnitNote {
            scope: scope_note(unit, &[], true),
            resumable: true,
            volume: None,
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
            .replace_all(&read_index(&index), &mut journals, &notes)
            .unwrap();
    }
    std::fs::write(root.join("after.txt"), "a").unwrap();
    let target = query_usn_cursor(&volume).unwrap().next_usn;

    // Resumed: the healthy volume from the store, the other with a
    // journal that cannot be read.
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
    let (watches, watch_rx) = WatchSet::new(database.0.join("data"));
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
        suspended: BTreeSet::new(),
        next_drive_poll: Instant::now(),
        resumed: false,
        held: BTreeSet::new(),
        removed: BTreeSet::new(),
        unloaded: BTreeSet::new(),
        deferred_reasons: Vec::new(),
        unverified: BTreeMap::new(),
        undecided: BTreeSet::new(),
        waiting_arrivals: Vec::new(),
        staged: BTreeMap::new(),
        caught_up: BTreeSet::new(),
    };
    // The broken one first: it does not keep the healthy one from being
    // read to its end in the same poll (issue #39).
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

    // Reopened, the store holds what the healthy volume's journal gave.
    let again = Arc::new(RwLock::new(State::loading()));
    let mut persistence = Persistence::at(store_path);
    assert!(persistence.load_into(&again, &units, &mut keys(&units), |_| true, || true));
    // Loaded (staged, so not searched: it is not served before a replay).
    let cell = again.read().unwrap().index_cell();
    let loaded = crate::windows::state::read_index(&cell)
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
    // The test's own file, by its ID and its folder's: the volume may
    // hold other files of that name.
    let file = file_reference_number(&root.join("after.txt")).unwrap();
    let folder = file_reference_number(&root).unwrap();
    let mut named = false;
    resumed.names_in(&read_index(&index), &mut |id, parent, name, _| {
        named |= id == file && parent == folder && name == "after.txt";
    });
    assert!(named, "the new file's name was not saved");
}

/// A scanner of `roots` without the NTFS backend, whose watches
/// `refuse` decides, on a state that knows nothing yet.
fn watched_scanner(
    roots: Vec<PathBuf>,
    data: PathBuf,
    refuse: impl FnMut(&Path) -> bool + Send + 'static,
) -> (Scanner, SharedState) {
    let (attached, units) = Attached::start(Roots::Listed(roots.clone()), false);
    let shared: SharedState = Arc::new(RwLock::new(State::new(Vec::new())));
    shared.write().unwrap().set_units(units.clone());
    shared
        .write()
        .unwrap()
        .set_missing(attached.missing_conditions());
    let (mut watches, watch_rx) = WatchSet::new(data.clone());
    watches.refuse_with(refuse);
    let (_scan_tx, scan_rx) = mpsc::channel();
    let scanner = Scanner {
        shared: Arc::clone(&shared),
        persistence: Persistence::new(Store::in_memory().unwrap()),
        coverage: OwnedScope {
            roots: units.iter().flat_map(|unit| unit.roots.clone()).collect(),
            exclusions: Vec::new(),
            stop: Arc::new(AtomicBool::new(false)),
        },
        units,
        data_directory: data,
        ntfs_enabled: false,
        create_journals: false,
        watches,
        scan_rx,
        watch_rx,
        unreadable: UnreadableRetry::default(),
        attached,
        suspended: BTreeSet::new(),
        next_drive_poll: Instant::now(),
        resumed: false,
        held: BTreeSet::new(),
        removed: BTreeSet::new(),
        unloaded: BTreeSet::new(),
        deferred_reasons: Vec::new(),
        unverified: BTreeMap::new(),
        undecided: BTreeSet::new(),
        waiting_arrivals: Vec::new(),
        staged: BTreeMap::new(),
        caught_up: BTreeSet::new(),
    };
    (scanner, shared)
}

/// After a rebuild: how many entries are named like each of `names`,
/// and that the index is complete with nothing outstanding.
fn found_complete(shared: &SharedState, names: &[&str]) -> Vec<usize> {
    let state = shared.read().unwrap();
    let status = state.status();
    assert!(status.complete, "{:?}", status.conditions);
    assert!(status.conditions.is_empty(), "{:?}", status.conditions);
    names
        .iter()
        .map(|name| {
            let request = SearchRequest {
                query: Some((*name).into()),
                ..SearchRequest::default()
            };
            state.query(&request).unwrap().entries.len()
        })
        .collect()
}

/// A walk made while its root could not be watched misses what changes
/// before the watch is armed: the root keeps its condition, and its
/// unit is walked again once the watch is armed.
#[test]
fn a_walk_made_unwatched_is_made_again_once_the_watch_is_armed() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("sub").join("before.txt"), "x").unwrap();
    // The watch fails before the walk. The next attempt, after the walk
    // listed `sub`, succeeds, but a file is added to `sub` first.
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

/// A unit waiting for a probe that positively finds its volume (`held`)
/// is not walked by the follow-up of another scan because its watch can
/// be armed now (issue #39): it is walked once that probe comes.
#[test]
fn a_held_unit_is_not_walked_when_its_watch_is_armed_by_another_scan() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("here.txt"), "x").unwrap();
    // Refused before the scan, armed after it.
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
    // A scan of no unit, then the follow-up of the root watched again.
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

/// A unit whose drive goes away leaves the index and the store at once;
/// listed in `config.json`, it says it is missing and asks for no scan,
/// and when the drive is back it is scanned on its own (issue #94).
#[test]
fn a_unit_leaves_with_its_drive_and_is_scanned_when_it_is_back() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("here.txt"), "x").unwrap();
    let (mut scanner, shared) = watched_scanner(vec![root.clone()], temp.0.join("data"), |_| false);
    assert!(scanner
        .rebuild(Plan::All, Vec::new(), None)
        .unwrap()
        .is_empty());
    assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
    let volume = scanner.units[0].volume.clone();
    let stored = |scanner: &mut Scanner| {
        scanner
            .persistence
            .store()
            .unwrap()
            .load_entries()
            .unwrap()
            .len()
    };
    assert!(stored(&mut scanner) > 0);

    let mut journals = Vec::new();
    scanner.depart(&volume, &mut journals);
    assert!(scanner.units.is_empty() && scanner.coverage.roots.is_empty());
    assert_eq!(stored(&mut scanner), 0);
    {
        let state = shared.read().unwrap();
        let status = state.status();
        assert_eq!(status.indexed_entries, 0);
        assert!(!status.complete);
        let codes: Vec<&str> = status.conditions.iter().map(|c| c.code.as_str()).collect();
        assert_eq!(codes, [code::SCAN_DRIVE_MISSING]);
        assert!(state.due().is_empty());
    }
    assert_eq!(scanner.due(&journals), None);

    let plan = scanner
        .arrive(&volume, &mut journals)
        .expect("the listed root is back");
    assert_eq!(scanner.units.len(), 1);
    scanner.rebuild(plan, journals, None).unwrap();
    assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
    assert!(stored(&mut scanner) > 0);
}

/// A probe that finds `volume` (a drive root) holding another volume.
fn another_volume_on(volume: &Path) -> Probed {
    Probed {
        mounted: vec![(
            volume.to_path_buf(),
            compass_windows::VolumeIdentity {
                guid: Some("\\\\?\\Volume{00000000-0000-0000-0000-0000000000ff}\\".into()),
                serial: 0xff,
                root_id: 1,
                journal: compass_windows::JournalState::Absent,
            },
        )],
        unclear: Vec::new(),
    }
}

/// A scanner of one watched root, scanned, with the drive root it is on.
fn scanned_root(temp: &TempDir) -> (Scanner, SharedState, PathBuf) {
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("here.txt"), "x").unwrap();
    let (mut scanner, shared) = watched_scanner(vec![root], temp.0.join("data"), |_| false);
    assert!(scanner
        .rebuild(Plan::All, Vec::new(), None)
        .unwrap()
        .is_empty());
    assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
    let volume = scanner.units[0].volume.clone();
    (scanner, shared, volume)
}

/// A volume that moves to a free letter shows there while its old
/// letter has been missed only once (issue #39): its arrival waits for
/// the poll that settles the old letter, so that what is known of it is
/// parked first and the arrival can resume from it. Then it is taken in.
#[test]
fn a_volume_on_a_free_letter_arrives_once_its_old_letter_is_settled() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let free = ('D'..='Z')
        .rev()
        .map(|letter| PathBuf::from(format!("{letter}:\\")))
        .find(|root| !root.exists())
        .expect("a free drive letter");
    let (mut scanner, shared) =
        watched_scanner(vec![root, free.clone()], temp.0.join("data"), |_| false);
    assert_eq!(scanner.units.len(), 1);
    let volume = scanner.units[0].volume.clone();
    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
    let real = compass_windows::volume_identity(&volume, false).unwrap();
    assert_eq!(
        shared.read().unwrap().fingerprint(&scanner.units[0].key),
        Fingerprint::of(&real).as_ref(),
        "a confirmed scan records who its volume is"
    );
    let moved = || Probed {
        mounted: vec![(free.clone(), real.clone())],
        unclear: Vec::new(),
    };
    let mut journals = Vec::new();
    let mut scan = None;

    // Its old letter missed once: the arrival waits.
    let changes = scanner.attached.observe(moved());
    assert_eq!(changes, [Change::Arrived(free.clone())]);
    scanner.take_in(Some(changes), &mut journals, &mut scan);
    assert_eq!(scanner.waiting_arrivals, std::slice::from_ref(&free));
    assert_eq!(scanner.units.len(), 1);

    // Gone from there: it departs, then the arrival is taken in.
    let changes = scanner.attached.observe(moved());
    assert_eq!(changes, [Change::Departed(volume)]);
    scanner.take_in(Some(changes), &mut journals, &mut scan);
    assert!(scanner.waiting_arrivals.is_empty());
    let keys: Vec<&str> = scanner.units.iter().map(|unit| unit.key.as_str()).collect();
    assert_eq!(keys, [identity(&free)]);
    assert!(scan.is_some_and(|plan| plan.covers(&identity(&free))));
}

/// A unit parked at start because who was on its letter could not be
/// told is neither scanned nor resumed until a poll positively finds a
/// volume there, without its letter changing (issue #39); past its wait
/// it is scanned anyway.
#[test]
fn a_unit_unverified_at_start_waits_for_a_poll_that_tells_its_volume() {
    let temp = TempDir::new();
    let (mut scanner, _shared, volume) = scanned_root(&temp);
    let key = scanner.units[0].key.clone();
    scanner
        .unverified
        .insert(key.clone(), Instant::now() + UNVERIFIED_PATIENCE);
    let mut journals = Vec::new();

    // Held out of scans meanwhile.
    let mut scan = Some(Plan::All);
    scanner.hold_back(&mut scan);
    assert_eq!(scan, None);
    let unclear = Probed {
        mounted: Vec::new(),
        unclear: vec![volume.clone()],
    };
    let changes = scanner.attached.observe(unclear);
    let mut scan = None;
    scanner.take_in(Some(changes), &mut journals, &mut scan);
    assert!(scanner.unverified.contains_key(&key));
    assert_eq!(scan, None);

    // Positively there, with no change of letter: settled. Nothing is
    // parked of this watched unit, so it is scanned.
    let changes = scanner.attached.observe(as_it_is(&volume));
    scanner.take_in(Some(changes), &mut journals, &mut scan);
    assert!(scanner.unverified.is_empty());
    assert!(scan.is_some_and(|plan| plan.covers(&key)));

    // A wait that ends is a scan too, whatever the polls say.
    scanner.unverified.insert(key.clone(), Instant::now());
    let mut scan = None;
    let changes = scanner.attached.observe(Probed {
        mounted: Vec::new(),
        unclear: vec![volume],
    });
    scanner.take_in(Some(changes), &mut journals, &mut scan);
    assert!(scanner.unverified.is_empty());
    assert!(scan.is_some_and(|plan| plan.covers(&key)));
}

/// A unit the start was to resume whose letter no longer held its
/// volume once its cached entries were read, with nothing parked of it
/// (issue #39): neither scanned nor forgotten meanwhile, it waits,
/// indexing, for the polls, however long they take, and what the store
/// holds of it stays through the saves meanwhile. When its volume turns
/// out to have moved to a free letter, that is parked before the arrival
/// there looks for it.
#[test]
fn a_unit_changed_while_its_cache_was_read_is_parked_when_it_moved() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let free = ('D'..='Z')
        .rev()
        .map(|letter| PathBuf::from(format!("{letter}:\\")))
        .find(|root| !root.exists())
        .expect("a free drive letter");
    let (mut scanner, shared) = watched_scanner(
        vec![root.clone(), free.clone()],
        temp.0.join("data"),
        |_| false,
    );
    let unit = scanner.units[0].clone();
    let real = compass_windows::volume_identity(&unit.volume, false).unwrap();
    let saved = Fingerprint::of(&real).expect("a volume with a GUID");
    scanner.persistence = Persistence::at(temp.0.join("index.db"));
    scanner.persistence.save_for_test(
        vec![crate::test_support::entry(
            &root.join("a.txt").to_string_lossy(),
        )],
        &[Checkpoint {
            volume: unit.key.clone(),
            root_id: 5,
            journal_id: 1,
            next_usn: 64,
            renames: Vec::new(),
        }],
        &UnitNotes::from([(
            unit.key.clone(),
            UnitNote {
                scope: scope_note(&unit, &[], false),
                resumable: true,
                volume: Some(saved.clone()),
            },
        )]),
    );
    let plan = StartPlan {
        changed: BTreeSet::from([unit.key.clone()]),
        fingerprints: BTreeMap::from([(unit.key.clone(), saved)]),
        ..StartPlan::default()
    };
    // As `load_into` does for it.
    let units = scanner.units.clone();
    scanner.persistence.keep(&unit, &units);
    let (mut journals, mut scan) = scanner.resume(plan);
    scanner.hold_back(&mut scan);
    assert_eq!(scan, None);
    assert!(scanner.held.contains(&unit.key));
    let status = shared.read().unwrap().status();
    assert!(status.indexing && !status.complete);

    // A save of the whole index meanwhile (a scan of another volume, a
    // retry after a failed write) leaves it as it is.
    let none = UnitNotes::new();
    scanner
        .persistence
        .replace_all(
            &compass_core::SearchIndex::default(),
            &mut [],
            &crate::windows::persistence::Notes {
                units: &none,
                full_scan_unix: None,
                recovery: &[],
            },
        )
        .unwrap();
    let saved = scanner.persistence.saved().unwrap();
    assert!(saved.units.contains_key(&unit.key));
    assert!(saved
        .checkpoints
        .iter()
        .any(|checkpoint| checkpoint.volume == unit.key));

    // Missed on its letter, and there on a free one: the arrival waits.
    let moved = || Probed {
        mounted: vec![(free.clone(), real.clone())],
        unclear: Vec::new(),
    };
    let changes = scanner.attached.observe(moved());
    scanner.take_in(Some(changes), &mut journals, &mut scan);
    assert_eq!(scanner.waiting_arrivals, std::slice::from_ref(&free));
    assert!(scanner.persistence.saved_note(&unit.key).is_some());

    // Gone from its letter: parked, then the arrival is taken in.
    let changes = scanner.attached.observe(moved());
    assert_eq!(changes, [Change::Departed(unit.volume.clone())]);
    scanner.take_in(Some(changes), &mut journals, &mut scan);
    assert!(scanner.persistence.saved_note(&unit.key).is_none());
    let parked = std::fs::read_dir(temp.0.join("parked")).unwrap().count();
    assert_eq!(parked, 1, "what was saved of it is parked");
    let keys: Vec<&str> = scanner.units.iter().map(|unit| unit.key.as_str()).collect();
    assert_eq!(keys, [identity(&free)]);
}

/// A saved drive the start could neither tell nor park, and does not
/// index (the drives could not be listed), stays in the store (issue
/// #39): it is not forgotten as not indexed, and the scans that save the
/// store anew keep it, for as long as no poll tells what is on its
/// letter. Then it is parked, now that it can be.
#[test]
fn a_drive_that_could_not_be_told_nor_parked_is_kept_until_a_poll_tells() {
    let temp = TempDir::new();
    // A file where the parked volumes' folder goes: none can be parked.
    let in_the_way = temp.0.join("parked");
    std::fs::write(&in_the_way, "in the way").unwrap();
    let volume = volume_root(&temp.0).unwrap();
    let key = identity(&volume);
    let unit = units_of(std::slice::from_ref(&volume)).remove(0);
    let mut persistence = Persistence::at(temp.0.join("index.db"));
    persistence.save_for_test(
        vec![crate::test_support::entry(
            &volume.join("a.txt").to_string_lossy(),
        )],
        &[Checkpoint {
            volume: key.clone(),
            root_id: 5,
            journal_id: 1,
            next_usn: 64,
            renames: Vec::new(),
        }],
        &UnitNotes::from([(
            key.clone(),
            UnitNote {
                scope: scope_note(&unit, &[], true),
                resumable: true,
                volume: Some(fingerprint(1)),
            },
        )]),
    );
    let probe = StartProbe {
        found: Box::new(|_| Found::Unclear),
        journal: Box::new(|_| None),
    };
    let plan = plan_start(
        &mut persistence,
        &[],
        &[],
        true,
        &probe,
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(persistence.kept().collect::<Vec<_>>(), [&key]);
    let shared = Arc::new(RwLock::new(State::loading()));
    assert!(persistence.load_into(&shared, &[], &mut plan.resuming.clone(), |_| true, || true));
    assert!(persistence.saved_note(&key).is_some(), "kept at start");

    let (mut scanner, _shared) = watched_scanner(Vec::new(), temp.0.join("data"), |_| false);
    scanner.persistence = persistence;
    let (mut journals, mut scan) = scanner.resume(plan);
    assert_eq!(scanner.undecided, BTreeSet::from([key.clone()]));
    let still_saved = |scanner: &mut Scanner| {
        let saved = scanner.persistence.saved().unwrap();
        saved.units.contains_key(&key)
            && saved
                .checkpoints
                .iter()
                .any(|checkpoint| checkpoint.volume == key)
    };
    // The scans do not wait for it, and keep it.
    scanner.hold_back(&mut scan);
    let plan = scan.take().expect("a scan at once");
    journals = scanner.rebuild(plan, journals, None).unwrap();
    assert!(still_saved(&mut scanner));

    // A poll that cannot read its letter says nothing, however often.
    for _ in 0..3 {
        let changes = scanner.attached.observe(Probed {
            mounted: Vec::new(),
            unclear: vec![volume.clone()],
        });
        scanner.take_in(Some(changes), &mut journals, &mut scan);
    }
    assert!(scanner.undecided.contains(&key));
    assert!(still_saved(&mut scanner));

    // Nothing on its letter: parked.
    std::fs::remove_file(&in_the_way).unwrap();
    let changes = scanner.attached.observe(Probed::default());
    scanner.take_in(Some(changes), &mut journals, &mut scan);
    assert!(scanner.undecided.is_empty());
    assert!(scanner.persistence.saved_note(&key).is_none());
    assert!(!scanner.persistence.is_kept(&key));
    assert_eq!(std::fs::read_dir(&in_the_way).unwrap().count(), 1);
}

/// A journal held while its drive seemed gone is read again only once a
/// poll positively finds its volume (issue #39): a letter that cannot
/// be read says nothing, and reading the journal again would only fail
/// again, every poll.
#[test]
fn a_suspended_journal_waits_for_a_poll_that_finds_its_volume() {
    let temp = TempDir::new();
    let (mut scanner, _shared, volume) = scanned_root(&temp);
    let key = scanner.units[0].key.clone();
    scanner.attached.observe(as_it_is(&volume));
    scanner.suspended.insert(key.clone());
    let unclear = Probed {
        mounted: Vec::new(),
        unclear: vec![volume.clone()],
    };
    let changes = scanner.attached.observe(unclear);
    scanner.take_in(Some(changes), &mut Vec::new(), &mut None);
    assert!(scanner.suspended.contains(&key));
    let changes = scanner.attached.observe(as_it_is(&volume));
    scanner.take_in(Some(changes), &mut Vec::new(), &mut None);
    assert!(scanner.suspended.is_empty());
}

/// Each journal a poll read to its end has caught up on its own, even
/// when another one failed in that poll (issue #39); the one that
/// failed, one still reading and one held for the drive polls have not.
#[test]
fn journals_catch_up_on_their_own_whatever_another_did() {
    let keys = || ["b:", "e:", "f:", "g:"].map(String::from).into_iter();
    let suspended = BTreeSet::from(["g:".to_owned()]);
    let pending = [false, true, false, false];
    assert_eq!(
        caught_up(keys(), &pending, &[2], &suspended),
        BTreeSet::from(["b:".to_owned()])
    );
    assert_eq!(
        caught_up(keys(), &pending, &[], &suspended),
        BTreeSet::from(["b:".to_owned(), "f:".to_owned()])
    );
}

/// A scan asked of a unit whose drive the last poll missed waits for
/// the next poll: gone, the unit leaves without a scan, which would
/// have failed on the missing drive (issue #94); there, it is scanned.
#[test]
fn a_scan_waits_for_the_poll_that_says_whether_its_drive_is_gone() {
    let temp = TempDir::new();
    let (mut scanner, shared, volume) = scanned_root(&temp);
    let key = scanner.units[0].key.clone();
    let mut journals = Vec::new();
    let asked = || Some(Plan::Units(BTreeSet::from([key.clone()])));

    // Missed once, then gone.
    assert!(scanner.attached.observe(Probed::default()).is_empty());
    let mut scan = asked();
    scanner.hold_back(&mut scan);
    assert_eq!(scan, None);
    let gone = scanner.attached.observe(Probed::default());
    assert_eq!(gone, [Change::Departed(volume.clone())]);
    scanner.take_in(Some(gone), &mut journals, &mut scan);
    scanner.hold_back(&mut scan);
    assert_eq!(scan, None);
    assert!(scanner.units.is_empty() && scanner.held.is_empty());
    let status = shared.read().unwrap().status();
    let codes: Vec<&str> = status.conditions.iter().map(|c| c.code.as_str()).collect();
    assert_eq!(codes, [code::SCAN_DRIVE_MISSING]);

    // Missed once, then there again.
    let temp = TempDir::new();
    let (mut scanner, _shared, volume) = scanned_root(&temp);
    assert!(scanner.attached.observe(Probed::default()).is_empty());
    let mut scan = asked();
    scanner.hold_back(&mut scan);
    assert_eq!(scan, None);
    let here = Probed {
        mounted: vec![(
            volume.clone(),
            compass_windows::volume_identity(&volume, false).unwrap(),
        )],
        unclear: Vec::new(),
    };
    let back = scanner.attached.observe(here);
    assert_eq!(back, [Change::Remounted(volume)]);
    scanner.take_in(Some(back), &mut journals, &mut scan);
    scanner.hold_back(&mut scan);
    assert_eq!(scan, asked());
    assert!(scanner.held.is_empty());
}

/// A probe that finds `volume` (a drive root) as it really is.
fn as_it_is(volume: &Path) -> Probed {
    Probed {
        mounted: vec![(
            volume.to_path_buf(),
            compass_windows::volume_identity(volume, false).unwrap(),
        )],
        unclear: Vec::new(),
    }
}

/// A unit whose drive held another volume when its scan ended: what the
/// scan read is not published, the index is still indexing, and the
/// unit is scanned again only once a poll positively finds its volume
/// (issue #94). A poll that cannot tell keeps it waiting.
#[test]
fn a_scan_whose_drive_changed_meanwhile_is_withheld_until_a_poll_finds_the_volume() {
    let temp = TempDir::new();
    let (mut scanner, shared, volume) = scanned_root(&temp);
    let key = scanner.units[0].key.clone();
    let only = || Some(Plan::Units(BTreeSet::from([key.clone()])));
    // The polls take the letter to hold another volume than the one
    // the scan reads.
    scanner.attached.observe(another_volume_on(&volume));
    scanner.next_drive_poll = Instant::now() + DRIVE_POLL_INTERVAL;
    assert!(scanner
        .rebuild(only().unwrap(), Vec::new(), None)
        .unwrap()
        .is_empty());
    assert_eq!(scanner.held, BTreeSet::from([key.clone()]));
    assert!(scanner.next_drive_poll <= Instant::now());
    {
        let state = shared.read().unwrap();
        let status = state.status();
        assert!(status.indexing && !status.complete);
        let request = SearchRequest {
            query: Some("here.txt".into()),
            ..SearchRequest::default()
        };
        assert!(state.query(&request).unwrap().entries.is_empty());
    }
    // Asked for again meanwhile, it still waits.
    let mut scan = only();
    scanner.hold_back(&mut scan);
    assert_eq!(scan, None);

    // A letter that cannot be read says nothing.
    let unclear = Probed {
        mounted: Vec::new(),
        unclear: vec![volume.clone()],
    };
    let changes = scanner.attached.observe(unclear);
    scanner.take_in(Some(changes), &mut Vec::new(), &mut scan);
    assert_eq!(scan, None);
    assert_eq!(scanner.held, BTreeSet::from([key.clone()]));

    // Found as it is: scanned, and then searchable again.
    let changes = scanner.attached.observe(as_it_is(&volume));
    scanner.take_in(Some(changes), &mut Vec::new(), &mut scan);
    scanner.hold_back(&mut scan);
    assert_eq!(scan, only());
    assert!(scanner.held.is_empty());
    scanner.rebuild(scan.unwrap(), Vec::new(), None).unwrap();
    assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
}

/// A path denied to the service is read again only while its drive
/// positively holds its volume: read while the drive is going away, it
/// would be taken for removed (issue #94). It stays due meanwhile.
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
    // Taken to be denied, and gone from the disk as if out of reach.
    let condition = Condition::warning(code::SCAN_ACCESS_DENIED, "access denied")
        .with_path(denied.display().to_string());
    {
        let mut state = shared.write().unwrap();
        let index = state.index_cell();
        state.finish_full_scan(crate::windows::state::FullScan {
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
    scanner.unreadable.paths.insert(key.clone(), Instant::now());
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

    // Missed by the last poll: not read again, and still due.
    scanner.attached.observe(Probed::default());
    scanner.retry_unreadable(None);
    assert_eq!(found(&shared), 1);
    assert_eq!(unreadable(), 1);
    assert!(scanner.unreadable.paths[&key] <= Instant::now());

    // There: read again, and found removed.
    scanner.attached.observe(as_it_is(&volume));
    scanner.retry_unreadable(None);
    assert_eq!(found(&shared), 0);
    assert_eq!(unreadable(), 0);
}

/// A scanned watched root holding `a\b\x.txt` and `here.txt`, with a
/// folder `outside` beside it that holds `b\leak.txt`.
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

/// Replace `root\a` by a junction to `target`, the real folder kept
/// aside as `moved`.
fn replace_a_with_a_junction(temp: &TempDir, target: &Path) {
    let a = temp.0.join("root").join("a");
    rename_with_retry(&a, temp.0.join("moved")).unwrap();
    junction(&a, target);
}

/// Fake that `denied` was found unreadable and is due for a retry.
fn due_as_denied(scanner: &mut Scanner, shared: &SharedState, denied: &Path) {
    let condition = Condition::warning(code::SCAN_ACCESS_DENIED, "access denied")
        .with_path(denied.display().to_string());
    {
        let mut state = shared.write().unwrap();
        let index = state.index_cell();
        state.finish_full_scan(crate::windows::state::FullScan {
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
    scanner.unreadable.paths.insert(key, Instant::now());
}

/// A link a watch reports below a watched root is indexed as the entry
/// it is, as a full scan lists it, and not walked into: what its
/// target holds is out of scope (issue #126).
#[test]
fn a_link_reported_by_a_watch_is_indexed_without_its_target() {
    let temp = TempDir::new();
    let (mut scanner, shared, _volume) = scanned_root(&temp);
    let root = scanner.units[0].roots[0].clone();
    let outside = temp.0.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("insidejunction.txt"), "x").unwrap();
    let link = root.join("linkjunction");
    junction(&link, &outside);

    scanner.apply_watched(std::slice::from_ref(&link));
    assert_eq!(
        found_complete(&shared, &["linkjunction", "insidejunction.txt"]),
        [1, 0]
    );
}

/// A path a watch reported before a folder above it became a link is
/// not in the root any more: it is removed, and nothing is read through
/// the link (issue #126).
#[test]
fn a_path_reported_below_a_folder_that_became_a_link_is_removed() {
    let temp = TempDir::new();
    let (mut scanner, shared, _volume) = scanned_nested_root(&temp);
    let reported = scanner.units[0].roots[0].join("a").join("b");
    replace_a_with_a_junction(&temp, &temp.0.join("outside"));

    scanner.apply_watched(std::slice::from_ref(&reported));
    assert_eq!(found_complete(&shared, &["leak.txt", "x.txt"]), [0, 0]);
}

/// The link above the reported path is ruled out before the path is
/// read: here the read fails with something other than not found, which
/// would otherwise be a condition on the path (issue #126).
#[test]
fn a_link_above_a_path_is_ruled_out_before_the_path_is_read() {
    let temp = TempDir::new();
    let (mut scanner, shared, _volume) = scanned_nested_root(&temp);
    let a = scanner.units[0].roots[0].join("a");
    let reported = a.join("b");
    // A junction to itself: reading what is below it cannot be resolved.
    let moved = temp.0.join("moved");
    rename_with_retry(&a, &moved).unwrap();
    junction(&a, &a);
    let error = std::fs::symlink_metadata(&reported).unwrap_err();
    assert_ne!(error.kind(), std::io::ErrorKind::NotFound, "{error:?}");
    assert!(std::fs::symlink_metadata(&a).is_ok());

    scanner.apply_watched(std::slice::from_ref(&reported));
    assert_eq!(found_complete(&shared, &["x.txt"]), [0]);
}

/// A path denied to the service and replaced by a link is read again as
/// the link it is, not followed, and no longer denied; what the index
/// held below it from before goes, as a walk of the root lists the link
/// alone (issue #126).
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
    junction(&denied, &temp.0.join("outside"));

    scanner.attached.observe(as_it_is(&volume));
    scanner.retry_unreadable(None);
    assert!(shared.read().unwrap().unreadable_paths().is_empty());
    assert_eq!(
        found_complete(&shared, &["denied", "inside.txt", "earlier.txt"]),
        [1, 0, 0]
    );
}

/// The same when the folder above the denied path became the link
/// (issue #126).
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

/// A unit kept in the store while a probe has yet to tell what happened
/// to its volume (issue #39) does not hold up the scans: a scan of the
/// others, which saves the whole index, leaves what the store holds of
/// it as it is. A confirmed scan of the unit itself replaces it.
#[test]
fn scans_keep_what_the_store_holds_of_a_unit_not_told_yet() {
    let temp = TempDir::new();
    let (mut scanner, _shared, _volume) = scanned_root(&temp);
    let elsewhere = Unit {
        key: "z:".into(),
        volume: PathBuf::from("Z:\\"),
        roots: vec![PathBuf::from("Z:\\")],
    };
    let note = UnitNote {
        scope: "z".into(),
        resumable: true,
        volume: Some(fingerprint(7)),
    };
    let mut notes = scanner.persistence.saved().unwrap().units;
    notes.insert(elsewhere.key.clone(), note.clone());
    let checkpoint = Checkpoint {
        volume: elsewhere.key.clone(),
        root_id: 5,
        journal_id: 3,
        next_usn: 96,
        renames: Vec::new(),
    };
    scanner
        .persistence
        .store()
        .unwrap()
        .apply_checkpointed(
            &[crate::test_support::entry("Z:\\kept.txt")],
            &[],
            &[compass_core::VolumeChange {
                checkpoint: checkpoint.clone(),
                files: Vec::new(),
            }],
            &[("units", &serde_json::to_string(&notes).unwrap())],
        )
        .unwrap();
    // Read back, as a start reads the notes.
    assert!(scanner.persistence.saved().is_some());
    let units = scanner.units.clone();
    scanner.persistence.keep(&elsewhere, &units);
    let stored = |scanner: &mut Scanner| -> Vec<String> {
        let mut paths: Vec<String> = scanner
            .persistence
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
    let root = scanner.units[0].roots[0].clone();
    std::fs::write(root.join("later.txt"), "x").unwrap();

    // No scan waits for it, and the save keeps it.
    let mut scan = Some(Plan::All);
    scanner.hold_back(&mut scan);
    assert_eq!(scan, Some(Plan::All));
    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
    let saved = scanner.persistence.saved().unwrap();
    assert_eq!(saved.units.get(&elsewhere.key), Some(&note));
    assert!(saved.checkpoints.contains(&checkpoint));
    let paths = stored(&mut scanner);
    assert!(paths.contains(&"Z:\\kept.txt".to_owned()), "{paths:?}");
    assert!(paths.iter().any(|path| path.ends_with("later.txt")));
    assert!(scanner.persistence.is_kept(&elsewhere.key));

    // A unit scanned, its drive confirmed, is not kept any more.
    let own = scanner.units[0].clone();
    scanner.persistence.keep(&own, &units);
    std::fs::remove_file(root.join("later.txt")).unwrap();
    let plan = Plan::Units(BTreeSet::from([own.key.clone()]));
    scanner.rebuild(plan, Vec::new(), None).unwrap();
    assert!(!scanner.persistence.is_kept(&own.key));
    assert!(!stored(&mut scanner)
        .iter()
        .any(|path| path.ends_with("later.txt")));
    assert!(scanner.persistence.is_kept(&elsewhere.key));
}

/// What a watch reports of a unit whose drive the last poll missed is
/// not read through its letter: the unit is scanned once a poll finds
/// its volume instead (issue #94).
#[test]
fn watched_changes_wait_while_the_drive_may_be_going_away() {
    let temp = TempDir::new();
    let (mut scanner, shared, volume) = scanned_root(&temp);
    let key = scanner.units[0].key.clone();
    let root = scanner.units[0].roots[0].clone();
    let gone = root.join("here.txt");
    std::fs::remove_file(&gone).unwrap();
    scanner.attached.observe(Probed::default());
    scanner.apply_watched(std::slice::from_ref(&gone));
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

/// The codes of the conditions outstanding, and whether the index is
/// complete.
fn outstanding(shared: &SharedState) -> (Vec<String>, bool) {
    let status = shared.read().unwrap().status();
    let codes = status.conditions.into_iter().map(|c| c.code).collect();
    (codes, status.complete)
}

/// What the state said as each scan was published (`outstanding`).
type Publications = Arc<Mutex<Vec<(Vec<String>, bool)>>>;

/// Have the scanner's watches count the scans published, and note what
/// the state says as each is: before the sync after it settles
/// anything.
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

/// A watch that ends while nothing is scanned (issue #99) says so at
/// once: the index is not complete. Its unit is scanned, which watches
/// the root anew, and is complete again once walked with the new watch.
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
            Ok(WatchSignal::Paths(tag, paths))
                if paths.iter().any(|path| path.ends_with("after.txt")) =>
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

/// A loss taken in while the unit's drive was missed by the last probe
/// says so although its scan waits for the next probe (issue #39): the
/// index is not complete meanwhile.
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

/// A scan is never published complete while the watch of a root it
/// walked lost changes or ended, whether that came between the watches'
/// sync before the walk and the walk, or during the walk (issue #99).
/// The root is walked again at once, and the second walk settles it.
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
        // The second walk's publication still shows the loss: the sync
        // right after it settles the root.
        let lost = (vec![code::WATCH_EVENTS_LOST.to_owned()], false);
        assert_eq!(*published.lock().unwrap(), [lost.clone(), lost], "{when:?}");
        assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
    }
}

/// A watch that ends while another unit, or none, is scanned keeps that
/// scan from being published complete, though the root is not walked by
/// it; the scan's sync arms the root anew, and the root keeps what its
/// old watch reported: it is walked again, and only then complete.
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

/// A root whose watch loses changes in every walk is walked again once,
/// then waits `RECOVERY_RETRY` with its condition kept, while another
/// root that could not be watched at first is still settled; drive
/// polls and later passes ask for nothing before the wait is over.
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

/// A watched folder removed ends its watch (issue #99): its unit is
/// scanned once, which cannot watch it, and nothing more is asked while
/// it is missing. Once it is back, the next sync watches it, and it is
/// walked again at once and complete.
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

    // Back: a scan of no unit syncs the watches, which watch it, and the
    // follow-up walks it.
    std::fs::create_dir_all(&gone).unwrap();
    scanner
        .rebuild(Plan::Units(BTreeSet::new()), Vec::new(), None)
        .unwrap();
    assert_eq!(walks.lock().unwrap().len(), 3);
    assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
}

/// What a watch that the drive poll then drops reported, because
/// another volume is on its letter, is not about the volume there now:
/// its paths and its lost changes are ignored, so they cannot undo what
/// the poll did (issue #94).
#[test]
fn a_signal_of_a_watch_the_poll_drops_is_ignored() {
    let temp = TempDir::new();
    let (mut scanner, shared, volume) = scanned_root(&temp);
    let root = scanner.units[0].roots[0].clone();
    std::fs::write(root.join("later.txt"), "x").unwrap();
    let tag = loop {
        if let WatchSignal::Paths(tag, _) = scanner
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
        .send(WatchSignal::Paths(tag, vec![root.join("later.txt")]))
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

/// With every listed root on a drive that is not connected, there is
/// nothing to scan: the scan that drops the cached entries finds no gap
/// of its own, and nothing is due until a drive comes (issue #94).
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

/// A root first watched only after the second walk, while another root
/// of its unit was what had that walk made, is walked a third time.
#[test]
fn a_root_watched_only_after_the_second_walk_is_walked_again() {
    let temp = TempDir::new();
    let (first, second) = (temp.0.join("a"), temp.0.join("b"));
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    // Both fail before the first walk. `a` is watched after it, which
    // has the unit walked again; `b` fails before that walk too, and is
    // watched after it, once a file has been added to it.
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

#[test]
fn scanner_stops_promptly_while_a_client_still_holds_a_rebuild_sender() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    for index in 0..20 {
        std::fs::write(root.join(format!("{index}.txt")), "x").unwrap();
    }
    let shared = Arc::new(RwLock::new(State::new(Vec::new())));
    let (scan_tx, scan_rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let scanner = start_scanner(
        Arc::clone(&shared),
        Persistence::new(Store::in_memory().unwrap()),
        scan_rx,
        Roots::Listed(vec![root.clone()]),
        Vec::new(),
        temp.0.join("data"),
        false,
        false,
        Arc::clone(&stop),
    )
    .unwrap();
    scan_tx.send(ScanTrigger::Full).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while shared.read().unwrap().status().indexed_entries < 21 {
        assert!(Instant::now() < deadline, "initial scan never finished");
        thread::sleep(Duration::from_millis(10));
    }

    // `scan_tx` stays alive, like a pipe client thread blocked on a read.
    stop.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !scanner.is_finished() {
        assert!(
            Instant::now() < deadline,
            "scanner ignored the stop request"
        );
        thread::sleep(Duration::from_millis(10));
    }
    scanner.join().unwrap();
    drop(scan_tx);
}

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_NOTIFY_ACTION_DEVICEQUERYREMOVE, CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED,
    CM_NOTIFY_ACTION_DEVICEREMOVECOMPLETE,
};

fn entries_named(shared: &SharedState, name: &str) -> usize {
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
}

fn stored_entries(scanner: &mut Scanner) -> usize {
    scanner
        .persistence
        .store()
        .unwrap()
        .load_entries()
        .unwrap()
        .len()
}

/// A watched drive about to be removed (issue #104): its unit is held,
/// nothing reads it (a scan asked of it waits), and once the polls miss
/// it twice it departs as any drive that leaves.
#[test]
fn a_drive_being_removed_is_held_unread_and_departs() {
    let temp = TempDir::new();
    let (mut scanner, shared, volume) = scanned_root(&temp);
    let key = scanner.units[0].key.clone();
    let root = scanner.units[0].roots[0].clone();
    let mut journals = Vec::new();
    let mut scan = None;

    scanner
        .watches
        .notify_removal(&root, CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
    scanner.take_in(None, &mut journals, &mut scan);
    assert!(scanner.held.contains(&key));
    assert!(!scanner.watches.is_watched(&root));
    let (codes, complete) = outstanding(&shared);
    assert_eq!(codes, [code::WATCH_EVENTS_LOST]);
    assert!(!complete);
    let mut asked = Some(Plan::Units(BTreeSet::from([key.clone()])));
    scanner.hold_back(&mut asked);
    assert_eq!(asked, None, "not scanned while it leaves");

    scanner
        .watches
        .notify_removal(&root, CM_NOTIFY_ACTION_DEVICEREMOVECOMPLETE);
    scanner.take_in(None, &mut journals, &mut scan);
    assert!(scanner.removed.contains(&key));
    assert!(scanner.attached.observe(Probed::default()).is_empty());
    let gone = scanner.attached.observe(Probed::default());
    assert_eq!(gone, [Change::Departed(volume)]);
    scanner.take_in(Some(gone), &mut journals, &mut scan);
    assert_eq!(scan, None);
    assert!(scanner.units.is_empty() && scanner.removed.is_empty());
    let (codes, _) = outstanding(&shared);
    assert_eq!(codes, [code::SCAN_DRIVE_MISSING]);
}

/// A removal that fails (another program holds the drive): once a poll
/// positively finds the volume, the root is watched again and the unit
/// scanned once, which reads what changed while it was not watched.
#[test]
fn a_removal_that_fails_has_the_drive_watched_again_and_scanned() {
    // The signals taken in before the poll that finds the volume, or
    // both actions before the scanner looks, with a poll due: then the
    // poll comes first.
    for signals_first in [true, false] {
        failed_removal(signals_first);
    }
}

fn failed_removal(signals_first: bool) {
    let temp = TempDir::new();
    let (mut scanner, shared, volume) = scanned_root(&temp);
    let key = scanner.units[0].key.clone();
    let root = scanner.units[0].roots[0].clone();
    let mut journals = Vec::new();
    let mut scan = None;
    scanner
        .watches
        .notify_removal(&root, CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
    std::fs::write(root.join("meanwhile.txt"), "x").unwrap();
    scanner
        .watches
        .notify_removal(&root, CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED);
    if signals_first {
        scanner.take_in(None, &mut journals, &mut scan);
        assert_eq!(scan, None);
        assert!(scanner.held.contains(&key));
    }
    let changes = scanner.attached.observe(as_it_is(&volume));
    scanner.take_in(Some(changes), &mut journals, &mut scan);
    assert_eq!(scan, Some(Plan::Units(BTreeSet::from([key.clone()]))));
    assert!(!scanner.watches.leaving(std::slice::from_ref(&root)));
    let (codes, complete) = outstanding(&shared);
    assert_eq!(codes, [code::WATCH_EVENTS_LOST], "the gap is told");
    assert!(!complete);
    scanner.hold_back(&mut scan);
    scanner
        .rebuild(scan.take().unwrap(), journals, None)
        .unwrap();
    assert!(scanner.watches.is_watched(&root));
    assert_eq!(
        found_complete(&shared, &["here.txt", "meanwhile.txt"]),
        [1, 1]
    );
}

/// A volume removed and back on its letter before any poll missed it
/// (issue #104): a poll after the removal was taken in that positively
/// finds it has its roots watched again, and the unit scanned; a
/// configured folder missing by then only says so, and holds back
/// nothing else.
#[test]
fn a_volume_back_before_a_poll_missed_it_is_watched_again_whatever_folder_is_missing() {
    let temp = TempDir::new();
    let (keep, archive) = (temp.0.join("keep"), temp.0.join("archive"));
    std::fs::create_dir_all(&keep).unwrap();
    std::fs::create_dir_all(&archive).unwrap();
    std::fs::write(keep.join("kept.txt"), "x").unwrap();
    let (mut scanner, shared) = watched_scanner(
        vec![keep.clone(), archive.clone()],
        temp.0.join("data"),
        |_| false,
    );
    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
    let key = scanner.units[0].key.clone();
    let volume = scanner.units[0].volume.clone();
    let mut journals = Vec::new();
    let mut scan = None;
    for root in [&keep, &archive] {
        scanner
            .watches
            .notify_removal(root, CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
        scanner
            .watches
            .notify_removal(root, CM_NOTIFY_ACTION_DEVICEREMOVECOMPLETE);
    }
    scanner.take_in(None, &mut journals, &mut scan);
    assert!(scanner.removed.contains(&key));
    std::fs::remove_dir_all(&archive).unwrap();

    let changes = scanner.attached.observe(as_it_is(&volume));
    assert!(changes.is_empty(), "no poll missed it");
    scanner.take_in(Some(changes), &mut journals, &mut scan);
    assert!(scanner.removed.is_empty());
    assert_eq!(scan, Some(Plan::Units(BTreeSet::from([key]))));
    scanner
        .rebuild(scan.take().unwrap(), journals, None)
        .unwrap();
    assert!(scanner.watches.is_watched(&keep));
    assert!(!scanner.watches.is_watched(&archive));
    assert!(scanner.held.is_empty());
    assert_eq!(entries_named(&shared, "kept.txt"), 1);
    let (codes, _) = outstanding(&shared);
    assert!(
        codes.contains(&code::WATCH_UNAVAILABLE.to_owned()),
        "{codes:?}"
    );
}

/// A removal that comes after the scan was planned, during the sync
/// before its walk: the unit is not read when its turn comes, nothing
/// of it is published, what the store holds of it is kept (to be parked
/// if it leaves), and it waits for a poll.
#[test]
fn a_unit_whose_drive_leaves_before_its_walk_is_not_read_and_its_store_is_kept() {
    let temp = TempDir::new();
    let (mut scanner, shared, _volume) = scanned_root(&temp);
    let key = scanner.units[0].key.clone();
    let root = scanner.units[0].roots[0].clone();
    let before = stored_entries(&mut scanner);
    assert!(before > 0);
    let armed = Arc::new(Mutex::new(false));
    let arm = Arc::clone(&armed);
    let leaving = root.clone();
    scanner.watches.hook_with(move |stage, watches, _| {
        if stage == Stage::Synced && std::mem::take(&mut *arm.lock().unwrap()) {
            watches.notify_removal(&leaving, CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
        }
    });
    *armed.lock().unwrap() = true;
    let mut scan = Some(Plan::Units(BTreeSet::from([key.clone()])));
    scanner.hold_back(&mut scan);
    assert!(scan.is_some(), "planned before the removal");
    scanner.rebuild(scan.unwrap(), Vec::new(), None).unwrap();
    assert!(scanner.held.contains(&key));
    assert!(scanner.unloaded.contains(&key));
    assert!(scanner.persistence.is_kept(&key));
    assert_eq!(stored_entries(&mut scanner), before, "the store kept it");
    assert_eq!(entries_named(&shared, "here.txt"), 0, "nothing published");
    assert!(!outstanding(&shared).1);
}

/// Paths a watch reported, read after the drive began to be removed:
/// nothing is read, and the unit waits for a poll.
#[test]
fn changes_reported_on_a_drive_being_removed_are_not_read() {
    let temp = TempDir::new();
    let (mut scanner, shared, _volume) = scanned_root(&temp);
    let key = scanner.units[0].key.clone();
    let root = scanner.units[0].roots[0].clone();
    std::fs::write(root.join("late.txt"), "x").unwrap();
    scanner
        .watches
        .notify_removal(&root, CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
    scanner.apply_watched(&[root.join("late.txt")]);
    assert_eq!(entries_named(&shared, "late.txt"), 0);
    assert!(scanner.held.contains(&key));
}

/// A root dropped from the targets while its watch cannot close, then
/// scanned again (issue #104): the scan walks it unwatched, saying so;
/// once the old watch has closed, the scanner loop alone arms it and
/// has it walked once, at once, which settles it.
#[test]
fn a_root_whose_old_watch_was_closing_is_armed_and_walked_once_it_is_closed() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("here.txt"), "x").unwrap();
    let (mut scanner, shared) = watched_scanner(vec![root.clone()], temp.0.join("data"), |_| false);
    let gate = scanner.watches.gate();
    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
    let key = scanner.units[0].key.clone();
    // An event its watch's thread is held in: its close waits for it.
    std::fs::write(root.join("held.txt"), "x").unwrap();
    thread::sleep(Duration::from_millis(200));
    scanner.watches.sync(&[], &shared);

    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
    assert!(!scanner.watches.is_watched(&root));
    let (codes, complete) = outstanding(&shared);
    assert_eq!(codes, [code::WATCH_UNAVAILABLE]);
    assert!(!complete);

    gate.open();
    let mut journals = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut scan = None;
    while scan.is_none() {
        assert!(Instant::now() < deadline, "never armed again");
        thread::sleep(Duration::from_millis(10));
        scanner.take_in(None, &mut journals, &mut scan);
    }
    assert_eq!(scan, Some(Plan::Units(BTreeSet::from([key]))));
    assert!(scanner.watches.is_watched(&root));
    scanner
        .rebuild(scan.take().unwrap(), journals, None)
        .unwrap();
    assert_eq!(found_complete(&shared, &["here.txt", "held.txt"]), [1, 1]);
    let mut again = None;
    scanner.take_in(None, &mut Vec::new(), &mut again);
    assert_eq!(again, None, "walked once");
}
