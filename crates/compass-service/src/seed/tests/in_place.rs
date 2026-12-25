use super::*;

#[test]
fn a_unit_the_index_holds_nothing_of_is_scanned_without_copying_the_others() {
    use crate::test_support::TempDir;
    use compass_core::Store;
    use std::sync::atomic::AtomicBool;

    let temp = TempDir::new();
    let (kept, arriving) = (temp.0.join("kept"), temp.0.join("arriving"));
    std::fs::create_dir_all(&kept).unwrap();
    std::fs::create_dir_all(arriving.join("sub")).unwrap();
    std::fs::write(arriving.join("sub").join("new.txt"), "n").unwrap();
    let path = |dir: &Path, name: &str| dir.join(name).to_string_lossy().into_owned();
    let unit = |key: &str, root: &Path| Unit {
        key: key.into(),
        volume: root.to_path_buf(),
        roots: vec![root.to_path_buf()],
    };
    let units = vec![unit("kept", &kept), unit("arriving", &arriving)];
    for (confirmed, append_limit) in [
        (true, APPEND_LIMIT),
        (false, APPEND_LIMIT),
        (true, 0),
        (false, 0),
    ] {
        let shared: SharedState = Arc::new(RwLock::new(State::new(vec![named(&path(
            &kept,
            "cached.txt",
        ))])));
        shared.write().unwrap().set_units(units.clone());
        let live = shared.read().unwrap().index_cell();
        let cancel = AtomicBool::new(false);
        let roots = vec![kept.clone(), arriving.clone()];
        let scope = Scope {
            roots: &roots,
            exclusions: &[],
            cancel: &cancel,
        };
        let mut persistence = Persistence::new(Store::in_memory().unwrap());
        scan_units(
            &shared,
            &mut persistence,
            &scope,
            Rebuild {
                scan: &units[1..],
                keep: &units[..1],
                journals: Vec::new(),
                kept_notes: UnitNotes::new(),
                kept_recovery: Vec::new(),
                scope_notes: BTreeMap::new(),
                last_full_scan_unix: None,
                missing_roots: false,
                confirmed: &|_| confirmed,
                fingerprint: &|_| None,
                verify: &|| {},
                disturbed: &Vec::new,
                admitted: &|_| true,
                encrypted: &|_, _| {},
                journal_maker: None,
                append_limit,
            },
            false,
            None,
        )
        .unwrap();
        let state = shared.read().unwrap();
        assert_eq!(
            Arc::ptr_eq(&live, &state.index_cell()),
            append_limit > 0,
            "appended in place"
        );
        let indexed: Vec<String> = state
            .index()
            .active_entries()
            .map(|entry| entry.path)
            .collect();
        let expected = match confirmed {
            true => vec![
                path(&kept, "cached.txt"),
                arriving.to_string_lossy().into_owned(),
                path(&arriving, "sub"),
                path(&arriving.join("sub"), "new.txt"),
            ],
            false => vec![path(&kept, "cached.txt")],
        };
        let mut sorted_tail = indexed[1..].to_vec();
        sorted_tail.sort();
        let mut expected_tail = expected[1..].to_vec();
        expected_tail.sort();
        assert_eq!(indexed[0], expected[0], "kept records come first");
        assert_eq!(sorted_tail, expected_tail, "confirmed {confirmed}");
        assert!(!state.status().scan_in_progress);
    }
}

struct Watched {
    temp: crate::test_support::TempDir,
    units: Vec<Unit>,
}

