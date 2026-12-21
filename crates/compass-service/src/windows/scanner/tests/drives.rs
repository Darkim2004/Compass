use super::*;
use crate::windows::drives::{Change, Found};
use crate::windows::scanner::journals::caught_up;
use crate::windows::scanner::start::StartPlan;
use compass_core::condition::code;
use compass_core::Checkpoint;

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
    assert_eq!(stored(&mut scanner), 0, "a watched unit stores no entries");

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
    assert_eq!(stored(&mut scanner), 0, "a watched unit stores no entries");
}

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

    let changes = scanner.attached.observe(moved());
    assert_eq!(changes, [Change::Arrived(free.clone())]);
    scanner.take_in(Some(changes), &mut journals, &mut scan);
    assert_eq!(scanner.waiting_arrivals, std::slice::from_ref(&free));
    assert_eq!(scanner.units.len(), 1);

    let changes = scanner.attached.observe(moved());
    assert_eq!(changes, [Change::Departed(volume)]);
    scanner.take_in(Some(changes), &mut journals, &mut scan);
    assert!(scanner.waiting_arrivals.is_empty());
    let keys: Vec<&str> = scanner.units.iter().map(|unit| unit.key.as_str()).collect();
    assert_eq!(keys, [identity(&free)]);
    assert!(scan.is_some_and(|plan| plan.covers(&identity(&free))));
}

#[test]
fn a_unit_unverified_at_start_waits_for_a_poll_that_tells_its_volume() {
    let temp = TempDir::new();
    let (mut scanner, _shared, volume) = scanned_root(&temp);
    let key = scanner.units[0].key.clone();
    scanner
        .unverified
        .insert(key.clone(), Instant::now() + UNVERIFIED_PATIENCE);
    let mut journals = Vec::new();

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

    let changes = scanner.attached.observe(as_it_is(&volume));
    scanner.take_in(Some(changes), &mut journals, &mut scan);
    assert!(scanner.unverified.is_empty());
    assert!(scan.is_some_and(|plan| plan.covers(&key)));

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
                scope: scope_note(&unit, &[], &[], false),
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
    let units = scanner.units.clone();
    scanner.persistence.keep(&unit, &units);
    let (mut journals, mut scan) = scanner.resume(plan);
    scanner.hold_back(&mut scan);
    assert_eq!(scan, None);
    assert!(scanner.held.contains(&unit.key));
    let status = shared.read().unwrap().status();
    assert!(status.indexing && !status.complete);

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
            &[],
        )
        .unwrap();
    let saved = scanner.persistence.saved().unwrap();
    assert!(saved.units.contains_key(&unit.key));
    assert!(saved
        .checkpoints
        .iter()
        .any(|checkpoint| checkpoint.volume == unit.key));

    let moved = || Probed {
        mounted: vec![(free.clone(), real.clone())],
        unclear: Vec::new(),
    };
    let changes = scanner.attached.observe(moved());
    scanner.take_in(Some(changes), &mut journals, &mut scan);
    assert_eq!(scanner.waiting_arrivals, std::slice::from_ref(&free));
    assert!(scanner.persistence.saved_note(&unit.key).is_some());

    let changes = scanner.attached.observe(moved());
    assert_eq!(changes, [Change::Departed(unit.volume.clone())]);
    scanner.take_in(Some(changes), &mut journals, &mut scan);
    assert!(scanner.persistence.saved_note(&unit.key).is_none());
    let parked = std::fs::read_dir(temp.0.join("parked")).unwrap().count();
    assert_eq!(parked, 1, "what was saved of it is parked");
    let keys: Vec<&str> = scanner.units.iter().map(|unit| unit.key.as_str()).collect();
    assert_eq!(keys, [identity(&free)]);
}

#[test]
fn a_drive_that_could_not_be_told_nor_parked_is_kept_until_a_poll_tells() {
    let temp = TempDir::new();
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
                scope: scope_note(&unit, &[], &[], true),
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
    scanner.hold_back(&mut scan);
    let plan = scan.take().expect("a scan at once");
    journals = scanner.rebuild(plan, journals, None).unwrap();
    assert!(still_saved(&mut scanner));

    for _ in 0..3 {
        let changes = scanner.attached.observe(Probed {
            mounted: Vec::new(),
            unclear: vec![volume.clone()],
        });
        scanner.take_in(Some(changes), &mut journals, &mut scan);
    }
    assert!(scanner.undecided.contains(&key));
    assert!(still_saved(&mut scanner));

    std::fs::remove_file(&in_the_way).unwrap();
    let changes = scanner.attached.observe(Probed::default());
    scanner.take_in(Some(changes), &mut journals, &mut scan);
    assert!(scanner.undecided.is_empty());
    assert!(scanner.persistence.saved_note(&key).is_none());
    assert!(!scanner.persistence.is_kept(&key));
    assert_eq!(std::fs::read_dir(&in_the_way).unwrap().count(), 1);
}

#[test]
fn a_suspended_journal_waits_for_a_poll_that_finds_its_volume() {
    let temp = TempDir::new();
    let (mut scanner, _shared, volume) = scanned_root(&temp);
    let key = scanner.units[0].key.clone();
    scanner.attached.observe(as_it_is(&volume));
    scanner.unreachable_journals.insert(key.clone());
    let unclear = Probed {
        mounted: Vec::new(),
        unclear: vec![volume.clone()],
    };
    let changes = scanner.attached.observe(unclear);
    scanner.take_in(Some(changes), &mut Vec::new(), &mut None);
    assert!(scanner.unreachable_journals.contains(&key));
    let changes = scanner.attached.observe(as_it_is(&volume));
    scanner.take_in(Some(changes), &mut Vec::new(), &mut None);
    assert!(scanner.unreachable_journals.is_empty());
}

#[test]
fn journals_catch_up_on_their_own_whatever_another_did() {
    let keys = || ["b:", "e:", "f:", "g:"].map(String::from).into_iter();
    let unreachable_journals = BTreeSet::from(["g:".to_owned()]);
    let pending = [false, true, false, false];
    assert_eq!(
        caught_up(keys(), &pending, &[2], &unreachable_journals),
        BTreeSet::from(["b:".to_owned()])
    );
    assert_eq!(
        caught_up(keys(), &pending, &[], &unreachable_journals),
        BTreeSet::from(["b:".to_owned(), "f:".to_owned()])
    );
}
