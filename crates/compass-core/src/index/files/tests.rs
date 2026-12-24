use crate::index::tests::{paths, record};
use crate::index::{NoPath, SearchIndex, VolumeId};
use crate::{Entry, PathRule, SearchRequest};

fn named(index: &SearchIndex, volume: VolumeId, file: u64) -> Vec<(u64, String)> {
    index
        .names_of(volume, file)
        .into_iter()
        .map(|name| (name.parent, name.name))
        .collect()
}

fn saved_names(index: &SearchIndex, volume: VolumeId) -> Vec<(u64, u64, String)> {
    let mut names = Vec::new();
    index.for_each_name(volume, &mut |file, parent, name, _| {
        names.push((file, parent, name.to_owned()));
    });
    names
}

fn small_volume() -> (SearchIndex, VolumeId) {
    let mut index = SearchIndex::with_rule(PathRule::Folded);
    let volume = index.add_volume("C:\\", 5);
    index.add_name(volume, 10, 5, "docs", true);
    index.add_name(volume, 11, 10, "a.txt", true);
    index.insert(Entry {
        is_dir: true,
        ..record("C:\\docs")
    });
    index.insert(record("C:\\docs\\a.txt"));
    (index, volume)
}

#[test]
fn files_are_found_by_id_at_the_nodes_their_records_use() {
    let (mut index, volume) = small_volume();
    assert_eq!(index.file_path(volume, 5).as_deref(), Ok("C:\\"));
    assert_eq!(index.file_path(volume, 10).as_deref(), Ok("C:\\docs"));
    assert_eq!(
        index.file_path(volume, 11).as_deref(),
        Ok("C:\\docs\\a.txt")
    );
    assert_eq!(index.file_path(volume, 99), Err(NoPath::Unknown(99)));
    assert_eq!(named(&index, volume, 11), vec![(10, "a.txt".to_owned())]);
    assert!(index.has_name(volume, 11, 10, "a.txt"));
    assert!(
        !index.has_name(volume, 11, 10, "A.TXT"),
        "the spelling counts"
    );
    assert!(!index.has_name(volume, 11, 5, "a.txt"));
    assert_eq!(index.memory_report().nodes, 3);
    assert_eq!(index.file_count(volume), 3);

    assert!(!index.add_name(volume, 11, 10, "a.txt", true));
    assert!(index.add_name(volume, 11, 10, "A.txt", true));
    assert_eq!(paths(&index), vec!["C:\\docs", "C:\\docs\\A.txt"]);
    assert_eq!(index.memory_report().nodes, 3);
}

#[test]
fn a_forgotten_volume_keeps_its_records_until_they_are_removed() {
    let (mut index, volume) = small_volume();
    index.add_name(volume, 12, 10, "unindexed.txt", true);
    index.add_name(volume, 31, 30, "orphan.txt", true);
    let other = index.add_volume("D:\\", 5);
    index.add_name(other, 10, 5, "keep", true);
    index.insert(record("D:\\keep"));
    assert_eq!(index.volume_at("c:/"), Some(volume));
    assert_eq!(index.volume_at("D:"), Some(other));
    assert_eq!(index.volume_at("E:\\"), None);
    assert_eq!(index.volume_at("E:\\"), None);

    index.forget_volume(volume);
    assert_eq!(index.file_count(volume), 0);
    assert_eq!(index.file_path(volume, 11), Err(NoPath::Unknown(11)));
    assert!(saved_names(&index, volume).is_empty());
    assert_eq!(
        paths(&index),
        vec!["C:\\docs", "C:\\docs\\a.txt", "D:\\keep"]
    );

    index.delete_subtree("C:\\");
    assert_eq!(paths(&index), vec!["D:\\keep"]);
    assert_eq!(index.file_path(other, 10).as_deref(), Ok("D:\\keep"));
    assert_eq!(index.file_count(other), 2);
    assert_eq!(index.add_volume("C:\\", 5), volume);
    index.add_name(volume, 10, 5, "docs", true);
    assert_eq!(index.file_path(volume, 10).as_deref(), Ok("C:\\docs"));
}

