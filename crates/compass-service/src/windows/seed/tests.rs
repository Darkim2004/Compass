use super::*;
use crate::test_support::entry;
use crate::windows::state::State;
use std::sync::{Arc, RwLock};

#[test]
fn denied_files_are_saved_as_the_unlisted_folder_that_holds_them() {
    let condition = |code: &str, path: &str| {
        Condition::warning(code, format!("cannot read {path}")).with_path(path)
    };
    let unlisted = vec![
        condition(code::SCAN_ACCESS_DENIED, "C:\\w\\private"),
        condition(code::SCAN_ACCESS_DENIED, "C:\\w\\private\\deeper"),
        // Every name in it was read on its own: information only.
        condition(code::SCAN_ACCESS_DENIED, "C:\\w\\listable-by-name"),
        condition(code::SCAN_FAILED, "C:\\w\\busy"),
    ];
    let denied = vec![
        condition(code::SCAN_ACCESS_DENIED, "C:\\w\\private\\a.txt"),
        condition(code::SCAN_ACCESS_DENIED, "C:\\w\\private\\deeper\\b.txt"),
        condition(code::SCAN_ACCESS_DENIED, "C:\\w\\private\\c.txt"),
        // Under no unlisted folder: saved as itself.
        condition(code::SCAN_ACCESS_DENIED, "C:\\w\\locked.txt"),
    ];
    let (unreadable, listing) = unreadable_subtrees(unlisted, denied);
    let paths = |conditions: &[Condition]| -> Vec<String> {
        conditions
            .iter()
            .map(|condition| condition.path.clone().unwrap())
            .collect()
    };
    assert_eq!(
        paths(&unreadable),
        [
            "C:\\w\\locked.txt",
            "C:\\w\\private",
            "C:\\w\\private\\deeper"
        ]
    );
    assert!(unreadable
        .iter()
        .all(|condition| condition.severity == Severity::Warning));
    assert_eq!(paths(&listing), ["C:\\w\\listable-by-name", "C:\\w\\busy"]);
    assert!(listing
        .iter()
        .all(|condition| condition.severity == Severity::Info));
}

#[test]
fn a_scan_of_one_unit_keeps_the_others_as_they_were() {
    use crate::windows::test_support::TempDir;
    use compass_core::Store;
    use std::sync::atomic::AtomicBool;

    let temp = TempDir::new();
    let (a, b) = (temp.0.join("a"), temp.0.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("new.txt"), "n").unwrap();
    // On the disk but not indexed: the kept unit is not read.
    std::fs::write(b.join("unread.txt"), "u").unwrap();
    let path = |dir: &Path, name: &str| dir.join(name).to_string_lossy().into_owned();
    let unit = |key: &str, root: &Path| Unit {
        key: key.into(),
        volume: root.to_path_buf(),
        roots: vec![root.to_path_buf()],
    };
    let units = vec![unit("a", &a), unit("b", &b)];
    let denied =
        Condition::warning(code::SCAN_ACCESS_DENIED, "denied").with_path(path(&b, "locked"));
    let shared = Arc::new(RwLock::new(State::new(vec![
        entry(&path(&a, "stale.txt")),
        entry(&path(&b, "cached.txt")),
        // On a unit that is not indexed any more.
        entry("Z:\\gone.txt"),
    ])));
    {
        let mut state = shared.write().unwrap();
        state.set_units(units.clone());
        let index = state.index_cell();
        state.finish_full_scan(FullScan {
            index,
            scanned: ["a", "b"]
                .iter()
                .map(|key| {
                    (
                        key.to_string(),
                        UnitScan {
                            complete: true,
                            conditions: Vec::new(),
                        },
                    )
                })
                .collect(),
            whole: true,
            unreadable: vec![denied.clone()],
            rescan_reason: None,
            awaiting: Vec::new(),
        });
    }
    let full_scan = shared.read().unwrap().status().last_full_scan_unix;
    // Both staged (issue #39): the one scanned is served as it is read,
    // the one kept stays hidden.
    {
        let index = shared.read().unwrap().index_cell();
        let mut index = write_index(&index);
        index.hide(&a.to_string_lossy());
        index.hide(&b.to_string_lossy());
    }
    let cancel = AtomicBool::new(false);
    let roots = vec![a.clone(), b.clone()];
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &cancel,
    };
    let kept_note = UnitNote {
        scope: "b".into(),
        resumable: false,
        volume: None,
    };
    let mut persistence = Persistence::new(Store::in_memory().unwrap());
    let journals = scan_units(
        &shared,
        &mut persistence,
        &scope,
        Rebuild {
            scan: &units[..1],
            keep: &units[1..],
            journals: Vec::new(),
            kept_notes: UnitNotes::from([("b".to_owned(), kept_note.clone())]),
            kept_recovery: vec![denied.clone()],
            scope_notes: BTreeMap::from([("a".to_owned(), "a".to_owned())]),
            last_full_scan_unix: Some(7),
            missing_roots: false,
            confirmed: &|_| true,
            fingerprint: &|_| None,
            disturbed: &Vec::new,
            admitted: &|_| true,
            journal_maker: None,
        },
        false,
        None,
    )
    .unwrap();
    assert!(journals.is_empty());

    let state = shared.read().unwrap();
    let hidden: Vec<String> = state.index().hidden().to_vec();
    assert_eq!(
        hidden,
        [compass_core::path_identity_key(&b.to_string_lossy())]
    );
    let mut indexed: Vec<String> = state
        .index()
        .active_entries()
        .map(|entry| entry.path)
        .collect();
    indexed.sort();
    assert_eq!(
        indexed,
        [
            a.to_string_lossy().into_owned(),
            path(&a, "new.txt"),
            path(&b, "cached.txt")
        ]
    );
    // The kept unit keeps its denied path; the scan is not a full one.
    assert_eq!(state.recovery(), std::slice::from_ref(&denied));
    assert_eq!(state.status().last_full_scan_unix, full_scan);
    drop(state);
    let saved = persistence.saved().unwrap();
    assert_eq!(saved.units["b"], kept_note);
    assert_eq!(saved.units["a"].scope, "a");
    // Walked, not followed through a journal.
    assert!(!saved.units["a"].resumable);
    assert_eq!(saved.recovery, [denied]);
    assert_eq!(saved.full_scan_unix, Some(7));
}

