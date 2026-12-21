use super::*;
use crate::windows::drives::Change;
use compass_core::condition::code;
use compass_core::Checkpoint;

#[test]
fn the_scope_note_tells_apart_what_is_indexed_but_not_how_it_is_spelled() {
    let unit = |roots: &[&str]| Unit {
        key: "c:/".into(),
        volume: PathBuf::from("C:\\"),
        roots: roots.iter().map(PathBuf::from).collect(),
    };
    let note = |roots: &[&str], exclusions: &[&str], ntfs_enabled| {
        let exclusions: Vec<PathBuf> = exclusions.iter().map(PathBuf::from).collect();
        scope_note(&unit(roots), &[], &exclusions, ntfs_enabled)
    };
    let two = &["C:\\Users", "C:\\Data"];
    let noted = note(two, &["C:\\Users\\Temp", "D:\\Temp"], true);
    assert_eq!(
        noted,
        note(&["c:/data/", "c:\\users"], &["c:\\USERS\\temp"], true)
    );
    for other in [
        note(&["C:\\Users"], &["C:\\Users\\Temp"], true),
        note(two, &[], true),
        note(two, &["C:\\Users\\Temp"], false),
        note(&["C:\\Users", "C:\\Data", "C:\\Users\\Temp"], &[], true),
        note(two, &["C:\\Users\\Temp", "C:\\"], true),
    ] {
        assert_ne!(noted, other);
    }
}

#[test]
fn a_linked_root_changes_the_scope_note_of_the_drive_that_holds_it_and_no_other() {
    let unit = |key: &str, root: &str| Unit {
        key: key.into(),
        volume: PathBuf::from(root),
        roots: vec![PathBuf::from(root)],
    };
    let (holding, other) = (unit("p:", "P:\\"), unit("e:", "E:\\"));
    let link = unit("p:/mnt", "P:\\mnt");
    let without = [holding.clone(), other.clone()];
    let with = [holding.clone(), link.clone(), other.clone()];
    let note = |unit: &Unit, units: &[Unit]| scope_note(unit, units, &[], true);
    assert_ne!(note(&holding, &with), note(&holding, &without));
    assert_eq!(note(&other, &with), note(&other, &without));
    assert_eq!(note(&link, &with), note(&link, &[]));
}

#[test]
fn plans_cover_their_units_and_grow_to_everything() {
    let units = |keys: &[&str]| Plan::Units(keys.iter().map(|key| key.to_string()).collect());
    let mut plan = None;
    Plan::add(&mut plan, units(&["c:/"]));
    Plan::add(&mut plan, units(&["e:/"]));
    assert_eq!(plan, Some(units(&["c:/", "e:/"])));
    assert!(plan.as_ref().unwrap().covers("e:/") && !plan.as_ref().unwrap().covers("f:/"));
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

#[test]
fn a_scan_waits_for_the_poll_that_says_whether_its_drive_is_gone() {
    let temp = TempDir::new();
    let (mut scanner, shared, volume) = scanned_root(&temp);
    let key = scanner.units[0].key.clone();
    let mut journals = Vec::new();
    let asked = || Some(Plan::Units(BTreeSet::from([key.clone()])));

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

#[test]
fn a_scan_whose_drive_changed_meanwhile_is_withheld_until_a_poll_finds_the_volume() {
    let temp = TempDir::new();
    let (mut scanner, shared, volume) = scanned_root(&temp);
    let key = scanner.units[0].key.clone();
    let only = || Some(Plan::Units(BTreeSet::from([key.clone()])));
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
    let mut scan = only();
    scanner.hold_back(&mut scan);
    assert_eq!(scan, None);

    let unclear = Probed {
        mounted: Vec::new(),
        unclear: vec![volume.clone()],
    };
    let changes = scanner.attached.observe(unclear);
    scanner.take_in(Some(changes), &mut Vec::new(), &mut scan);
    assert_eq!(scan, None);
    assert_eq!(scanner.held, BTreeSet::from([key.clone()]));

    let changes = scanner.attached.observe(as_it_is(&volume));
    scanner.take_in(Some(changes), &mut Vec::new(), &mut scan);
    scanner.hold_back(&mut scan);
    assert_eq!(scan, only());
    assert!(scanner.held.is_empty());
    scanner.rebuild(scan.unwrap(), Vec::new(), None).unwrap();
    assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
}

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

    let mut scan = Some(Plan::All);
    scanner.hold_back(&mut scan);
    assert_eq!(scan, Some(Plan::All));
    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
    let saved = scanner.persistence.saved().unwrap();
    assert_eq!(saved.units.get(&elsewhere.key), Some(&note));
    assert!(saved.checkpoints.contains(&checkpoint));
    let paths = stored(&mut scanner);
    assert_eq!(paths, ["Z:\\kept.txt"], "a watched unit stores no entries");
    assert!(scanner.persistence.is_kept(&elsewhere.key));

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