impl Watched {
    fn new() -> Self {
        let temp = crate::test_support::TempDir::new();
        let (kept, watched) = (temp.0.join("kept"), temp.0.join("watched"));
        std::fs::create_dir_all(&kept).unwrap();
        std::fs::create_dir_all(watched.join("was_dir")).unwrap();
        for name in ["same.txt", "gone.txt", "grows.txt", "case.txt", "was_file"] {
            std::fs::write(watched.join(name), "n").unwrap();
        }
        std::fs::write(watched.join("was_dir").join("inside.txt"), "n").unwrap();
        let unit = |key: &str, root: &Path| Unit {
            key: key.into(),
            volume: root.to_path_buf(),
            roots: vec![root.to_path_buf()],
        };
        let units = vec![unit("kept", &kept), unit("watched", &watched)];
        Self { temp, units }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.temp.0.join("watched").join(name)
    }

    fn change(&self) {
        std::fs::remove_file(self.path("gone.txt")).unwrap();
        std::fs::write(self.path("grows.txt"), "longer").unwrap();
        std::fs::rename(self.path("case.txt"), self.path("Case.txt")).unwrap();
        std::fs::remove_file(self.path("was_file")).unwrap();
        std::fs::create_dir(self.path("was_file")).unwrap();
        std::fs::write(self.path("was_file").join("child.txt"), "n").unwrap();
        std::fs::remove_dir_all(self.path("was_dir")).unwrap();
        std::fs::write(self.path("was_dir"), "n").unwrap();
        std::fs::write(self.path("new.txt"), "n").unwrap();
    }

    // Indexed, the watched unit scanned after the kept one.
    fn indexed(&self) -> (SharedState, Persistence) {
        let cached = named(
            &self
                .temp
                .0
                .join("kept")
                .join("cached.txt")
                .to_string_lossy(),
        );
        let shared: SharedState = Arc::new(RwLock::new(State::new(vec![cached])));
        shared.write().unwrap().set_units(self.units.clone());
        let mut persistence = Persistence::new(compass_core::Store::in_memory().unwrap());
        self.scan(&shared, &mut persistence, APPEND_LIMIT, true);
        (shared, persistence)
    }

    fn scan(
        &self,
        shared: &SharedState,
        persistence: &mut Persistence,
        append_limit: usize,
        confirmed: bool,
    ) -> bool {
        let live = shared.read().unwrap().index_cell();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let roots: Vec<PathBuf> = self
            .units
            .iter()
            .flat_map(|unit| unit.roots.clone())
            .collect();
        let scope = Scope {
            roots: &roots,
            exclusions: &[],
            cancel: &cancel,
        };
        scan_units(
            shared,
            persistence,
            &scope,
            Rebuild {
                scan: &self.units[1..],
                keep: &self.units[..1],
                journals: Vec::new(),
                kept_notes: UnitNotes::new(),
                kept_recovery: Vec::new(),
                scope_notes: BTreeMap::new(),
                last_full_scan_unix: None,
                missing_roots: false,
                confirmed: &|_| confirmed,
                fingerprint: &|_| None,
                verify: &|| {},
                disturbed: &Vec::new,
                admitted: &|_| true,
                encrypted: &|_, _| {},
                journal_maker: None,
                append_limit,
            },
            false,
            None,
        )
        .unwrap();
        assert!(!persistence.dirty());
        let in_place = Arc::ptr_eq(&live, &shared.read().unwrap().index_cell());
        in_place
    }
}

fn sorted_records(shared: &SharedState) -> Vec<Entry> {
    let mut records: Vec<Entry> = shared.read().unwrap().index().active_entries().collect();
    records.sort_by(|left, right| left.path.cmp(&right.path));
    records
}

fn slots(shared: &SharedState) -> usize {
    shared.read().unwrap().index().memory_report().slots
}

#[test]
fn a_rescan_that_finds_nothing_changed_leaves_the_index_as_it_is() {
    let watched = Watched::new();
    let (shared, mut persistence) = watched.indexed();
    // A kept record after the unit's: a copy of the others would move it before them.
    let later = watched.units[0].roots[0].join("later.txt");
    write_index(&shared.read().unwrap().index_cell()).insert(named(&later.to_string_lossy()));
    let (order, used) = (slot_order(&shared), slots(&shared));
    assert!(watched.scan(&shared, &mut persistence, APPEND_LIMIT, true));
    assert_eq!(slot_order(&shared), order);
    assert_eq!(slots(&shared), used, "no record was added again");
}