#[test]
fn partial_publish_keeps_other_volumes_cached_results() {
    let shared = Arc::new(RwLock::new(State::new(vec![
        entry("C:\\old\\stale.txt"),
        entry("D:\\keep\\cached.txt"),
    ])));
    publish_partial_volume(&shared, &[PathBuf::from("C:\\")], |index| {
        index.insert(entry("C:\\fresh\\named.txt"))
    });
    let state = shared.read().unwrap();
    let mut paths: Vec<_> = state
        .index()
        .active_entries()
        .map(|entry| entry.path)
        .collect();
    paths.sort();
    assert_eq!(paths, vec!["C:\\fresh\\named.txt", "D:\\keep\\cached.txt"]);
    assert!(state.status().scan_in_progress);
}

#[test]
fn a_volume_is_indexed_from_its_walk_and_drops_names_that_vanished() {
    use crate::windows::test_support::TempDir;
    use std::sync::atomic::AtomicBool;

    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.txt"), "abc").unwrap();
    std::fs::write(root.join("b.txt"), "x").unwrap();
    let named_only = |name: &str| Entry {
        path: root.join(name).to_string_lossy().into_owned(),
        name: name.into(),
        size: None,
        created: None,
        modified: None,
        is_dir: false,
        attributes: 0,
    };
    // The MFT knew a.txt and a file deleted since; b.txt is a second
    // name (hard link) that only the walk reports.
    let named = vec![named_only("a.txt"), named_only("gone.txt")];
    let shared = Arc::new(RwLock::new(State::new(vec![entry("D:\\other.txt")])));
    let cancel = AtomicBool::new(false);
    let roots = vec![root.clone()];
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &cancel,
    };
    publish_partial_volume(&shared, &roots, |index| index.extend(named));
    let mut seed = Seed::default();
    let mut tree = VolumeTree::in_index(Arc::clone(&seed.index), root.clone(), 0);
    assert!(seed_volume(
        &shared.read().unwrap().index_cell(),
        &scope,
        &root,
        &roots,
        &mut tree,
        None,
        Vec::new,
        &mut seed
    ));
    let mut found: Vec<(String, Option<u64>)> = read_index(&seed.index)
        .active_entries()
        .filter(|entry| !entry.is_dir)
        .map(|entry| (entry.name.clone(), entry.size))
        .collect();
    found.sort();
    assert_eq!(
        found,
        vec![("a.txt".into(), Some(3)), ("b.txt".into(), Some(1))]
    );
    assert!(!seed.incomplete);
}