#[test]
fn a_renamed_directory_takes_its_names_and_records_along() {
    let (mut index, volume) = small_volume();
    index.add_name(volume, 20, 5, "archive", true);
    assert!(
        !index.set_name(volume, 10, 5, "docs", true),
        "nothing changed"
    );
    assert!(index.set_name(volume, 10, 20, "papers", true));
    assert_eq!(
        index.file_path(volume, 11).as_deref(),
        Ok("C:\\archive\\papers\\a.txt")
    );
    assert_eq!(
        paths(&index),
        vec!["C:\\archive\\papers\\a.txt", "C:\\archive\\papers"],
        "a record whose name changes takes a new slot"
    );
    assert!(!index.contains_path("C:\\docs\\a.txt"));
    let request = SearchRequest {
        query: Some("a.txt".into()),
        under: Some("C:\\archive".into()),
        ..Default::default()
    };
    assert_eq!(index.search(&request).unwrap().len(), 1);

    index.clear_records_under(&[(volume, 10)]);
    assert!(index.is_empty());
    assert_eq!(
        index.file_path(volume, 11).as_deref(),
        Ok("C:\\archive\\papers\\a.txt")
    );
    index.insert(record("C:\\archive\\papers\\a.txt"));
    assert_eq!(index.memory_report().nodes, 4, "C:, archive, papers, a.txt");

    index.add_name(volume, 30, 10, "inner", true);
    assert!(index.set_name(volume, 10, 30, "papers", true));
    assert_eq!(index.file_path(volume, 10), Err(NoPath::Unknown(10)));
    assert_eq!(index.file_path(volume, 11), Err(NoPath::Unknown(10)));
    assert!(index.is_empty(), "records without a path are dropped");
}

#[test]
fn a_parent_named_before_it_is_known_is_placed_later() {
    let mut index = SearchIndex::with_rule(PathRule::Folded);
    let volume = index.add_volume("C:\\", 5);
    index.add_name(volume, 11, 10, "a.txt", true);
    index.add_name(volume, 12, 10, "b.txt", true);
    assert_eq!(index.file_path(volume, 11), Err(NoPath::Unknown(10)));
    assert!(!index.knows_file(volume, 10));
    assert_eq!(named(&index, volume, 11), vec![(10, "a.txt".to_owned())]);

    index.add_name(volume, 10, 5, "docs", true);
    assert!(index.knows_file(volume, 10));
    assert_eq!(
        index.file_path(volume, 12).as_deref(),
        Ok("C:\\docs\\b.txt")
    );

    index.add_name(volume, 21, 20, "c.txt", true);
    index.insert(record("C:\\System\\hidden\\c.txt"));
    index.insert(record("C:\\System\\hidden\\d.txt"));
    index.place_file(volume, 20, "C:\\System\\hidden");
    assert_eq!(
        index.file_path(volume, 21).as_deref(),
        Ok("C:\\System\\hidden\\c.txt")
    );
    assert_eq!(index.len(), 2);
    assert!(index.contains_path("C:\\System\\hidden\\c.txt"));
    assert!(index.contains_path("C:\\System\\hidden\\d.txt"));
    assert!(named(&index, volume, 20).is_empty());
    assert!(saved_names(&index, volume)
        .iter()
        .all(|(file, _, _)| *file != 20));

    index.add_name(volume, 41, 40, "lost.txt", true);
    let before = index.file_count(volume);
    index.remove_file(volume, 41);
    assert_eq!(index.file_count(volume), before - 2);
}