#[test]
fn a_rescan_applied_in_place_equals_one_rebuilt_with_the_others() {
    let watched = Watched::new();
    let (applied, mut applied_store) = watched.indexed();
    let (rebuilt, mut rebuilt_store) = watched.indexed();
    watched.change();
    assert!(watched.scan(&applied, &mut applied_store, APPEND_LIMIT, true));
    assert!(!watched.scan(&rebuilt, &mut rebuilt_store, 0, true));

    let records = sorted_records(&applied);
    assert_eq!(records, sorted_records(&rebuilt));
    assert_eq!(stored(&mut applied_store), stored(&mut rebuilt_store));
    let is_dir = |name: &str| {
        let path = watched.path(name).to_string_lossy().into_owned();
        records
            .iter()
            .find(|entry| entry.path == path)
            .map(|entry| entry.is_dir)
    };
    assert_eq!(is_dir("gone.txt"), None);
    assert_eq!(is_dir("case.txt"), None);
    assert_eq!(is_dir("Case.txt"), Some(false));
    assert_eq!(is_dir("was_file"), Some(true));
    assert_eq!(is_dir("was_dir"), Some(false));
    assert_eq!(is_dir("was_dir\\inside.txt"), None);
    assert_eq!(is_dir("new.txt"), Some(false));
}

#[test]
fn a_rescan_counts_what_it_removes_against_the_limit() {
    let watched = Watched::new();
    for (append_limit, in_place) in [(2, false), (4, true)] {
        let (shared, mut persistence) = watched.indexed();
        for name in ["same.txt", "gone.txt", "grows.txt"] {
            std::fs::remove_file(watched.path(name)).unwrap();
        }
        assert_eq!(
            watched.scan(&shared, &mut persistence, append_limit, true),
            in_place,
            "limit {append_limit}"
        );
        for name in ["same.txt", "gone.txt", "grows.txt"] {
            std::fs::write(watched.path(name), "n").unwrap();
        }
    }
}

#[test]
fn a_rescan_that_is_not_confirmed_leaves_nothing_of_the_unit() {
    let watched = Watched::new();
    let (shared, mut persistence) = watched.indexed();
    let root = watched.units[1].roots[0].to_string_lossy().into_owned();
    shared
        .read()
        .unwrap()
        .index_cell()
        .write()
        .unwrap()
        .hide(&root);
    assert!(watched.scan(&shared, &mut persistence, APPEND_LIMIT, false));
    let records = sorted_records(&shared);
    assert_eq!(records.len(), 1);
    assert!(records[0].path.ends_with("cached.txt"));
    assert!(shared.read().unwrap().index().hidden().is_empty());
}

#[test]
fn a_rescan_serves_what_was_hidden_of_the_unit_and_of_no_other() {
    let watched = Watched::new();
    let (shared, mut persistence) = watched.indexed();
    let [kept, scanned] = [0, 1].map(|at| watched.units[at].roots[0].to_string_lossy());
    {
        let index = shared.read().unwrap().index_cell();
        let mut index = write_index(&index);
        index.hide(&kept);
        index.hide(&scanned);
    }
    assert!(watched.scan(&shared, &mut persistence, APPEND_LIMIT, true));
    assert_eq!(
        shared.read().unwrap().index().hidden(),
        [compass_core::path_identity_key(&kept)]
    );
}

