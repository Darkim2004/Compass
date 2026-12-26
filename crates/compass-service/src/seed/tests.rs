use super::*;
use crate::state::State;
use crate::test_support::entry;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

#[cfg(windows)] // A rescan is applied in place only below a drive letter.
mod in_place;

#[test]
fn denied_files_are_saved_as_the_unlisted_folder_that_holds_them() {
    let condition = |code: &str, path: &str| {
        Condition::warning(code, format!("cannot read {path}")).with_path(path)
    };
    let unlisted = vec![
        condition(code::SCAN_ACCESS_DENIED, "/mnt/c/w/private"),
        condition(code::SCAN_ACCESS_DENIED, "/mnt/c/w/private/deeper"),
        condition(code::SCAN_ACCESS_DENIED, "/mnt/c/w/listable-by-name"),
        condition(code::SCAN_FAILED, "/mnt/c/w/busy"),
    ];
    let denied = vec![
        condition(code::SCAN_ACCESS_DENIED, "/mnt/c/w/private/a.txt"),
        condition(code::SCAN_ACCESS_DENIED, "/mnt/c/w/private/deeper/b.txt"),
        condition(code::SCAN_ACCESS_DENIED, "/mnt/c/w/private/c.txt"),
        condition(code::SCAN_ACCESS_DENIED, "/mnt/c/w/locked.txt"),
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
            "/mnt/c/w/locked.txt",
            "/mnt/c/w/private",
            "/mnt/c/w/private/deeper"
        ]
    );
    assert!(unreadable
        .iter()
        .all(|condition| condition.severity == Severity::Warning));
    assert_eq!(
        paths(&listing),
        ["/mnt/c/w/listable-by-name", "/mnt/c/w/busy"]
    );
    assert!(listing
        .iter()
        .all(|condition| condition.severity == Severity::Info));
}

#[test]
fn a_scan_of_one_unit_keeps_the_others_as_they_were() {
    use crate::test_support::TempDir;
    use compass_core::Store;
    use std::sync::atomic::AtomicBool;

    let temp = TempDir::new();
    let (a, b) = (temp.0.join("a"), temp.0.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("new.txt"), "n").unwrap();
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
                            ..UnitScan::default()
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
        scanned_unix: None,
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
            verify: &|| {},
            disturbed: &Vec::new,
            admitted: &|_| true,
            encrypted: &|_, _| {},
            journal_maker: None,
            append_limit: 0,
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
    assert_eq!(state.recovery(), std::slice::from_ref(&denied));
    assert_eq!(state.status().last_full_scan_unix, full_scan);
    let volumes = state.status().volumes;
    let scanned_unix = volumes[0].last_scan_unix;
    assert!(scanned_unix.is_some() && volumes[1].last_scan_unix.is_none());
    assert_eq!(volumes[0].followed, Followed::Watch);
    drop(state);
    let saved = persistence.saved().unwrap();
    assert_eq!(saved.units["b"], kept_note);
    assert_eq!(saved.units["a"].scope, "a");
    assert!(!saved.units["a"].resumable);
    assert_eq!(saved.units["a"].scanned_unix, scanned_unix);
    assert!(
        saved.recovery.is_empty(),
        "a watched unit's denied paths are not stored"
    );
    assert_eq!(saved.full_scan_unix, Some(7));
}

#[test]
fn partial_publish_keeps_the_cached_results_of_other_volumes_and_links() {
    let shared = Arc::new(RwLock::new(State::new(vec![
        entry("/mnt/c/old/stale.txt"),
        entry("/mnt/c/mnt/linked.txt"),
        entry("/mnt/d/keep/cached.txt"),
    ])));
    let scope = Scope {
        roots: &[PathBuf::from("/mnt/c")],
        exclusions: &[PathBuf::from("/mnt/c/mnt")],
        cancel: &std::sync::atomic::AtomicBool::new(false),
    };
    publish_partial_volume(&shared, &scope, "/mnt/c", |index| {
        index.insert(entry("/mnt/c/fresh/named.txt"))
    });
    let state = shared.read().unwrap();
    let mut paths: Vec<_> = state
        .index()
        .active_entries()
        .map(|entry| entry.path)
        .collect();
    paths.sort();
    assert_eq!(
        paths,
        [
            "/mnt/c/fresh/named.txt",
            "/mnt/c/mnt/linked.txt",
            "/mnt/d/keep/cached.txt"
        ]
    );
    assert!(state.status().scan_in_progress);
}