#[test]
fn a_file_keeps_every_name_until_each_is_removed() {
    let (mut index, volume) = small_volume();
    index.add_name(volume, 20, 5, "links", true);
    assert!(index.add_name(volume, 11, 20, "b.txt", true));
    assert!(index.add_name(volume, 11, 20, "c.txt", true));
    assert_eq!(index.name_count(volume, 11), 3);
    assert_eq!(
        named(&index, volume, 11),
        vec![
            (10, "a.txt".to_owned()),
            (20, "b.txt".to_owned()),
            (20, "c.txt".to_owned())
        ]
    );
    assert_eq!(
        saved_names(&index, volume),
        vec![
            (10, 5, "docs".to_owned()),
            (11, 10, "a.txt".to_owned()),
            (11, 20, "b.txt".to_owned()),
            (11, 20, "c.txt".to_owned()),
            (20, 5, "links".to_owned()),
        ]
    );

    assert!(index.remove_name(volume, 11, 10, "a.txt"));
    assert!(!index.remove_name(volume, 11, 10, "a.txt"));
    assert_eq!(
        index.file_path(volume, 11).as_deref(),
        Ok("C:\\links\\b.txt")
    );
    assert!(index.contains_path("C:\\docs\\a.txt"));
    index.delete_subtree("C:\\docs\\a.txt");
    assert!(!index.contains_path("C:\\docs\\a.txt"));

    index.remove_file(volume, 11);
    assert_eq!(index.name_count(volume, 11), 0);
    assert_eq!(index.file_path(volume, 11), Err(NoPath::Unknown(11)));
    assert!(index.find_node("C:\\links\\b.txt").is_none());
    assert!(index.find_node("C:\\links").is_some());
    assert_eq!(paths(&index), vec!["C:\\docs"]);
}

#[test]
fn a_record_inserted_with_its_file_id_names_the_file() {
    let mut index = SearchIndex::with_rule(PathRule::Folded);
    let volume = index.add_volume("C:\\", 5);
    let directory = Entry {
        is_dir: true,
        ..record("C:\\one")
    };
    assert!(!index.insert_identified(directory, volume, 10));
    assert!(!index.insert_identified(record("C:\\one\\a.txt"), volume, 11));
    assert!(
        index.insert_identified(record("C:\\one\\b.txt"), volume, 11),
        "a second name of a known file"
    );
    assert!(!index.insert_identified(record("C:\\one\\b.txt"), volume, 11));
    assert_eq!(
        named(&index, volume, 11),
        vec![(10, "a.txt".to_owned()), (10, "b.txt".to_owned())]
    );
    index.add_name(volume, 31, 30, "deep.txt", true);
    index.insert_identified(
        Entry {
            is_dir: true,
            ..record("C:\\two")
        },
        volume,
        30,
    );
    assert_eq!(
        index.file_path(volume, 31).as_deref(),
        Ok("C:\\two\\deep.txt")
    );
}

#[test]
fn names_differing_only_in_case_go_to_the_file_noted_last() {
    let (mut index, volume) = small_volume();
    assert!(index.add_name(volume, 12, 10, "A.TXT", true));
    assert_eq!(index.take_displaced(), vec![(volume, 11)]);
    assert_eq!(index.name_count(volume, 11), 0);
    assert_eq!(
        index.file_path(volume, 12).as_deref(),
        Ok("C:\\docs\\A.TXT")
    );
    assert!(index.take_displaced().is_empty());

    index.add_name(volume, 20, 5, "Docs2", true);
    index.add_name(volume, 21, 20, "A.txt", true);
    index.add_name(volume, 22, 20, "only-here.txt", true);
    index.insert(record("C:\\Docs2\\only-here.txt"));
    assert!(index.set_name(volume, 10, 5, "DOCS2", true));
    assert_eq!(
        index.file_path(volume, 22).as_deref(),
        Ok("C:\\DOCS2\\only-here.txt")
    );
    assert_eq!(
        index.file_path(volume, 12).as_deref(),
        Ok("C:\\DOCS2\\A.TXT")
    );
    let mut displaced: Vec<u64> = index
        .take_displaced()
        .into_iter()
        .map(|(_, file)| file)
        .collect();
    displaced.sort_unstable();
    assert_eq!(displaced, vec![20, 21]);
    assert!(index.contains_path("C:\\docs2\\only-here.txt"));
    assert!(index.contains_path("C:\\docs2\\a.txt"));
}