#[test]
fn hard_links_found_by_the_walk_are_registered_and_read_from_the_file() {
    use crate::windows::test_support::TempDir;
    use compass_windows::file_reference_number;
    use std::sync::atomic::AtomicBool;

    let temp = TempDir::new();
    let root = temp.0.join("root");
    let (one, two) = (root.join("one"), root.join("two"));
    std::fs::create_dir_all(&one).unwrap();
    std::fs::create_dir_all(&two).unwrap();
    let (a, b) = (one.join("a.txt"), two.join("b.txt"));
    std::fs::write(&a, "x").unwrap();
    std::fs::hard_link(&a, &b).unwrap();
    std::fs::write(one.join("single.txt"), "single").unwrap();
    // Written through `a`: the copy of the size that the directory
    // `two` keeps for `b` is not refreshed.
    std::fs::write(&a, "now eleven!").unwrap();

    // The enumeration reported the file under one name only.
    let root_id = file_reference_number(&root).unwrap();
    let one_id = file_reference_number(&one).unwrap();
    let two_id = file_reference_number(&two).unwrap();
    let file_id = file_reference_number(&a).unwrap();
    let mut seed = Seed::default();
    let mut tree = VolumeTree::in_index(Arc::clone(&seed.index), root.clone(), root_id);
    tree.insert(one_id, root_id, "one", true);
    tree.insert(two_id, root_id, "two", true);
    tree.note_name(file_id, one_id, "a.txt");

    let shared = Arc::new(RwLock::new(State::new(Vec::new())));
    let cancel = AtomicBool::new(false);
    let roots = vec![root.clone()];
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &cancel,
    };
    assert!(seed_volume(
        &shared.read().unwrap().index_cell(),
        &scope,
        &root,
        &roots,
        &mut tree,
        None,
        Vec::new,
        &mut seed
    ));
    let mut sizes: Vec<(String, Option<u64>)> = read_index(&seed.index)
        .active_entries()
        .filter(|entry| !entry.is_dir)
        .map(|entry| (entry.name, entry.size))
        .collect();
    sizes.sort();
    assert_eq!(
        sizes,
        vec![
            ("a.txt".into(), Some(11)),
            ("b.txt".into(), Some(11)),
            ("single.txt".into(), Some(6)),
        ]
    );
    assert_eq!(
        read_index(&seed.index).len(),
        6,
        "three directories and three files"
    );
    // The tree now knows both names, so journal records for the file
    // refresh both; other files gained their one name.
    assert!(tree.has_several_names(file_id));
    assert_eq!(tree.links(file_id).len(), 2);
    let single = file_reference_number(&one.join("single.txt")).unwrap();
    assert_eq!(tree.links(single).len(), 1);
    assert!(!seed.incomplete && seed.conditions.is_empty());
}

#[test]
fn a_file_whose_other_name_is_outside_the_roots_is_read_from_the_file() {
    // Issue #37: the enumeration reports the file under its name inside
    // the roots, the walk sees only that name, and the file was last
    // written through its other one, so the inside listing is stale.
    use crate::windows::test_support::TempDir;
    use compass_windows::{file_reference_number, NtfsRecord};
    use std::sync::atomic::AtomicBool;

    let temp = TempDir::new();
    let (root, out) = (temp.0.join("root"), temp.0.join("out"));
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    let (inside, outside) = (sub.join("a.txt"), out.join("b.txt"));
    std::fs::write(&inside, "x").unwrap();
    std::fs::hard_link(&inside, &outside).unwrap();
    let id = |path: &Path| file_reference_number(path).unwrap();
    let (volume_id, root_id, sub_id, out_id) = (id(&temp.0), id(&root), id(&sub), id(&out));
    let file_id = id(&outside);
    // Last, since opening a name refreshes its directory's copy.
    std::fs::write(&outside, "now eleven!").unwrap();

    let mut seed = Seed::default();
    let mut tree = VolumeTree::in_index(Arc::clone(&seed.index), temp.0.clone(), volume_id);
    tree.insert(root_id, volume_id, "root", true);
    tree.insert(sub_id, root_id, "sub", true);
    tree.insert(out_id, volume_id, "out", true);
    tree.note_name(file_id, sub_id, "a.txt");
    let name = |parent, name: &str| NtfsRecord {
        file_reference_number: file_id,
        parent_file_reference_number: parent,
        name: name.into(),
        name_is_unicode: true,
        attributes: attribute::ARCHIVE,
    };
    let linked = vec![name(sub_id, "a.txt"), name(out_id, "b.txt")];

    let shared = Arc::new(RwLock::new(State::new(Vec::new())));
    let cancel = AtomicBool::new(false);
    let roots = vec![root.clone()];
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &cancel,
    };
    assert!(seed_volume(
        &shared.read().unwrap().index_cell(),
        &scope,
        &temp.0,
        &roots,
        &mut tree,
        None,
        || linked,
        &mut seed
    ));
    let sizes: Vec<(String, Option<u64>)> = read_index(&seed.index)
        .active_entries()
        .filter(|entry| !entry.is_dir)
        .map(|entry| (entry.name, entry.size))
        .collect();
    assert_eq!(sizes, vec![("a.txt".into(), Some(11))]);
    // Journal records about the outside name now refresh the inside one.
    assert_eq!(tree.links(file_id).len(), 2);
    assert!(!seed.incomplete && seed.conditions.is_empty());
}

