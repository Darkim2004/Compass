use super::*;
use crate::tests::{exact, folded};
use crate::{PathRule, SearchRequest};

pub(super) fn record(path: &str) -> Entry {
    let name = path.rsplit(['/', '\\']).next().unwrap().to_owned();
    Entry {
        path: path.to_owned(),
        name,
        size: Some(1),
        created: None,
        modified: None,
        is_dir: false,
        attributes: 0,
    }
}

pub(super) fn paths(index: &SearchIndex) -> Vec<String> {
    index.active_entries().map(|entry| entry.path).collect()
}

#[test]
fn a_hidden_subtree_is_kept_but_never_returned_until_revealed() {
    let mut index = folded(vec![
        record("C:\\a\\report.txt"),
        record("E:\\report.txt"),
        record("E:\\docs\\report2.txt"),
    ]);
    index.hide("e:\\");
    index.insert(record("E:\\docs\\new report.txt"));
    let found = |index: &SearchIndex, request: SearchRequest| -> Vec<String> {
        let mut paths: Vec<String> = index
            .search(&request)
            .unwrap()
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        paths.sort();
        paths
    };
    let plain = SearchRequest {
        query: Some("report".into()),
        ..Default::default()
    };
    let ranked = SearchRequest {
        rank: true,
        limit: Some(1),
        ..plain.clone()
    };
    let fuzzy = SearchRequest {
        query: Some("reprot".into()),
        fuzzy: true,
        ..Default::default()
    };
    let under = SearchRequest {
        under: Some("E:\\".into()),
        ..plain.clone()
    };
    let everything = SearchRequest::default();
    assert_eq!(found(&index, plain.clone()), ["C:\\a\\report.txt"]);
    assert_eq!(found(&index, ranked.clone()), ["C:\\a\\report.txt"]);
    assert_eq!(found(&index, fuzzy.clone()), ["C:\\a\\report.txt"]);
    assert!(found(&index, under.clone()).is_empty());
    assert_eq!(found(&index, everything.clone()), ["C:\\a\\report.txt"]);
    assert_eq!(index.len(), 4);
    assert!(index.contains_path("E:\\docs\\new report.txt"));
    assert_eq!(index.hidden(), ["e:"]);

    index.reveal("E:");
    assert!(index.hidden().is_empty());
    assert_eq!(found(&index, plain).len(), 4);
    assert_eq!(found(&index, under).len(), 3);
    assert_eq!(found(&index, everything).len(), 4);
}

#[test]
fn paths_are_rebuilt_exactly_with_their_separators_and_roots() {
    let mut root = record("C:\\");
    root.name = "C:\\".into();
    let unix_root = Entry {
        name: "/".into(),
        ..record("/")
    };
    let inputs = vec![
        root.clone(),
        record("C:\\Windows\\notepad.exe"),
        record("/tmp/x/y.txt"),
        unix_root.clone(),
        record("\\\\server\\share\\file.txt"),
        record("relative"),
    ];
    let index = SearchIndex::new(inputs.clone());
    assert_eq!(index.active_entries().collect::<Vec<_>>(), inputs);
    assert_eq!(index.len(), 6);
    let mut copy = SearchIndex::new(inputs);
    copy.delete_subtree("/");
    assert!(!paths(&copy).iter().any(|path| path.starts_with('/')));
    assert!(paths(&copy).contains(&"C:\\".to_owned()));
}

#[test]
fn identity_ignores_case_separators_and_trailing_separators() {
    let mut index = folded(vec![record("C:\\Dir\\File.txt")]);
    assert!(index.contains_path("c:/dir/FILE.TXT"));
    assert!(index.contains_path("C:\\DIR\\file.txt\\"));
    assert!(!index.contains_path("C:\\Dir"));
    index.insert(record("c:/DIR/file.TXT"));
    assert_eq!(index.len(), 1);
    assert_eq!(paths(&index), vec!["c:\\DIR\\file.TXT"]);
    index.insert(record("C:\\ΟΔΟΣ"));
    assert!(index.contains_path("c:\\οδοσ"));
    assert_eq!(PathRule::Folded.key("ΟΔΟΣ"), PathRule::Folded.key("οδοσ"));
}