#[test]
fn removing_records_keeps_the_files_known_by_id() {
    let (mut index, volume) = small_volume();
    index.insert(record("C:\\docs\\by-path-only.txt"));
    index.insert(record("C:\\other\\x.txt"));
    index.delete_subtree("C:\\docs");
    assert_eq!(paths(&index), vec!["C:\\other\\x.txt"]);
    assert_eq!(
        index.file_path(volume, 11).as_deref(),
        Ok("C:\\docs\\a.txt")
    );
    assert!(index.find_node("C:\\docs\\by-path-only.txt").is_none());
    index.remove_file(volume, 11);
    index.remove_file(volume, 10);
    assert!(index.find_node("C:\\docs").is_none());
    assert_eq!(index.file_path(volume, 5).as_deref(), Ok("C:\\"));
}

#[test]
fn compaction_keeps_files_findable_by_id() {
    let mut index = SearchIndex::with_rule(PathRule::Folded);
    let volume = index.add_volume("C:\\", 5);
    index.add_name(volume, 10, 5, "keep", true);
    index.add_name(volume, 20, 5, "late-parent", true);
    for file in 0..2_000u64 {
        let path = format!("C:\\keep\\f{file}.txt");
        index.insert_identified(record(&path), volume, 1_000 + file);
    }
    index.add_name(volume, 1_000, 20, "second-name.txt", true);
    index.add_name(volume, 30, 5, "z-new-parent", true);
    index.set_name(volume, 10, 30, "kept", true);
    let removed: Vec<String> = (10..2_000)
        .map(|file| format!("C:\\z-new-parent\\kept\\f{file}.txt"))
        .collect();
    for file in 10..2_000u64 {
        index.remove_file(volume, 1_000 + file);
    }
    index.apply_changes(Vec::new(), &removed);
    let report = index.memory_report();
    assert_eq!(report.entries, 10);
    assert_eq!(report.slots, 10, "compacted");
    assert_eq!(
        index.file_path(volume, 1_003).as_deref(),
        Ok("C:\\z-new-parent\\kept\\f3.txt")
    );
    assert_eq!(index.name_count(volume, 1_000), 2);
    assert_eq!(
        index.file_path(volume, 10).as_deref(),
        Ok("C:\\z-new-parent\\kept")
    );
    assert!(index.contains_path("C:\\z-new-parent\\kept\\f9.txt"));
    assert!(index.add_name(volume, 5_000, 10, "after.txt", true));
    assert_eq!(
        index.file_path(volume, 5_000).as_deref(),
        Ok("C:\\z-new-parent\\kept\\after.txt")
    );
}

#[test]
fn many_names_can_be_added_in_any_order() {
    let rows: Vec<(u64, u64, &str, bool)> = vec![
        (13, 12, "deep.txt", true),
        (12, 11, "c", true),
        (11, 10, "b", true),
        (10, 5, "a", true),
        (13, 10, "link.txt", true),
        (40, 99, "orphan.txt", true),
        (20, 21, "loop-a", true),
        (21, 20, "loop-b", true),
        (30, 5, "bad\u{FFFD}", false),
        (31, 30, "below.txt", true),
    ];
    let mut index = SearchIndex::with_rule(PathRule::Folded);
    let volume = index.add_volume("C:\\", 5);
    index.insert(record("C:\\a\\b\\c\\deep.txt"));
    let nodes_before = index.memory_report().nodes;
    index.add_names(volume, rows.len(), |row| rows[row]);
    assert_eq!(
        index.file_path(volume, 13).as_deref(),
        Ok("C:\\a\\b\\c\\deep.txt")
    );
    assert_eq!(index.name_count(volume, 13), 2);
    assert_eq!(index.file_path(volume, 40), Err(NoPath::Unknown(99)));
    assert!(index.file_path(volume, 20).is_err());
    assert!(index.file_path(volume, 21).is_err());
    assert_eq!(index.file_path(volume, 31), Err(NoPath::NonUnicode));
    assert_eq!(index.memory_report().nodes, nodes_before + 7);
    let mut saved = saved_names(&index, volume);
    saved.sort();
    let mut expected: Vec<(u64, u64, String)> = rows
        .iter()
        .map(|&(file, parent, name, _)| (file, parent, name.to_owned()))
        .collect();
    expected.sort();
    saved.retain(|(file, _, _)| *file != 20 && *file != 21);
    expected.retain(|(file, _, _)| *file != 20 && *file != 21);
    assert_eq!(saved, expected);
}