#[test]
fn names_directly_in_a_root_are_not_taken_for_second_names() {
    // Issue #53: the walk reported the root without its file ID, so the
    // enumeration's names of the files directly in it looked like other
    // names of those files, which were then read again by ID.
    use crate::windows::test_support::TempDir;
    use compass_windows::{file_reference_number, NtfsRecord, VolumeSnapshot};
    use std::sync::atomic::AtomicBool;

    let temp = TempDir::new();
    let mid = temp.0.join("mid");
    let root = mid.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let file = root.join("a.txt");
    std::fs::write(&file, "abc").unwrap();
    let id = |path: &Path| file_reference_number(path).unwrap();
    let (volume_id, mid_id, root_id, file_id) = (id(&temp.0), id(&mid), id(&root), id(&file));
    let record = |id, parent, name: &str, attributes| NtfsRecord {
        file_reference_number: id,
        parent_file_reference_number: parent,
        name: name.into(),
        name_is_unicode: true,
        attributes,
    };
    // What the enumeration reports: one name per file.
    let snapshot = VolumeSnapshot {
        volume_root: temp.0.clone(),
        root_file_reference_number: volume_id,
        records: vec![
            record(mid_id, volume_id, "mid", attribute::DIRECTORY),
            record(root_id, mid_id, "root", attribute::DIRECTORY),
            record(file_id, root_id, "a.txt", attribute::ARCHIVE),
        ],
    };

    let cancel = AtomicBool::new(false);
    let roots = vec![root.clone()];
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &cancel,
    };
    let mut early = SearchIndex::default();
    let (enumerated, _) = index_snapshot(&mut early, snapshot, |path| scope.contains(path), true);

    // What `seed_volume` does before reading files with several names.
    let seed = Seed::default();
    let mut tree = VolumeTree::in_index(Arc::clone(&seed.index), temp.0.clone(), volume_id);
    let mut linked = Vec::new();
    scope
        .walk_with_refs(&roots, |entry, file| {
            if tree.index_walked(entry, file) {
                linked.extend(file.map(|file| file.id));
            }
        })
        .unwrap();
    // The walk alone names the root by its ID. Without that, whether
    // the file below was taken for a hard link depended on the order
    // of the IDs, in which the enumeration's names are taken over.
    assert_eq!(tree.known_path(root_id).as_ref(), Some(&root));
    linked.extend(tree.adopt_names(&early, enumerated));
    // The file in the root is not reported. The root itself may be:
    // the walk did not reach its parent, whose name can be taken over
    // after the root's, and a directory is then read once and skipped.
    assert!(!linked.contains(&file_id), "{linked:?}");
    assert!(linked.iter().all(|&id| id == root_id), "{linked:?}");
    for (id, path) in [(file_id, &file), (root_id, &root), (mid_id, &mid)] {
        assert_eq!(tree.links(id).len(), 1, "{}", path.display());
        assert_eq!(tree.known_path(id).as_ref(), Some(path));
    }
}