#[test]
fn refreshing_metadata_reuses_the_slot_and_keeps_the_order() {
    let mut index = SearchIndex::new(vec![record("/a/one"), record("/a/two")]);
    let mut changed = record("/a/one");
    changed.size = Some(42);
    index.apply_changes(vec![changed], &[]);
    let report = index.memory_report();
    assert_eq!((report.slots, report.entries), (2, 2));
    let entries: Vec<_> = index.active_entries().collect();
    assert_eq!(entries[0].size, Some(42));
    assert_eq!(entries[1].path, "/a/two");
}

#[test]
fn removals_prune_unused_directories_and_compaction_keeps_the_rest() {
    let mut index = SearchIndex::with_rule(PathRule::Folded);
    for directory in 0..40 {
        for file in 0..20 {
            index.insert(record(&format!("C:\\root\\d{directory}\\f{file}.txt")));
        }
    }
    let removed: Vec<String> = (0..30).map(|d| format!("C:\\root\\d{d}")).collect();
    let before = index.memory_report().nodes;
    index.apply_changes(Vec::new(), &removed);
    let report = index.memory_report();
    assert!(report.nodes < before, "{report:?}");
    assert_eq!((report.entries, report.slots), (200, 200));
    assert!(!index.contains_path("C:\\root\\d0\\f0.txt"));
    assert!(index.contains_path("C:\\root\\d35\\f19.txt"));
    let hits = index
        .search(&SearchRequest {
            query: Some("f19".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(hits.len(), 10);
    assert!(hits.iter().all(|hit| hit.path.starts_with("C:\\root\\d3")));
    index.apply_changes(
        Vec::new(),
        &(0..20)
            .map(|f| format!("C:\\root\\d39\\f{f}.txt"))
            .chain(["C:\\root\\d39".to_owned()])
            .collect::<Vec<_>>(),
    );
    assert_eq!(index.len(), 180);
    assert!(index.find_node("C:\\root\\d39").is_none());
}

#[test]
fn a_directory_removed_and_recreated_in_one_batch_is_rebuilt() {
    let mut index = folded(vec![
        Entry {
            is_dir: true,
            ..record("C:\\w\\sub")
        },
        record("C:\\w\\sub\\a.txt"),
        record("C:\\w\\sub\\b.txt"),
    ]);
    index.apply_changes(
        vec![record("C:\\w\\SUB\\a.txt")],
        &["C:\\w\\sub".to_owned(), "C:\\w\\sub".to_owned()],
    );
    assert_eq!(paths(&index), vec!["C:\\w\\SUB\\a.txt"]);
    assert!(!index.contains_path("C:\\w\\sub"));
}

#[test]
fn a_record_and_the_records_under_a_path() {
    let mut index = folded(vec![
        record(r"C:\w"),
        record(r"C:\w\sub\a.txt"),
        record(r"C:\other.txt"),
        record(r"D:\b.txt"),
    ]);
    assert_eq!(
        index.record("c:/W/SUB/a.TXT"),
        Some(record(r"C:\w\sub\a.txt"))
    );
    assert_eq!(index.record(r"C:\w\sub"), None, "a folder with no record");
    assert_eq!(index.record(r"C:\missing"), None);
    let under = |index: &SearchIndex, path: &str| {
        index
            .records_under(&[path.to_owned()])
            .map(|entry| entry.path)
            .collect::<Vec<_>>()
    };
    assert_eq!(under(&index, r"c:\W"), [r"C:\w", r"C:\w\sub\a.txt"]);
    assert_eq!(
        under(&index, "C:\\"),
        [r"C:\w", r"C:\w\sub\a.txt", r"C:\other.txt"]
    );
    assert!(under(&index, r"C:\missing").is_empty());
    let nested = [r"C:\w\sub", r"C:\w", r"D:\"].map(str::to_owned);
    assert_eq!(
        index.records_under(&nested).count(),
        3,
        "nested roots list a record once"
    );

    index.remove_records(&[r"C:\w".to_owned(), r"C:\missing".to_owned()]);
    assert_eq!(under(&index, r"C:\w"), [r"C:\w\sub\a.txt"]);
    index.remove_records(&[r"C:\w\sub\a.txt".to_owned()]);
    assert_eq!(index.len(), 2);
    assert!(
        index.find_node(r"C:\w").is_none(),
        "nothing left under it, so it is pruned"
    );
}

fn folder(path: &str) -> Entry {
    Entry {
        is_dir: true,
        ..record(path)
    }
}

fn counted_one_by_one(index: &SearchIndex, roots: &[String]) -> Vec<Counts> {
    let key = |path: &str| PathRule::Folded.key(path).trim_end_matches('/').to_owned();
    let roots: Vec<String> = roots.iter().map(|root| key(root)).collect();
    let mut counts = vec![Counts::default(); roots.len()];
    for entry in index.active_entries() {
        let path = key(&entry.path);
        let innermost = (0..roots.len())
            .filter(|&at| path == roots[at] || path.starts_with(&format!("{}/", roots[at])))
            .max_by_key(|&at| roots[at].len());
        match innermost {
            Some(at) if entry.is_dir => counts[at].folders += 1,
            Some(at) => counts[at].files += 1,
            None => {}
        }
    }
    counts
}

#[test]
fn each_entry_counts_for_the_innermost_root_that_holds_it() {
    let index = folded(vec![
        folder(r"C:\w"),
        record(r"C:\w\a.txt"),
        folder(r"C:\w\link"),
        record(r"C:\w\link\b.txt"),
        record(r"C:\w\link\sub\c.txt"),
        record(r"D:\d.txt"),
        record(r"E:\e.txt"),
    ]);
    let roots = [r"c:\", r"C:\W\link\", r"D:\", r"F:\"].map(str::to_owned);
    let counts = index.count_under(&roots);
    let of = |files, folders| Counts { files, folders };
    assert_eq!(counts, [of(1, 1), of(2, 1), of(1, 0), of(0, 0)]);
    assert_eq!(counts, counted_one_by_one(&index, &roots));
    assert!(index.count_under(&[]).is_empty());
}

fn found(index: &SearchIndex, query: &str) -> Vec<String> {
    let request = SearchRequest {
        query: Some(query.into()),
        ..Default::default()
    };
    let mut paths: Vec<String> = index
        .search(&request)
        .unwrap()
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    paths.sort();
    paths
}

fn assert_keys_follow_names(index: &SearchIndex) {
    let mut expected: HashMap<u64, Vec<u32>> = HashMap::new();
    for id in 0..index.slots.len() as u32 {
        if index.slots[id as usize].node == NONE {
            continue;
        }
        let folded = fold(index.entry_name(id));
        assert_eq!(
            index.signatures[id as usize],
            stem_signature(&folded),
            "signature of slot {id}"
        );
        for key in name_keys(&folded) {
            expected.entry(key).or_default().push(id);
        }
    }
    let mut listed: HashMap<u64, Vec<u32>> = index
        .trigrams
        .iter()
        .map(|(key, postings)| {
            let live = postings
                .iter()
                .filter(|&id| index.slots[id as usize].node != NONE)
                .collect();
            (key, live)
        })
        .collect();
    if index.slots.len() > index.live {
        listed.retain(|_, ids| !ids.is_empty());
    }
    assert_eq!(
        listed, expected,
        "the live slots' postings against their names"
    );
}

fn assert_wide_values_follow_cells(index: &SearchIndex) {
    let cells: Vec<u32> = (0..index.slots.len() as u32)
        .filter(|&id| {
            let slot = &index.slots[id as usize];
            slot.node != NONE && slot.is_wide()
        })
        .collect();
    let mut values: Vec<u32> = index.wide.keys().copied().collect();
    values.sort_unstable();
    assert_eq!(values, cells, "wide values against the live wide cells");
}

const GIB: u64 = 1 << 30;
const IN_1960: i64 = -315_619_200;
const IN_2200: i64 = 7_258_118_400;

fn sized(path: &str, size: Option<u64>, created: Option<i64>, modified: Option<i64>) -> Entry {
    Entry {
        size,
        created,
        modified,
        ..record(path)
    }
}

fn filtered(index: &SearchIndex, request: SearchRequest) -> Vec<String> {
    let mut paths: Vec<String> = index
        .search(&request)
        .unwrap()
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    paths.sort();
    paths
}

#[test]
fn every_size_and_time_round_trips_exactly() {
    let edge = u64::from(u32::MAX);
    let sizes = [
        None,
        Some(0),
        Some(edge - 2),
        Some(edge - 1),
        Some(edge),
        Some(edge + 1),
        Some(u64::MAX - 1),
        Some(u64::MAX),
    ];
    let edge = i64::from(u32::MAX);
    let times = [
        None,
        Some(i64::MIN),
        Some(-11_644_473_600),
        Some(-1),
        Some(0),
        Some(edge - 2),
        Some(edge - 1),
        Some(edge),
        Some(i64::MAX / 2),
        Some(i64::MAX),
    ];
    let mut entries = vec![record("C:\\first.txt")];
    for (s, &size) in sizes.iter().enumerate() {
        for (c, &created) in times.iter().enumerate() {
            for (m, &modified) in times.iter().enumerate() {
                entries.push(sized(
                    &format!("C:\\r\\{s}-{c}-{m}"),
                    size,
                    created,
                    modified,
                ));
            }
        }
    }
    let wide_size = |size: Option<u64>| size.is_some_and(|size| size >= u64::from(u32::MAX) - 1);
    let wide_time =
        |time: Option<i64>| time.is_some_and(|time| time < 0 || time >= i64::from(u32::MAX) - 1);
    let wide = entries
        .iter()
        .filter(|entry| {
            wide_size(entry.size) || wide_time(entry.created) || wide_time(entry.modified)
        })
        .count();
    let mut index = SearchIndex::new(entries.clone());
    let check = |index: &SearchIndex| {
        for entry in &entries[1..] {
            assert_eq!(index.record(&entry.path).as_ref(), Some(entry));
        }
        assert_eq!(index.wide.len(), wide, "only the values that do not fit");
        assert_wide_values_follow_cells(index);
    };
    check(&index);
    let moved = index.slot_of(&entries[1].path);
    index.remove_records(&["C:\\first.txt".to_owned()]);
    index.compact();
    assert_ne!(
        index.slot_of(&entries[1].path),
        moved,
        "compaction renumbered"
    );
    check(&index);
    let mut listed: Vec<Entry> = index.active_entries().collect();
    listed.sort_by(|a, b| a.path.cmp(&b.path));
    let mut expected = entries[1..].to_vec();
    expected.sort_by(|a, b| a.path.cmp(&b.path));
    assert_eq!(listed, expected);
}

#[test]
fn size_and_date_filters_read_wide_values() {
    let in_2020 = Some(1_590_000_000);
    let index = SearchIndex::new(vec![
        sized("C:\\big.iso", Some(5 * GIB), in_2020, in_2020),
        sized("C:\\old.txt", Some(10), Some(IN_1960), None),
        sized("C:\\future.txt", Some(1), None, Some(IN_2200)),
        sized("C:\\unknown.txt", None, None, None),
        sized("C:\\small.txt", Some(100), in_2020, in_2020),
    ]);
    let size = |value: &str| SearchRequest {
        size: Some(value.into()),
        ..Default::default()
    };
    let created = |value: &str| SearchRequest {
        created: Some(value.into()),
        ..Default::default()
    };
    let modified = |value: &str| SearchRequest {
        modified: Some(value.into()),
        ..Default::default()
    };
    assert_eq!(filtered(&index, size(">4GiB")), ["C:\\big.iso"]);
    assert_eq!(
        filtered(&index, size("<1KiB")),
        ["C:\\future.txt", "C:\\old.txt", "C:\\small.txt"]
    );
    assert_eq!(filtered(&index, created("<1970-01-01")), ["C:\\old.txt"]);
    assert_eq!(
        filtered(&index, created(">=1950-01-01")),
        ["C:\\big.iso", "C:\\old.txt", "C:\\small.txt"]
    );
    assert_eq!(
        filtered(&index, modified(">=2100-01-01")),
        ["C:\\future.txt"]
    );
    assert_eq!(
        filtered(&index, modified("<2100-01-01")),
        ["C:\\big.iso", "C:\\small.txt"]
    );
}

#[test]
fn a_wide_modification_time_still_earns_the_recency_bonus() {
    let index = SearchIndex::new(vec![
        sized("C:\\a\\plan.txt", Some(1), None, None),
        sized("C:\\b\\plan.txt", Some(1), None, Some(IN_2200)),
    ]);
    let request = SearchRequest {
        query: Some("plan".into()),
        rank: true,
        limit: Some(1),
        ..Default::default()
    };
    let found: Vec<String> = index
        .search(&request)
        .unwrap()
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    assert_eq!(found, ["C:\\b\\plan.txt"]);
}

#[test]
fn wide_values_follow_their_record_through_overwrites_renames_and_compaction() {
    let mut index = SearchIndex::with_rule(PathRule::Folded);
    let volume = index.add_volume("C:\\", 5);
    index.add_name(volume, 10, 5, "first.txt", true);
    index.add_name(volume, 11, 5, "big.bin", true);
    index.apply_changes(
        vec![
            record("C:\\first.txt"),
            sized("C:\\big.bin", Some(5 * GIB), None, None),
        ],
        &[],
    );
    let slot = index.slot_of("C:\\big.bin");
    for size in [5 * GIB, 100, 6 * GIB] {
        index.apply_changes(vec![sized("C:\\big.bin", Some(size), None, None)], &[]);
        assert_eq!(index.slot_of("C:\\big.bin"), slot, "overwritten in place");
        assert_eq!(index.record("C:\\big.bin").unwrap().size, Some(size));
        assert_eq!(index.wide.len(), usize::from(size > GIB));
        assert_wide_values_follow_cells(&index);
    }

    assert!(index.set_name(volume, 11, 5, "huge.bin", true));
    let respelled = index.slot_of("C:\\huge.bin");
    assert_ne!(respelled, slot, "a new slot for the new name");
    assert_eq!(index.record("C:\\huge.bin").unwrap().size, Some(6 * GIB));
    assert_wide_values_follow_cells(&index);

    index.remove_records(&["C:\\first.txt".to_owned()]);
    index.compact();
    let compacted = index.slot_of("C:\\huge.bin");
    assert_ne!(compacted, respelled, "compaction renumbered");
    assert_eq!(
        index.wide.keys().copied().collect::<Vec<_>>(),
        [compacted.unwrap()]
    );
    assert_eq!(index.record("C:\\huge.bin").unwrap().size, Some(6 * GIB));

    index.remove_records(&["C:\\huge.bin".to_owned()]);
    assert!(index.wide.is_empty());
    index.apply_changes(
        vec![
            sized("C:\\dir\\a.bin", Some(5 * GIB), None, None),
            sized("C:\\dir\\b.txt", Some(1), Some(IN_1960), None),
        ],
        &[],
    );
    assert_eq!(index.wide.len(), 2);
    index.delete_subtree("C:\\dir");
    assert!(index.wide.is_empty());
    assert_wide_values_follow_cells(&index);
}

fn settle(index: &mut SearchIndex) {
    assert_keys_follow_names(index);
    index.compact();
    assert_keys_follow_names(index);
}

#[test]
fn a_record_moved_under_another_name_is_keyed_by_it_before_and_after_compaction() {
    let mut index = SearchIndex::with_rule(PathRule::Folded);
    let volume = index.add_volume("C:\\", 5);
    for (file, parent, name) in [
        (10, 5, "alpha"),
        (11, 10, "notes.txt"),
        (12, 5, "box"),
        (13, 5, "vol"),
        (14, 5, "spare"),
    ] {
        index.add_name(volume, file, parent, name, true);
    }
    index.apply_changes(
        vec![
            folder("C:\\alpha"),
            record("C:\\alpha\\notes.txt"),
            folder("C:\\box"),
            Entry {
                name: "Volume label".into(),
                ..folder("C:\\vol")
            },
            folder("C:\\Target"),
            folder("C:\\Taken"),
        ],
        &[],
    );

    index.set_name(volume, 10, 12, "zebra", true);
    assert_keys_follow_names(&index);
    assert_eq!(found(&index, "zebra"), ["C:\\box\\zebra"]);
    assert!(found(&index, "alpha").is_empty());
    index.compact();
    assert_eq!(
        found(&index, "zebra"),
        ["C:\\box\\zebra"],
        "compacted before replay clears it"
    );
    index.clear_records_under(&[(volume, 10)]);
    index.apply_changes(
        vec![
            folder("C:\\box\\zebra"),
            record("C:\\box\\zebra\\notes.txt"),
        ],
        &["C:\\alpha".to_owned()],
    );
    settle(&mut index);
    assert_eq!(found(&index, "zebra"), ["C:\\box\\zebra"]);
    assert_eq!(found(&index, "notes"), ["C:\\box\\zebra\\notes.txt"]);

    index.set_name(volume, 12, 5, "crate", true);
    index.apply_changes(
        vec![Entry {
            size: Some(7),
            ..folder("C:\\crate")
        }],
        &[],
    );
    assert_eq!(index.record("C:\\crate").unwrap().size, Some(7));
    settle(&mut index);
    assert_eq!(found(&index, "crate"), ["C:\\crate"]);
    assert!(found(&index, "box").is_empty());

    let slots = [
        index.slot_of("C:\\crate"),
        index.slot_of("C:\\crate\\zebra\\notes.txt"),
        index.slot_of("C:\\vol"),
    ];
    index.set_name(volume, 12, 5, "CRATE", true);
    index.set_name(volume, 11, 5, "notes.txt", true);
    index.set_name(volume, 13, 5, "volume", true);
    assert_eq!(
        [
            index.slot_of("C:\\CRATE"),
            index.slot_of("C:\\notes.txt"),
            index.slot_of("C:\\volume"),
        ],
        slots,
        "the same folded name, or an odd name, keeps the slot"
    );
    assert_eq!(found(&index, "label"), ["C:\\volume"]);
    settle(&mut index);

    index.set_name(volume, 12, 5, "target", true);
    index.set_name(volume, 14, 5, "taken", true);
    settle(&mut index);
    assert_eq!(found(&index, "target"), ["C:\\target"]);
    assert_eq!(found(&index, "taken"), ["C:\\taken"]);
    assert!(found(&index, "crate").is_empty());

    index.place_file(volume, 11, "C:\\memo.txt");
    assert_keys_follow_names(&index);
    assert_eq!(found(&index, "memo"), ["C:\\memo.txt"]);
    assert!(found(&index, "notes").is_empty());
    settle(&mut index);
    assert_eq!(found(&index, "memo"), ["C:\\memo.txt"]);
}

#[test]
fn a_name_past_the_limit_is_keyed_as_it_was_cut() {
    let name = format!("{}é tail", "a".repeat(MAX_NAME - 1));
    let path = format!("C:\\{name}");
    let mut index = folded(vec![record(&path), record("C:\\other")]);
    let slot = index.slot_of(&path).unwrap();
    assert_eq!(index.entry_name(slot).len(), MAX_NAME - 1);
    assert_keys_follow_names(&index);
    assert!(found(&index, "tail").is_empty());
    assert_eq!(found(&index, "aaa").len(), 1);
    index.remove_records(&["C:\\other".to_owned()]);
    settle(&mut index);
    assert!(found(&index, "tail").is_empty());
    assert_eq!(found(&index, "aaa").len(), 1);

    let volume = index.add_volume("C:\\", 5);
    let full = "b".repeat(MAX_NAME);
    let path = format!("C:\\{full}");
    index.insert(record(&path));
    index.place_file(volume, 40, &format!("{path}x"));
    assert_eq!(index.file_path(volume, 40).as_deref(), Ok(path.as_str()));
    assert_eq!(index.entry_name(index.slot_of(&path).unwrap()), full);
    assert_keys_follow_names(&index);
    assert_eq!(found(&index, "bbb"), std::slice::from_ref(&path));
    settle(&mut index);
    assert_eq!(found(&index, "bbb"), [path]);
}

fn mix(value: u64) -> u64 {
    let mut z = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[test]
fn compaction_keeps_every_record_keyed_by_its_name_through_mixed_changes() {
    const WORDS: [&str; 8] = [
        "report",
        "Report",
        "résumé",
        "RÉSUMÉ",
        "σοφίας",
        "ΣΟΦΊΑΣ",
        "straße",
        "notes.txt",
    ];
    let mut index = SearchIndex::with_rule(PathRule::Folded);
    let volume = index.add_volume("C:\\", 5);
    let mut folders = vec![5u64];
    let mut files: Vec<u64> = Vec::new();
    let mut next_file = 10u64;
    let mut seed = 196u64;
    let mut roll = |bound: usize| {
        seed = mix(seed);
        (seed % bound as u64) as usize
    };
    let path_of = |index: &SearchIndex, file: u64| index.file_path(volume, file).unwrap();
    let child = |parent: &str, name: &str| format!("{}\\{name}", parent.trim_end_matches('\\'));
    let mut compactions = 0;
    for _ in 0..1_500 {
        let garbage = index.garbage;
        let name = format!("{} {}", WORDS[roll(WORDS.len())], roll(5));
        match roll(6) {
            0 | 1 => {
                let parent = folders[roll(folders.len())];
                let path = child(&path_of(&index, parent), &name);
                if index.find_node(&path).is_some() {
                    continue;
                }
                let is_dir = roll(3) == 0;
                index.add_name(volume, next_file, parent, &name, true);
                let size = if next_file.is_multiple_of(3) {
                    5 * GIB
                } else {
                    1
                };
                index.apply_changes(
                    vec![Entry {
                        is_dir,
                        ..sized(&path, Some(size), None, None)
                    }],
                    &[],
                );
                match is_dir {
                    true => folders.push(next_file),
                    false => files.push(next_file),
                }
                next_file += 1;
            }
            2 if !files.is_empty() => {
                let file = files.swap_remove(roll(files.len()));
                let path = path_of(&index, file);
                index.remove_file(volume, file);
                index.apply_changes(Vec::new(), &[path]);
            }
            3 if !files.is_empty() => {
                let file = files[roll(files.len())];
                let old = path_of(&index, file);
                let known = index.names_of(volume, file).remove(0);
                let name = match roll(2) {
                    0 => known.name.to_uppercase(),
                    _ => name,
                };
                let path = child(&path_of(&index, known.parent), &name);
                let respelled = fold_eq(&old, &path);
                if !respelled && index.find_node(&path).is_some() {
                    continue;
                }
                index.remove_name(volume, file, known.parent, &known.name);
                index.add_name(volume, file, known.parent, &name, true);
                let removed = if respelled { Vec::new() } else { vec![old] };
                index.apply_changes(vec![record(&path)], &removed);
            }
            4 if folders.len() > 1 => {
                let moved = folders[1 + roll(folders.len() - 1)];
                let target = folders[roll(folders.len())];
                let old = path_of(&index, moved);
                let target_path = path_of(&index, target);
                let path = child(&target_path, &name);
                let (old_key, target_key) = (
                    PathRule::Folded.key(&old),
                    PathRule::Folded.key(&target_path),
                );
                if target_key == old_key
                    || target_key.starts_with(&format!("{old_key}/"))
                    || index.find_node(&path).is_some()
                {
                    continue;
                }
                let records: Vec<Entry> = index.records_under(std::slice::from_ref(&old)).collect();
                index.set_name(volume, moved, target, &name, true);
                assert_keys_follow_names(&index);
                index.clear_records_under(&[(volume, moved)]);
                let upserts = records
                    .into_iter()
                    .map(|mut entry| {
                        if entry.path == old {
                            entry.name = name.clone();
                        }
                        entry.path = format!("{path}{}", &entry.path[old.len()..]);
                        entry
                    })
                    .collect();
                index.apply_changes(upserts, &[old]);
            }
            5 => {
                let path = path_of(&index, folders[roll(folders.len())]);
                match roll(2) {
                    0 => index.delete_subtree(&path),
                    _ => index.remove_records(&[path]),
                }
            }
            _ => continue,
        }
        assert_keys_follow_names(&index);
        assert_wide_values_follow_cells(&index);
        let nested = path_of(&index, folders[roll(folders.len())]);
        let roots = ["C:\\".to_owned(), nested];
        if PathRule::Folded.key(&roots[0]) != PathRule::Folded.key(&roots[1]) {
            assert_eq!(
                index.count_under(&roots),
                counted_one_by_one(&index, &roots)
            );
        }
        if index.garbage < garbage {
            compactions += 1;
        }
    }
    assert!(compactions >= 3, "only {compactions} compactions");
}

#[test]
fn names_differing_only_in_case_are_different_paths_under_the_exact_rule() {
    let mut index = exact(&[
        "/r/Case/a.txt",
        "/r/case/a.txt",
        "/r/README.txt",
        "/r/Readme.txt",
    ]);
    assert_eq!(index.len(), 4);
    assert!(!index.contains_path("/r/CASE/a.txt"));
    assert!(!index.contains_path("/r/readme.txt"));

    index.apply_changes(Vec::new(), &["/r/README.txt".to_owned()]);
    index.delete_subtree("/r/Case");
    assert_eq!(paths(&index), ["/r/case/a.txt", "/r/Readme.txt"]);

    index.hide("/r/case");
    assert_eq!(found(&index, "txt"), ["/r/Readme.txt"]);
    index.reveal("/r/CASE");
    assert_eq!(found(&index, "txt"), ["/r/Readme.txt"]);
    index.reveal("/r/case/");
    assert_eq!(found(&index, "txt").len(), 2);
}

#[test]
fn a_backslash_belongs_to_the_name_under_the_exact_rule() {
    let mut index = exact(&["/r/a\\b/inner.txt", "/r/a/b", "/r/x\\", "/r/x"]);
    assert_eq!(
        paths(&index),
        ["/r/a\\b/inner.txt", "/r/a/b", "/r/x\\", "/r/x"]
    );
    assert!(!index.contains_path("\\r\\a\\b"));
    index.delete_subtree("/r/a");
    index.delete_subtree("/r/x");
    assert_eq!(paths(&index), ["/r/a\\b/inner.txt", "/r/x\\"]);
}

#[test]
fn a_volume_at_the_slash_places_its_files_by_id_under_the_exact_rule() {
    let mut index = SearchIndex::with_rule(PathRule::Exact);
    let volume = index.add_volume("/", 2);
    index.add_name(volume, 10, 2, "Case", true);
    index.add_name(volume, 11, 2, "case", true);
    index.add_name(volume, 12, 10, "a\\b", true);
    index.add_name(volume, 13, 11, "a\\b", true);
    let path = |file| index.file_path(volume, file).unwrap();
    assert_eq!(path(12), "/Case/a\\b");
    assert_eq!(path(13), "/case/a\\b");
    assert_eq!(index.volume_at("/"), Some(volume));

    let mut placed = exact(&["/mnt/A/f", "/mnt/a/f"]);
    let volume = placed.add_volume("/mnt", 2);
    placed.place_file(volume, 20, "/mnt/A/f");
    placed.place_file(volume, 21, "/mnt/a/f");
    assert_eq!(placed.file_path(volume, 20).as_deref(), Ok("/mnt/A/f"));
    assert_eq!(placed.file_path(volume, 21).as_deref(), Ok("/mnt/a/f"));
}
