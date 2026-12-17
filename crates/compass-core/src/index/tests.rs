use super::*;
use crate::{path_identity_key, SearchRequest};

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
    let mut index = SearchIndex::new(vec![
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
    let mut index = SearchIndex::new(vec![record("C:\\Dir\\File.txt")]);
    assert!(index.contains_path("c:/dir/FILE.TXT"));
    assert!(index.contains_path("C:\\DIR\\file.txt\\"));
    assert!(!index.contains_path("C:\\Dir"));
    index.insert(record("c:/DIR/file.TXT"));
    assert_eq!(index.len(), 1);
    assert_eq!(paths(&index), vec!["c:\\DIR\\file.TXT"]);
    index.insert(record("C:\\ΟΔΟΣ"));
    assert!(index.contains_path("c:\\οδοσ"));
    assert_eq!(
        crate::path_identity_key("ΟΔΟΣ"),
        crate::path_identity_key("οδοσ")
    );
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
    let mut index = SearchIndex::default();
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
    let mut index = SearchIndex::new(vec![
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
    let mut index = SearchIndex::new(vec![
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
        .map(|(&key, postings)| {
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

fn settle(index: &mut SearchIndex) {
    assert_keys_follow_names(index);
    index.compact();
    assert_keys_follow_names(index);
}

#[test]
fn a_record_moved_under_another_name_is_keyed_by_it_before_and_after_compaction() {
    let mut index = SearchIndex::default();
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
    let mut index = SearchIndex::new(vec![record(&path), record("C:\\other")]);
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
    let mut index = SearchIndex::default();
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
                index.apply_changes(
                    vec![Entry {
                        is_dir,
                        ..record(&path)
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
                let (old_key, target_key) =
                    (path_identity_key(&old), path_identity_key(&target_path));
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
        if index.garbage < garbage {
            compactions += 1;
        }
    }
    assert!(compactions >= 3, "only {compactions} compactions");
}