/// What `seed_ntfs` does with one volume after enumerating it.
fn run_volume_pipeline(
    shared: &SharedState,
    persistence: &mut Persistence,
    scope: &Scope,
    volume: &Path,
    named: Vec<Entry>,
) {
    publish_partial_volume(shared, scope.roots, |index| index.extend(named));
    let mut seed = Seed::default();
    let mut tree = VolumeTree::in_index(Arc::clone(&seed.index), volume.to_path_buf(), 0);
    assert!(seed_volume(
        &shared.read().unwrap().index_cell(),
        scope,
        volume,
        scope.roots,
        &mut tree,
        None,
        Vec::new,
        &mut seed
    ));
    seed.finish_unit("");
    let notes = Notes {
        units: &UnitNotes::new(),
        full_scan_unix: None,
        recovery: &[],
    };
    publish_seed(
        shared,
        persistence,
        seed,
        &notes,
        true,
        "full scan",
        None,
        Vec::new(),
        Instant::now(),
        &Vec::new,
    );
}

/// Peak heap of the full-scan pipeline after MFT enumeration (partial
/// publish, metadata walk, merge, persist, final index), on a real tree
/// and without administrator rights. The names the MFT would report are
/// taken from a first walk, and the cached index of a previous scan is
/// live, as after a service restart:
///
/// `cargo test -p compass-service --release scan_pipeline_memory_peak -- --ignored --nocapture --test-threads=1`
///
/// `COMPASS_MEASURE_ROOT` selects the tree (default `C:\Windows`).
#[test]
#[ignore = "walks a real directory tree twice"]
fn scan_pipeline_memory_peak() {
    use crate::test_support::{live_heap, peak_heap, reset_peak_heap};
    use crate::windows::persistence::Persistence;
    use crate::windows::test_support::TempDir;
    use compass_core::Store;
    use std::sync::atomic::AtomicBool;

    let root = PathBuf::from(
        std::env::var("COMPASS_MEASURE_ROOT").unwrap_or_else(|_| "C:\\Windows".into()),
    );
    let cancel = AtomicBool::new(false);
    let roots = vec![root.clone()];
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &cancel,
    };
    let mib = |bytes: usize| bytes as f64 / (1024.0 * 1024.0);
    let start = live_heap().0;
    let walked = scope.walk(&roots).unwrap().entries;
    let count = walked.len();
    let named: Vec<Entry> = walked
        .iter()
        .map(|entry| Entry {
            size: None,
            created: None,
            modified: None,
            ..entry.clone()
        })
        .collect();
    let shared = Arc::new(RwLock::new(State::new(walked)));
    let cached = live_heap().0 - start;
    let dir = TempDir::new();
    let mut persistence = Persistence::new(Store::open(dir.0.join("index.db")).unwrap());
    let before = live_heap().0;
    reset_peak_heap();
    let started = Instant::now();
    run_volume_pipeline(&shared, &mut persistence, &scope, &root, named);
    let elapsed = started.elapsed();
    let after = live_heap().0;
    eprintln!(
        "{count} entries under {}: cached index + MFT names {:.1} MiB; pipeline peak {:.1} MiB \
             above them; steady index {:.1} MiB; {elapsed:.1?}",
        root.display(),
        mib(cached),
        mib(peak_heap() - before),
        mib(after - start - (before - start - cached)),
    );
    print_index_report(&shared.read().unwrap().index().memory_report(), count);
    // The tree can change between the two walks.
    let indexed = shared.read().unwrap().status().indexed_entries;
    assert!(
        indexed.abs_diff(count) < count / 100 + 10,
        "{indexed} indexed"
    );
}

/// Private bytes of this process, as Task Manager's "commit size".
fn private_bytes() -> usize {
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        cb: u32,
        page_faults: u32,
        sizes: [usize; 8],
        private_usage: usize,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut std::ffi::c_void,
            counters: *mut Counters,
            size: u32,
        ) -> i32;
    }
    let mut counters = Counters {
        cb: std::mem::size_of::<Counters>() as u32,
        ..Counters::default()
    };
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
    assert!(ok != 0, "K32GetProcessMemoryInfo failed");
    counters.private_usage
}