#[test]
fn a_link_scanned_beside_its_drive_changes_nothing_of_the_drive() {
    use crate::test_support::{directory_link, TempDir};

    let temp = TempDir::new();
    let [drive, other, target] = ["drive", "other", "target"].map(|name| temp.0.join(name));
    let link = drive.join("mnt");
    for folder in [&drive, &other, &target] {
        std::fs::create_dir_all(folder).unwrap();
    }
    directory_link(&link, &target);
    std::fs::write(target.join("new.txt"), "n").unwrap();
    std::fs::write(other.join("other.txt"), "n").unwrap();
    let own = |root: &Path| Unit {
        key: compass_core::path_identity_key(&root.to_string_lossy()),
        volume: root.to_path_buf(),
        roots: vec![root.to_path_buf()],
    };
    let units = [own(&drive), own(&link), own(&other)];
    let text = |path: PathBuf| path.to_string_lossy().into_owned();
    let (cached, stale) = (text(drive.join("cached.txt")), text(link.join("gone.txt")));
    let roots = [drive.clone(), link.clone(), other.clone()];
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &cancel,
    };

    for append_limit in [APPEND_LIMIT, 0] {
        let shared: SharedState = Arc::new(RwLock::new(State::new(vec![
            named(&cached),
            named(&text(link.clone())),
            named(&stale),
        ])));
        shared.write().unwrap().set_units(units.to_vec());
        let live = shared.read().unwrap().index_cell();
        let names = [(20, 5, "cached.txt"), (21, 5, "mnt")];
        let mut journals = vec![journal_in(&live, &drive.to_string_lossy(), &names)];
        let note_units = no_notes();
        let notes = Notes {
            units: &note_units,
            full_scan_unix: Some(7),
            recovery: &[],
        };
        let mut persistence = Persistence::new(compass_core::Store::in_memory().unwrap());
        persistence
            .replace_all(&read_index(&live), &mut journals, &notes, &units)
            .unwrap();
        let before = stored(&mut persistence);
        assert_eq!(before.0, [named(&cached)]);
        assert_eq!((before.1.len(), before.2), (1, 2));

        for (scanned, expected) in [
            (1, vec!["cached.txt", "mnt", "new.txt"]),
            (
                2,
                vec!["cached.txt", "mnt", "new.txt", "other", "other.txt"],
            ),
        ] {
            let live = shared.read().unwrap().index_cell();
            let keep: Vec<Unit> = (0..3)
                .filter(|at| *at != scanned)
                .map(|at| units[at].clone())
                .collect();
            journals = scan_units(
                &shared,
                &mut persistence,
                &scope,
                Rebuild {
                    scan: &units[scanned..=scanned],
                    keep: &keep,
                    journals,
                    kept_notes: UnitNotes::new(),
                    kept_recovery: Vec::new(),
                    scope_notes: BTreeMap::new(),
                    last_full_scan_unix: Some(7),
                    missing_roots: false,
                    confirmed: &|_| true,
                    fingerprint: &|_| None,
                    verify: &|| {},
                    disturbed: &Vec::new,
                    admitted: &|_| true,
                    encrypted: &|_, _| {},
                    journal_maker: None,
                    append_limit,
                },
                false,
                None,
            )
            .unwrap();
            let state = shared.read().unwrap();
            let in_place = Arc::ptr_eq(&live, &state.index_cell());
            assert_eq!(in_place, append_limit > 0, "scan of {scanned}");
            let index = state.index();
            let mut found: Vec<String> = index.active_entries().map(|entry| entry.name).collect();
            found.sort();
            assert_eq!(found, expected);
            assert!(!persistence.dirty());
            assert_eq!(stored(&mut persistence), before);
            let mut held = Vec::new();
            journals[0].names_in(&index, &mut |id, parent, name| {
                held.push((id, parent, name.to_owned()))
            });
            assert_eq!(
                held,
                names.map(|(id, parent, name)| (id, parent, name.to_owned()))
            );
        }
        let mut whole = Persistence::new(compass_core::Store::in_memory().unwrap());
        let index = shared.read().unwrap().index_cell();
        whole
            .replace_all(&read_index(&index), &mut journals, &notes, &units)
            .unwrap();
        assert_eq!(stored(&mut whole), before);
    }
}
