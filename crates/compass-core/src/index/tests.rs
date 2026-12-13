use super::*;
use crate::SearchRequest;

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
fn holds_any_under_is_a_record_or_anything_below_a_path() {
    let mut index = SearchIndex::new(vec![record(r"C:\w\sub\a.txt"), record(r"D:\")]);
    assert!(index.holds_any_under(r"C:\w"));
    assert!(index.holds_any_under("c:/W/SUB/"));
    assert!(index.holds_any_under(r"C:\w\sub\a.txt"));
    assert!(index.holds_any_under(r"D:\"));
    assert!(!index.holds_any_under(r"C:\other"));
    assert!(!index.holds_any_under(r"C:\w\sub\a.txt\deeper"));
    let volume = index.add_volume("E:\\", 5);
    assert!(
        !index.holds_any_under("E:\\"),
        "a registered root alone holds nothing"
    );
    index.add_name(volume, 40, 5, "named.txt", true);
    assert!(index.holds_any_under("E:\\"));
    index.forget_volume(volume);
    assert!(!index.holds_any_under("E:\\"));
    index.delete_subtree(r"C:\w");
    assert!(!index.holds_any_under(r"C:\w"));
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