/// Where the service's memory goes on a real volume, structure by
/// structure, following the NTFS full-scan pipeline. Run it alone so the
/// counting allocator sees nothing else:
///
/// `cargo test -p compass-service --release live_memory_breakdown -- --ignored --nocapture --test-threads=1`
///
/// `COMPASS_MEASURE_VOLUME` selects the volume (default `C:\`).
#[test]
#[ignore = "requires an administrator; reads a whole NTFS volume"]
fn live_memory_breakdown() {
    use crate::test_support::live_heap;
    use crate::windows::test_support::TempDir;
    use compass_core::Store;
    use std::sync::atomic::AtomicBool;

    let volume =
        PathBuf::from(std::env::var("COMPASS_MEASURE_VOLUME").unwrap_or_else(|_| "C:\\".into()));
    let cancel = AtomicBool::new(false);
    let roots = vec![volume.clone()];
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &cancel,
    };
    let mib = |bytes: usize| bytes as f64 / (1024.0 * 1024.0);
    let mut last = live_heap();
    let mut step = |label: &str| {
        let now = live_heap();
        eprintln!(
            "{label:<40} live {:>7.1} MiB ({:>+7.1})  blocks {:>9} ({:>+9})  private {:>7.1} MiB",
            mib(now.0),
            mib(now.0) - mib(last.0),
            now.1,
            now.1 as isize - last.1 as isize,
            mib(private_bytes())
        );
        last = now;
    };
    step("baseline");
    let snapshot = enumerate_volume(&volume, &cancel).unwrap();
    let records = snapshot.records.len();
    step("MFT snapshot (transient)");
    let root_id = snapshot.root_file_reference_number;
    // What a full scan publishes first: every name the enumeration
    // reported, as files known by ID, and a record for each in scope.
    let mut early = SearchIndex::default();
    let (enumerated, _) = index_snapshot(&mut early, snapshot, |path| scope.contains(path), true);
    early.shrink_to_fit();
    let named_count = early.len();
    step("early index: names by ID + name-only records");
    // Then the index that stays, built by the walk.
    let index = crate::windows::state::new_index_cell(SearchIndex::default());
    let mut tree = VolumeTree::in_index(Arc::clone(&index), volume.clone(), root_id);
    let (mut path_bytes, mut name_bytes) = (0usize, 0usize);
    scope
        .walk_with_refs(&roots, |entry, file| {
            path_bytes += entry.path.len();
            name_bytes += entry.name.len();
            tree.index_walked(entry, file);
        })
        .unwrap();
    step("+ index built by the metadata walk");
    let several = tree.adopt_names(&early, enumerated).len();
    write_index(&index).shrink_to_fit();
    step("+ names the walk did not reach");
    drop(early);
    step("one index, files known by ID (steady state)");
    let count = read_index(&index).len();
    {
        let dir = TempDir::new();
        let mut store = Store::open(dir.0.join("index.db")).unwrap();
        store
            .save_entries(read_index(&index).active_entries())
            .unwrap();
        step("+ open SQLite store after a full save");
    }

    let report = read_index(&index).memory_report();
    eprintln!();
    eprintln!(
        "volume {}: {records} MFT records, {named_count} early-publish names, {count} walked entries",
        volume.display()
    );
    eprintln!(
        "average path {:.1} bytes, average name {:.1} bytes",
        path_bytes as f64 / count as f64,
        name_bytes as f64 / count as f64
    );
    eprintln!(
        "files known by ID: {} ({several} named differently by the enumeration and the walk); \
             {} nodes for {} records",
        read_index(&index).file_count(tree.volume_id()),
        report.nodes,
        report.entries
    );
    print_index_report(&report, count);
    drop(tree);
}

fn print_index_report(report: &compass_core::MemoryReport, count: usize) {
    let mib = |bytes: usize| bytes as f64 / (1024.0 * 1024.0);
    eprintln!(
        "index estimate {:.1} MiB ({:.0} bytes per entry): {} entries, {} slots, {} nodes, \
             {} heap blocks",
        mib(report.total()),
        report.total() as f64 / count.max(1) as f64,
        report.entries,
        report.slots,
        report.nodes,
        report.allocations
    );
    for (label, bytes) in [
        ("nodes", report.node_structs),
        ("record slots", report.slot_structs),
        ("names", report.names),
        ("child lookup", report.children),
        ("file ID lookup", report.file_ids),
        ("trigram postings", report.trigrams),
    ] {
        eprintln!(
            "  {label:<20} {:>7.1} MiB  {:>5.1}%",
            mib(bytes),
            100.0 * bytes as f64 / report.total() as f64
        );
    }
    eprintln!(
        "  ({} distinct trigrams, {} postings, {:.1} per entry, {:.2} bytes per posting)",
        report.trigram_count,
        report.trigram_postings,
        report.trigram_postings as f64 / count.max(1) as f64,
        report.trigrams as f64 / report.trigram_postings.max(1) as f64
    );
}