#[test]
fn a_volume_is_indexed_from_its_walk_and_drops_names_that_vanished() {
    use crate::test_support::TempDir;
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
        access: Default::default(),
        inode: 0,
        linked: false,
    };
    let named = vec![named_only("a.txt"), named_only("gone.txt")];
    let shared = Arc::new(RwLock::new(State::new(vec![entry("D:\\other.txt")])));
    let cancel = AtomicBool::new(false);
    let roots = vec![root.clone()];
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &cancel,
    };
    publish_partial_volume(&shared, &scope, "c:", |index| index.extend(named));
    let mut seed = Seed::default();
    let mut tree = VolumeTree::in_index(Arc::clone(&seed.index), root.clone(), 0);
    assert!(seed_volume(
        &shared.read().unwrap().index_cell(),
        &scope,
        &root,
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

#[cfg(windows)] // Files are read by ID only on Windows.
#[test]
fn hard_links_found_by_the_walk_are_registered_and_read_from_the_file() {
    use crate::test_support::TempDir;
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
    std::fs::write(&a, "now eleven!").unwrap();

    let root_id = file_reference_number(&root).unwrap();
    let one_id = file_reference_number(&one).unwrap();
    let two_id = file_reference_number(&two).unwrap();
    let file_id = file_reference_number(&a).unwrap();
    let mut seed = Seed::default();
    let mut tree = VolumeTree::in_index(Arc::clone(&seed.index), root.clone(), root_id);
    tree.insert(one_id, root_id, "one");
    tree.insert(two_id, root_id, "two");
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
    assert!(tree.has_several_names(file_id));
    assert_eq!(tree.links(file_id).len(), 2);
    let single = file_reference_number(&one.join("single.txt")).unwrap();
    assert_eq!(tree.links(single).len(), 1);
    assert!(!seed.incomplete && seed.conditions.is_empty());
}

#[cfg(windows)] // Files are read by ID only on Windows.
#[test]
fn a_file_whose_other_name_is_outside_the_roots_is_read_from_the_file() {
    use crate::test_support::TempDir;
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
    std::fs::write(&outside, "now eleven!").unwrap();

    let mut seed = Seed::default();
    let mut tree = VolumeTree::in_index(Arc::clone(&seed.index), temp.0.clone(), volume_id);
    tree.insert(root_id, volume_id, "root");
    tree.insert(sub_id, root_id, "sub");
    tree.insert(out_id, volume_id, "out");
    tree.note_name(file_id, sub_id, "a.txt");
    let name = |parent, name: &str| NtfsRecord {
        file_reference_number: file_id,
        parent_file_reference_number: parent,
        name: name.into(),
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
    assert_eq!(tree.links(file_id).len(), 2);
    assert!(!seed.incomplete && seed.conditions.is_empty());
}

#[cfg(windows)] // Files are read by ID only on Windows.
#[test]
fn names_directly_in_a_root_are_not_taken_for_second_names() {
    use crate::test_support::TempDir;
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
        attributes,
    };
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
    let enumerated = index_snapshot(&mut early, snapshot, |path| scope.contains(path), true);

    let seed = Seed::default();
    let mut tree = VolumeTree::in_index(Arc::clone(&seed.index), temp.0.clone(), volume_id);
    let mut linked = Vec::new();
    scope
        .walk_with_refs(|entry, file| {
            if tree.index_walked(entry, file) {
                linked.extend(file.map(|file| file.id));
            }
        })
        .unwrap();
    assert_eq!(tree.known_path(root_id).as_ref(), Some(&root));
    linked.extend(tree.adopt_names(&early, enumerated));
    assert!(!linked.contains(&file_id), "{linked:?}");
    assert!(linked.iter().all(|&id| id == root_id), "{linked:?}");
    for (id, path) in [(file_id, &file), (root_id, &root), (mid_id, &mid)] {
        assert_eq!(tree.links(id).len(), 1, "{}", path.display());
        assert_eq!(tree.known_path(id).as_ref(), Some(path));
    }
}

fn run_volume_pipeline(
    shared: &SharedState,
    persistence: &mut Persistence,
    scope: &Scope,
    volume: &Path,
    named: Vec<Entry>,
) {
    publish_partial_volume(shared, scope, "c:", |index| index.extend(named));
    let mut seed = Seed::default();
    let mut tree = VolumeTree::in_index(Arc::clone(&seed.index), volume.to_path_buf(), 0);
    assert!(seed_volume(
        &shared.read().unwrap().index_cell(),
        scope,
        volume,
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
        &[],
        true,
        Outcome {
            what: "full scan",
            rescan_reason: None,
            awaiting: Vec::new(),
            started: Instant::now(),
            verify: &|| {},
            disturbed: &Vec::new,
        },
    );
}

#[test]
#[ignore = "walks a real directory tree twice"]
fn scan_pipeline_memory_peak() {
    use crate::persistence::Persistence;
    use crate::test_support::TempDir;
    use crate::test_support::{live_heap, peak_heap, reset_peak_heap};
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
    let indexed = shared.read().unwrap().status().indexed_entries;
    assert!(
        indexed.abs_diff(count) < count / 100 + 10,
        "{indexed} indexed"
    );
}

#[cfg(windows)]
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

#[cfg(windows)]
#[test]
#[ignore = "requires an administrator; reads a whole NTFS volume"]
fn live_memory_breakdown() {
    use crate::test_support::live_heap;
    use crate::test_support::TempDir;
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
    let mut early = SearchIndex::default();
    let enumerated = index_snapshot(&mut early, snapshot, |path| scope.contains(path), true);
    early.shrink_to_fit();
    let named_count = early.len();
    step("early index: names by ID + name-only records");
    let index = crate::state::new_index_cell(SearchIndex::default());
    let mut tree = VolumeTree::in_index(Arc::clone(&index), volume.clone(), root_id);
    let (mut path_bytes, mut name_bytes) = (0usize, 0usize);
    scope
        .walk_with_refs(|entry, file| {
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
    eprintln!();
    eprintln!("{}", read_index(&index).census());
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

fn named(path: &str) -> Entry {
    Entry {
        path: path.into(),
        name: Path::new(path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.into()),
        size: Some(1),
        created: None,
        modified: None,
        is_dir: false,
        attributes: 0,
        access: Default::default(),
        inode: 0,
        linked: false,
    }
}

fn drive_unit(key: &str, volume: &str, root: &str) -> Unit {
    Unit {
        key: key.into(),
        volume: PathBuf::from(volume),
        roots: vec![PathBuf::from(root)],
    }
}

#[cfg(not(windows))]
#[test]
fn a_disk_is_scanned_alone_unless_another_is_mounted_in_it() {
    let disk = |point: &str| drive_unit(point, point, point);
    let (system, home, boot) = (disk("/"), disk("/home"), disk("/boot/efi"));
    let one = std::slice::from_ref::<Unit>;
    assert!(stands_apart(one(&boot), &[system.clone(), home.clone()]));
    assert!(stands_apart(one(&home), one(&system)));
    assert!(!stands_apart(one(&system), one(&home)));
    assert!(!stands_apart(one(&boot), one(&disk("/srv/../boot"))));
    assert!(!stands_apart(one(&boot), one(&disk("srv"))));
}

#[cfg(windows)] // Drive letters.
#[test]
fn units_are_scanned_alone_only_when_they_hold_no_path_of_another() {
    let kept = drive_unit("c:", "C:\\", "C:\\keep");
    let arriving = drive_unit("d:", "D:\\", "D:\\");
    let one = std::slice::from_ref::<Unit>;
    assert!(stands_apart(one(&arriving), one(&kept)));
    assert!(!stands_apart(&[], one(&kept)));
    assert!(!stands_apart(one(&arriving), &[]));
    let nested_in_one_unit = Unit {
        roots: vec![PathBuf::from("C:\\"), PathBuf::from("C:\\keep")],
        ..kept.clone()
    };
    assert!(stands_apart(one(&arriving), one(&nested_in_one_unit)));
    let drive = drive_unit("d:", "D:\\", "D:\\");
    let link = drive_unit("d:/mnt", "D:\\mnt", "D:\\mnt");
    let pair = [drive.clone(), link.clone()];
    assert!(stands_apart(one(&link), &[drive.clone(), kept.clone()]));
    assert!(stands_apart(one(&kept), &pair), "both are kept");
    assert!(!stands_apart(&pair, one(&kept)), "both are scanned");
    assert!(!stands_apart(one(&drive), &[link, kept.clone()]));
    for (scan, keep) in [
        (
            drive_unit("d:", "D:\\", "D:\\"),
            drive_unit("x", "D:\\", "D:\\sub"),
        ),
        (
            arriving.clone(),
            drive_unit("c:", "C:\\", "\\\\?\\C:\\keep\\..\\docs"),
        ),
        (
            arriving.clone(),
            drive_unit("c:", "C:\\", "C:\\keep\\..\\docs"),
        ),
        (
            arriving.clone(),
            drive_unit("s", "\\\\server\\share\\", "\\\\server\\share\\x"),
        ),
        (drive_unit("d:", "D:\\", "\\\\?\\D:\\"), kept.clone()),
    ] {
        assert!(
            !stands_apart(one(&scan), one(&keep)),
            "{scan:?} beside {keep:?}"
        );
    }
}

#[test]
fn a_volume_whose_old_names_would_not_fit_twice_is_not_scanned_alone() {
    let unit = drive_unit("d:", "D:\\", "D:\\");
    let scan = std::slice::from_ref(&unit);
    let mut live = SearchIndex::new(vec![named("D:\\a.txt")]);
    assert!(names_fit(&live, scan, 0), "a volume with no names");
    let volume = live.add_volume("D:\\", 5);
    live.add_name(volume, 40, 5, "a.txt");
    let names = live.file_count(volume);
    assert!(names_fit(&live, scan, 2 * names));
    assert!(!names_fit(&live, scan, 2 * names - 1));
}

#[cfg(windows)]
struct FreshCase {
    shared: SharedState,
    persistence: Persistence,
    journals: Vec<VolumeJournal>,
    appended: bool,
}

#[cfg(windows)]
fn journal_in(cell: &IndexCell, volume: &str, names: &[(u64, u64, &str)]) -> VolumeJournal {
    let mut tree = VolumeTree::in_index(Arc::clone(cell), PathBuf::from(volume), 5);
    for &(id, parent, name) in names {
        tree.add_link(id, crate::volume::Link::new(parent, name));
    }
    VolumeJournal::new(
        PathBuf::from(volume),
        compass_windows::UsnCursor {
            journal_id: 3,
            next_usn: 40,
        },
        tree,
    )
}

#[cfg(windows)]
fn no_notes() -> UnitNotes {
    UnitNotes::from([
        (
            "c:".to_owned(),
            UnitNote {
                scope: "c".into(),
                resumable: true,
                volume: None,
                scanned_unix: None,
            },
        ),
        (
            "d:".to_owned(),
            UnitNote {
                scope: "d".into(),
                resumable: true,
                volume: None,
                scanned_unix: None,
            },
        ),
    ])
}

#[cfg(windows)]
fn fresh_units() -> (Unit, Unit) {
    (
        drive_unit("c:", "C:\\", "C:\\"),
        drive_unit("d:", "D:\\", "D:\\"),
    )
}

#[cfg(windows)]
#[derive(Clone, Copy, PartialEq)]
enum Stop {
    Never,
    BeforePreparing,
    AfterPreparing,
}

#[cfg(windows)]
fn fresh_case(append_limit: usize, tamper: fn(&mut Persistence)) -> FreshCase {
    fresh_case_with(append_limit, tamper, true, Stop::Never)
}

#[cfg(windows)]
fn fresh_shared() -> SharedState {
    let shared: SharedState = Arc::new(RwLock::new(State::new(vec![
        named("C:\\keep"),
        named("C:\\keep\\twin.txt"),
        named("C:\\keep\\c-only.txt"),
    ])));
    let (kept, arriving) = fresh_units();
    shared.write().unwrap().set_units(vec![kept, arriving]);
    shared
}

#[cfg(windows)]
fn fresh_case_with(
    append_limit: usize,
    tamper: fn(&mut Persistence),
    journaled: bool,
    stop: Stop,
) -> FreshCase {
    let shared = fresh_shared();
    let live = shared.read().unwrap().index_cell();
    let (sender, receiver) = std::sync::mpsc::channel();
    let publishing = Arc::clone(&shared);
    std::thread::spawn(move || {
        let _ = sender.send(publish_case(
            &publishing,
            append_limit,
            tamper,
            journaled,
            stop,
        ));
    });
    let (journals, persistence) = receiver
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("the scan is published without waiting on a lock it holds");
    assert_eq!(journals.is_none(), stop != Stop::Never, "published");
    let appended = Arc::ptr_eq(&live, &shared.read().unwrap().index_cell());
    FreshCase {
        shared,
        persistence,
        journals: journals.unwrap_or_default(),
        appended,
    }
}

#[cfg(windows)]
fn stored_before(
    shared: &SharedState,
    tamper: fn(&mut Persistence),
) -> (VolumeJournal, Persistence) {
    let (kept, _) = fresh_units();
    let live = shared.read().unwrap().index_cell();
    let mut kept_journal = journal_in(
        &live,
        "C:\\",
        &[
            (20, 5, "keep"),
            (21, 20, "twin.txt"),
            (22, 20, "c-only.txt"),
            (23, 5, "outside.txt"),
        ],
    );
    let note_units = no_notes();
    let notes = Notes {
        units: &note_units,
        full_scan_unix: Some(7),
        recovery: &[],
    };
    let mut persistence = Persistence::new(compass_core::Store::in_memory().unwrap());
    persistence
        .replace_all(
            &read_index(&live),
            std::slice::from_mut(&mut kept_journal),
            &notes,
            std::slice::from_ref(&kept),
        )
        .unwrap();
    tamper(&mut persistence);
    (kept_journal, persistence)
}

#[cfg(windows)]
fn publish_case(
    shared: &SharedState,
    append_limit: usize,
    tamper: fn(&mut Persistence),
    journaled: bool,
    stop: Stop,
) -> (Option<Vec<VolumeJournal>>, Persistence) {
    use std::sync::atomic::{AtomicBool, Ordering};

    let (kept, arriving) = fresh_units();
    let units = vec![kept.clone(), arriving.clone()];
    let (kept_journal, mut persistence) = stored_before(shared, tamper);
    let note_units = no_notes();
    let notes = Notes {
        units: &note_units,
        full_scan_unix: Some(7),
        recovery: &[],
    };
    let mut seed = Seed::default();
    let scanned_journal = journal_in(
        &seed.index,
        "D:\\",
        &[
            (30, 5, "scan"),
            (31, 30, "twin.txt"),
            (32, 31, "link-a.txt"),
            (32, 30, "link-b.txt"),
        ],
    );
    write_index(&seed.index).extend([
        named("D:\\scan"),
        named("D:\\scan\\twin.txt"),
        named("D:\\scan\\link-b.txt"),
    ]);
    seed.journals.push(scanned_journal);
    seed.finish_unit("d:");
    let cancel = AtomicBool::new(stop == Stop::BeforePreparing);
    let roots = vec![PathBuf::from("C:\\"), PathBuf::from("D:\\")];
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &cancel,
    };
    let mut kept_journals = match journaled {
        true => vec![kept_journal],
        false => Vec::new(),
    };
    let Some(prepared) = prepare_alone(
        shared,
        &mut seed,
        &mut kept_journals,
        std::slice::from_ref(&arriving),
        std::slice::from_ref(&kept),
        &units,
        append_limit,
        &scope,
    ) else {
        return (None, persistence);
    };
    cancel.store(stop == Stop::AfterPreparing, Ordering::Relaxed);
    let journals = publish_alone(
        shared,
        &mut persistence,
        seed,
        Alone {
            kept_journals,
            scan: std::slice::from_ref(&arriving),
            prepared,
        },
        &notes,
        &units,
        Outcome {
            what: "scan of D:\\",
            rescan_reason: None,
            awaiting: Vec::new(),
            started: Instant::now(),
            verify: &|| {},
            disturbed: &Vec::new,
        },
        &scope,
    );
    (journals, persistence)
}

#[cfg(windows)]
fn slot_order(shared: &SharedState) -> Vec<String> {
    shared
        .read()
        .unwrap()
        .index()
        .active_entries()
        .map(|entry| entry.path)
        .collect()
}

#[cfg(windows)]
fn names_of(case: &FreshCase) -> Vec<Vec<(u64, u64, String)>> {
    let state = case.shared.read().unwrap();
    let index = state.index();
    case.journals
        .iter()
        .map(|journal| {
            let mut names = Vec::new();
            journal.names_in(&index, &mut |id, parent, name| {
                names.push((id, parent, name.to_owned()))
            });
            names
        })
        .collect()
}

#[cfg(windows)]
fn stored(persistence: &mut Persistence) -> (Vec<Entry>, Vec<compass_core::Checkpoint>, usize) {
    let store = persistence.store().unwrap();
    let mut entries = store.load_entries().unwrap();
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    let mut names = 0;
    for checkpoint in store.checkpoints().unwrap() {
        store
            .for_each_name(&checkpoint.volume, |_, _| {
                names += 1;
                true
            })
            .unwrap();
    }
    (entries, store.checkpoints().unwrap(), names)
}

#[cfg(windows)]
#[test]
fn a_fresh_volume_appended_in_place_equals_one_rebuilt_with_the_others() {
    let mut appended = fresh_case(usize::MAX, |_| {});
    let mut rebuilt = fresh_case(0, |_| {});
    let order = slot_order(&appended.shared);
    assert_eq!(order, slot_order(&rebuilt.shared));
    assert_eq!(
        order,
        [
            "C:\\keep",
            "C:\\keep\\twin.txt",
            "C:\\keep\\c-only.txt",
            "D:\\scan",
            "D:\\scan\\twin.txt",
            "D:\\scan\\link-b.txt"
        ]
    );
    assert_eq!(names_of(&appended), names_of(&rebuilt));
    assert_eq!(names_of(&appended)[1].len(), 4, "every name of a hard link");
    let first_twin = |case: &FreshCase| {
        let request = compass_core::SearchRequest {
            query: Some("twin.txt".into()),
            limit: Some(1),
            ..Default::default()
        };
        case.shared
            .read()
            .unwrap()
            .index()
            .search(&request)
            .unwrap()[0]
            .path
            .clone()
    };
    assert_eq!(first_twin(&appended), "C:\\keep\\twin.txt");
    assert_eq!(first_twin(&rebuilt), "C:\\keep\\twin.txt");

    let saved = stored(&mut appended.persistence);
    assert_eq!(saved, stored(&mut rebuilt.persistence));
    let mut whole = whole_save(&mut appended);
    assert_eq!(saved, stored(&mut whole));
    assert_eq!(
        appended.persistence.saved().unwrap().units,
        whole.saved().unwrap().units
    );
}

#[cfg(windows)]
fn whole_save(case: &mut FreshCase) -> Persistence {
    let mut whole = Persistence::new(compass_core::Store::in_memory().unwrap());
    let note_units = no_notes();
    let notes = Notes {
        units: &note_units,
        full_scan_unix: Some(7),
        recovery: &[],
    };
    let (kept, arriving) = fresh_units();
    whole
        .replace_all(
            &case.shared.read().unwrap().index(),
            &mut case.journals,
            &notes,
            &[kept, arriving],
        )
        .unwrap();
    whole
}

#[cfg(windows)]
fn admitted(tamper: fn(&mut Persistence), journaled: bool) -> bool {
    let shared = fresh_shared();
    let (journal, mut persistence) = stored_before(&shared, tamper);
    let (kept, arriving) = fresh_units();
    let journals = match journaled {
        true => vec![journal],
        false => Vec::new(),
    };
    persistence.admits_scanned(&journals, &[kept, arriving.clone()], &[arriving])
}

#[cfg(windows)]
fn tamper_row(persistence: &mut Persistence) {
    persistence
        .store()
        .unwrap()
        .upsert_entries(&[Entry {
            size: Some(99),
            ..named("C:\\keep\\c-only.txt")
        }])
        .unwrap();
}

#[cfg(windows)]
fn moved_on(persistence: &mut Persistence) {
    let mut checkpoint = persistence.store().unwrap().checkpoints().unwrap()[0].clone();
    checkpoint.next_usn += 1;
    persistence
        .store()
        .unwrap()
        .apply_checkpointed(
            &[],
            &[],
            &[compass_core::VolumeChange {
                checkpoint,
                files: Vec::new(),
            }],
            &[],
        )
        .unwrap();
}

#[cfg(windows)]
#[test]
fn a_kept_volume_is_neither_read_nor_written_by_a_fresh_save() {
    assert!(admitted(tamper_row, true));
    let mut case = fresh_case(usize::MAX, tamper_row);
    let size = stored(&mut case.persistence)
        .0
        .into_iter()
        .find(|entry| entry.path == "C:\\keep\\c-only.txt")
        .and_then(|entry| entry.size);
    assert_eq!(size, Some(99));
    assert!(!case.persistence.dirty());
}

#[cfg(windows)]
#[test]
fn a_store_that_does_not_hold_the_kept_volumes_as_their_journals_do_is_saved_whole() {
    assert!(!admitted(moved_on, true), "C: is saved at another position");
    assert!(
        !admitted(|_| {}, false),
        "C: has a position no journal follows"
    );
    let untouched: fn(&mut Persistence) = |_| {};
    for (tamper, journaled) in [(moved_on as fn(&mut Persistence), true), (untouched, false)] {
        let mut case = fresh_case_with(usize::MAX, tamper, journaled, Stop::Never);
        assert_eq!(slot_order(&case.shared).len(), 6);
        assert!(case.persistence.dirty(), "the save is refused and retried");
        let (kept, arriving) = fresh_units();
        case.persistence.retry_snapshot(
            &case.shared,
            &mut case.journals,
            &[kept, arriving],
            |_, _| no_notes(),
        );
        assert!(!case.persistence.dirty());
        let retried = stored(&mut case.persistence);
        assert_eq!(
            retried,
            stored(&mut whole_save(&mut case)),
            "journaled {journaled}"
        );
    }
}

#[cfg(windows)]
#[test]
fn a_stop_on_either_side_of_the_append_limit_publishes_and_saves_nothing() {
    for append_limit in [usize::MAX, 0] {
        for stop in [Stop::BeforePreparing, Stop::AfterPreparing] {
            let mut case = fresh_case_with(append_limit, |_| {}, true, stop);
            assert_eq!(
                slot_order(&case.shared),
                ["C:\\keep", "C:\\keep\\twin.txt", "C:\\keep\\c-only.txt"]
            );
            let (entries, checkpoints, _) = stored(&mut case.persistence);
            assert!(entries.iter().all(|entry| entry.path.starts_with("C:")));
            assert_eq!(
                checkpoints
                    .iter()
                    .map(|checkpoint| checkpoint.volume.as_str())
                    .collect::<Vec<_>>(),
                ["c:"]
            );
        }
    }
}

#[cfg(windows)]
#[test]
fn the_append_limit_counts_every_name_of_the_scanned_volume() {
    let records = 3;
    let names = 4;
    assert!(fresh_case(records + names, |_| {}).appended);
    let over = fresh_case(records + names - 1, |_| {});
    assert!(
        !over.appended,
        "four names of three files go over the limit"
    );
    assert_eq!(slot_order(&over.shared).len(), 6);
}

#[test]
fn a_link_is_walked_and_its_drives_journal_is_neither_read_nor_created() {
    use crate::test_support::{directory_link, TempDir};

    let temp = TempDir::new();
    let (link, target) = (temp.0.join("link"), temp.0.join("target"));
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("linked.txt"), "n").unwrap();
    directory_link(&link, &target);
    let units = crate::units::units_of(std::slice::from_ref(&link));
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let scope = Scope {
        roots: &units[0].roots,
        exclusions: &[],
        cancel: &cancel,
    };
    let shared: SharedState = Arc::new(RwLock::new(State::new(Vec::new())));
    let make_journal = |_: &Unit| -> Made { panic!("no journal describes a link") };
    let mut seed = Seed::default();
    seed_ntfs(
        &shared,
        &scope,
        &units,
        &units,
        true,
        &|_| true,
        &make_journal,
        &mut seed,
    );
    assert!(seed.journals.is_empty());
    assert!(read_index(&seed.index).contains_path(&link.join("linked.txt").to_string_lossy()));
    let [(key, scanned)] = &seed.scanned[..] else {
        panic!("one unit was scanned");
    };
    assert!(*key == units[0].key && scanned.complete);
    let codes: Vec<&str> = scanned.conditions.iter().map(|c| c.code.as_str()).collect();
    assert_eq!(codes, [code::SCAN_JOURNAL_UNAVAILABLE]);
}

#[cfg(windows)]
#[test]
fn a_rescan_replaces_the_names_of_a_journaled_volume() {
    let case = fresh_case(usize::MAX, |_| {});
    let FreshCase {
        shared,
        mut persistence,
        mut journals,
        ..
    } = case;
    journals.truncate(1);
    let (kept, arriving) = fresh_units();
    let units = vec![kept.clone(), arriving.clone()];
    let mut seed = Seed::default();
    let scanned_journal = journal_in(&seed.index, "D:\\", &[(40, 5, "scan"), (41, 40, "new.txt")]);
    write_index(&seed.index).extend([named("D:\\scan"), named("D:\\scan\\new.txt")]);
    seed.journals.push(scanned_journal);
    seed.finish_unit("d:");
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let roots = vec![PathBuf::from("C:\\"), PathBuf::from("D:\\")];
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &cancel,
    };
    let prepared = prepare_alone(
        &shared,
        &mut seed,
        &mut journals,
        std::slice::from_ref(&arriving),
        std::slice::from_ref(&kept),
        &units,
        usize::MAX,
        &scope,
    )
    .unwrap();
    let note_units = no_notes();
    let notes = Notes {
        units: &note_units,
        full_scan_unix: Some(7),
        recovery: &[],
    };
    let journals = publish_alone(
        &shared,
        &mut persistence,
        seed,
        Alone {
            kept_journals: journals,
            scan: std::slice::from_ref(&arriving),
            prepared,
        },
        &notes,
        &units,
        Outcome {
            what: "scan of D:\\",
            rescan_reason: None,
            awaiting: Vec::new(),
            started: Instant::now(),
            verify: &|| {},
            disturbed: &Vec::new,
        },
        &scope,
    )
    .unwrap();
    assert!(!persistence.dirty());
    assert_eq!(
        slot_order(&shared),
        [
            "C:\\keep",
            "C:\\keep\\twin.txt",
            "C:\\keep\\c-only.txt",
            "D:\\scan",
            "D:\\scan\\new.txt"
        ]
    );
    let case = FreshCase {
        shared,
        persistence,
        journals,
        appended: true,
    };
    let mut names = names_of(&case)[1].clone();
    names.sort();
    assert_eq!(
        names,
        [(40, 5, "scan".to_owned()), (41, 40, "new.txt".to_owned())]
    );
    let mut case = case;
    let saved = stored(&mut case.persistence);
    assert_eq!(saved, stored(&mut whole_save(&mut case)));
}
