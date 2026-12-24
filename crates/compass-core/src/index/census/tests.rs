use super::*;
use crate::index::tests::record;
use crate::index::VolumeId;
use crate::{Entry, PathRule, Store};

fn keys(name: &str) -> usize {
    name_keys(&fold(name)).len()
}

fn sample() -> (SearchIndex, VolumeId) {
    let mut index = SearchIndex::with_rule(PathRule::Folded);
    let volume = index.add_volume("C:\\", 5);
    index.add_name(volume, 10, 5, "cache", true);
    index.insert(Entry {
        name: "C:\\".into(),
        is_dir: true,
        ..record("C:\\")
    });
    for path in [
        "C:\\a\\x64\\setup.exe",
        "C:\\b\\x64\\setup.exe",
        "C:\\c\\X64\\Setup.exe",
    ] {
        index.insert(record(path));
    }
    (index, volume)
}

#[test]
fn arena_names_and_searchable_names_are_counted_apart() {
    let census = sample().0.census();
    let arena = census.arena_names;
    assert_eq!(
        (
            arena.count,
            arena.bytes,
            arena.distinct,
            arena.distinct_bytes
        ),
        (11, 46, 9, 34),
        "C:, cache, a, b, c, x64 twice, X64, setup.exe twice, Setup.exe"
    );
    let records = census.record_names;
    assert_eq!(
        (records.count, records.bytes, records.distinct),
        (4, 30, 3),
        "C:\\ (odd), setup.exe twice, Setup.exe"
    );
    assert_eq!((census.folded_names, census.folded_bytes), (2, 12));
    assert_eq!(census.live_postings, keys("C:\\") + 3 * keys("setup.exe"));
    assert_eq!(census.name_level_postings, keys("C:\\") + keys("setup.exe"));
    assert_eq!(
        (census.pruned_nodes, census.dead_slots, census.dead_postings),
        (0, 0, 0)
    );
    assert_eq!(census.arena.occupied, 46);
}

#[test]
fn freed_pruned_and_renamed_storage_is_occupied_but_not_live() {
    let (mut index, volume) = sample();
    assert!(index.set_name(volume, 10, 5, "cached-files", true));
    index.remove_records(&["C:\\a\\x64\\setup.exe".to_owned()]);
    let census = index.census();
    assert_eq!((census.pruned_nodes, census.dead_slots), (3, 1));
    assert_eq!(
        census.arena.occupied - census.arena_names.bytes,
        "cache".len() + "a".len() + "x64".len() + "setup.exe".len()
    );
    assert_eq!(
        census.nodes.live,
        Some(census.nodes.occupied - 3 * size_of::<Node>())
    );
    assert_eq!(
        census.slots.live,
        Some(census.slots.occupied - size_of::<Slot>() - size_of::<u32>())
    );
    assert_eq!(census.dead_postings, keys("setup.exe"));
    assert_eq!(census.live_postings, keys("C:\\") + 2 * keys("setup.exe"));
}

#[test]
fn every_posting_and_allocated_byte_is_accounted_for() {
    let (mut index, _) = sample();
    index.remove_records(&["C:\\b\\x64\\setup.exe".to_owned()]);
    let census = index.census();
    let report = index.memory_report();
    let lists: usize = census.lengths.iter().map(|lists| lists.lists).sum();
    let postings: usize = census.lengths.iter().map(|lists| lists.postings).sum();
    assert_eq!(
        (lists, postings),
        (report.trigram_count, report.trigram_postings)
    );
    let list_bytes: usize = census.lengths.iter().map(|lists| lists.bytes).sum();
    assert_eq!(census.layout.bytes(), list_bytes);
    assert_eq!(
        census.live_postings + census.dead_postings,
        report.trigram_postings
    );
    let allocated: usize = [
        census.nodes,
        census.slots,
        census.arena,
        census.odd_names,
        census.children,
        census.file_ids,
        census.postings,
    ]
    .iter()
    .map(|usage| usage.allocated)
    .sum();
    assert_eq!(allocated, report.total());
}

#[test]
fn list_lengths_fall_in_powers_of_four() {
    let buckets: Vec<usize> = [1, 3, 4, 15, 16, 262_143, 262_144, 10_000_000]
        .into_iter()
        .map(length_bucket)
        .collect();
    assert_eq!(buckets, [0, 0, 1, 1, 2, 8, 9, 9]);
}

#[test]
fn an_empty_index_has_a_census() {
    let text = SearchIndex::default().census().to_string();
    assert!(text.contains("packed blocks"), "{text}");
}

#[test]
#[ignore = "loads the saved store named by COMPASS_MEASURE_DB"]
fn saved_index_census() {
    let path = std::env::var("COMPASS_MEASURE_DB").expect("COMPASS_MEASURE_DB names a store");
    assert!(
        std::path::Path::new(&path).is_file(),
        "{path} is not a file"
    );
    let index = Store::open(&path).unwrap().load_index().unwrap();
    assert!(!index.is_empty(), "{path} holds no records");
    eprintln!("{} records from {path}", index.len());
    eprintln!("{}", index.census());
}
