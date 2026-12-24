use std::time::Instant;

use anyhow::anyhow;

use super::*;
use crate::tests::{entry, exact, slashed};
use crate::{attribute, input, PathRule, SearchIndex, SearchRequest};

#[test]
fn sqlite_round_trip_and_schema_version() {
    let mut store = Store::in_memory().unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    let entries = vec![entry("/x/a", "a", Some(0), false, attribute::HIDDEN)];
    store.save_entries(&entries).unwrap();
    assert_eq!(store.load_entries().unwrap(), entries);
    store
        .upsert_entries(&[entry("/x/a", "renamed", Some(1), false, 0)])
        .unwrap();
    assert_eq!(store.load_entries().unwrap()[0].name, "renamed");
    store.clear().unwrap();
    assert!(store.load_entries().unwrap().is_empty());
}

pub(super) fn file_name(parent: u64, name: &str) -> FileName {
    FileName {
        parent,
        name: name.into(),
        unicode: true,
    }
}

pub(super) fn saved_names(store: &Store, volume: &str) -> Vec<(u64, FileName)> {
    let mut names = Vec::new();
    assert!(store
        .for_each_name(volume, |id, name| {
            names.push((id, name));
            true
        })
        .unwrap());
    names
}

#[test]
fn volume_state_is_saved_with_the_entries_and_moves_with_each_batch() {
    let mut store = Store::in_memory().unwrap();
    let high = 0xFFFE_0000_0000_0010u64;
    let checkpoint = Checkpoint {
        volume: "c:".into(),
        root_id: 5,
        journal_id: u64::MAX - 7,
        next_usn: 1_000,
        renames: vec![
            (11, file_name(10, "a-before.txt")),
            (
                high,
                FileName {
                    parent: 10,
                    name: "\u{fffd}-before.bin".into(),
                    unicode: false,
                },
            ),
        ],
    };
    let image = |visit: &mut NameVisitor<'_>| {
        visit(10, 5, "docs", true);
        visit(11, 10, "a.txt", true);
        visit(11, 5, "a-link.txt", true);
        visit(high, 10, "\u{fffd}.bin", false);
    };
    store
        .save_snapshot(
            &[entry("C:\\docs\\a.txt", "a.txt", Some(1), false, 0)],
            &[VolumeImage {
                checkpoint: checkpoint.clone(),
                names: &image,
            }],
            &[("resumable", "1"), ("scope", "c:")],
        )
        .unwrap();
    assert_eq!(store.checkpoints().unwrap(), vec![checkpoint.clone()]);
    assert_eq!(
        saved_names(&store, "c:"),
        vec![
            (
                high,
                FileName {
                    parent: 10,
                    name: "\u{fffd}.bin".into(),
                    unicode: false
                }
            ),
            (10, file_name(5, "docs")),
            (11, file_name(10, "a.txt")),
            (11, file_name(5, "a-link.txt")),
        ]
    );
    assert!(saved_names(&store, "d:").is_empty());
    assert_eq!(store.meta("resumable").unwrap().as_deref(), Some("1"));
    assert_eq!(store.meta("missing").unwrap(), None);

    let moved = Checkpoint {
        next_usn: 2_000,
        renames: vec![(12, file_name(10, "b-before.txt"))],
        ..checkpoint
    };
    store
        .apply_checkpointed(
            &[entry("C:\\docs\\b.txt", "b.txt", Some(2), false, 0)],
            &["C:\\docs\\a.txt".into()],
            &[VolumeChange {
                checkpoint: moved.clone(),
                files: vec![
                    (11, vec![file_name(5, "a-link.txt")]),
                    (high, Vec::new()),
                    (12, vec![file_name(10, "b.txt")]),
                ],
            }],
            &[("resumable", "0")],
        )
        .unwrap();
    assert_eq!(store.checkpoints().unwrap(), vec![moved.clone()]);
    assert_eq!(
        saved_names(&store, "c:"),
        vec![
            (10, file_name(5, "docs")),
            (11, file_name(5, "a-link.txt")),
            (12, file_name(10, "b.txt")),
        ]
    );
    assert_eq!(store.meta("resumable").unwrap().as_deref(), Some("0"));
    assert_eq!(store.meta("scope").unwrap().as_deref(), Some("c:"));
    assert_eq!(store.load_entries().unwrap().len(), 1);

    let settled = Checkpoint {
        next_usn: 3_000,
        renames: Vec::new(),
        ..moved
    };
    store
        .apply_checkpointed(
            &[],
            &[],
            &[VolumeChange {
                checkpoint: settled.clone(),
                files: Vec::new(),
            }],
            &[],
        )
        .unwrap();
    assert_eq!(store.checkpoints().unwrap(), vec![settled]);
    assert_eq!(stored_renames(&store), 0);

    let mut seen = 0;
    assert!(!store
        .for_each_name("c:", |_, _| {
            seen += 1;
            false
        })
        .unwrap());
    assert_eq!(seen, 1);

    store
        .save_entries(&[entry("C:\\other", "other", Some(1), false, 0)])
        .unwrap();
    assert!(store.checkpoints().unwrap().is_empty());
    assert!(saved_names(&store, "c:").is_empty());
    assert_eq!(store.meta("resumable").unwrap(), None);
}

#[test]
fn sqlite_apply_changes_deletes_only_separator_bounded_subtrees() {
    let mut store = Store::in_memory().unwrap().with_rule(PathRule::Folded);
    store
        .save_entries(&[
            entry("C:/work/project/a.rs", "a.rs", Some(5), false, 0),
            entry("C:/work/project/sub/b.rs", "b.rs", Some(6), false, 0),
            entry("C:/work/project2/c.rs", "c.rs", Some(7), false, 0),
        ])
        .unwrap();
    store
        .apply_changes(
            &[entry("C:/work/project/new.rs", "new.rs", Some(8), false, 0)],
            &["C:\\work\\project".into()],
        )
        .unwrap();
    let paths: Vec<String> = store
        .load_entries()
        .unwrap()
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    assert_eq!(
        paths,
        vec![
            "C:/work/project/new.rs".to_owned(),
            "C:/work/project2/c.rs".to_owned(),
        ]
    );
}

#[test]
fn sqlite_uses_index_identity_for_upserts_and_subtree_deletes() {
    let mut store = Store::in_memory().unwrap().with_rule(PathRule::Folded);
    store
        .save_entries(&[
            entry("C:\\Été", "Été", None, true, attribute::DIRECTORY),
            entry("C:\\Été\\a.txt", "a.txt", Some(1), false, 0),
            entry("C:\\Été-old\\b.txt", "b.txt", Some(1), false, 0),
        ])
        .unwrap();
    store
        .upsert_entries(&[entry("c:/été/A.TXT", "A.TXT", Some(2), false, 0)])
        .unwrap();
    let loaded = store.load_entries().unwrap();
    assert_eq!(loaded.len(), 3);
    assert!(loaded.iter().any(|entry| entry.path == "c:/été/A.TXT"));

    store.delete_subtree("c:/ÉTÉ/").unwrap();
    let paths: Vec<_> = store
        .load_entries()
        .unwrap()
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    assert_eq!(paths, vec!["C:\\Été-old\\b.txt".to_owned()]);
}

#[test]
fn sqlite_subtree_delete_is_an_indexed_range_not_a_table_scan() {
    let store = Store::in_memory().unwrap();
    for sql in [
        "DELETE FROM entries WHERE key = 'c:/x'",
        "DELETE FROM entries WHERE key >= 'c:/x/' AND key < 'c:/x0'",
    ] {
        let plan: Vec<String> = store
            .connection
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map([], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(
            plan.iter().any(|step| step.contains("PRIMARY KEY")),
            "{sql} does not use the primary key: {plan:?}"
        );
    }
}

pub(super) struct TempFile(pub(super) std::path::PathBuf);

impl TempFile {
    pub(super) fn new(label: &str) -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        Self(std::env::temp_dir().join(format!(
            "compass-core-{label}-{}-{nonce}.db",
            std::process::id()
        )))
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let mut name = self.0.clone().into_os_string();
            name.push(suffix);
            let _ = std::fs::remove_file(name);
        }
    }
}

#[test]
fn a_file_store_uses_the_write_ahead_log_and_survives_reopening() {
    let file = TempFile::new("wal");
    let entries = vec![entry("/x/a", "a", Some(1), false, 0)];
    {
        let mut store = Store::open(&file.0).unwrap();
        let mode: String = store
            .connection
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        let synchronous: i64 = store
            .connection
            .pragma_query_value(None, "synchronous", |row| row.get(0))
            .unwrap();
        assert_eq!(synchronous, 1, "NORMAL");
        store.save_entries(&entries).unwrap();
    }
    let store = Store::open(&file.0).unwrap();
    assert_eq!(store.load_entries().unwrap(), entries);
    assert_eq!(store.load_index().unwrap().len(), 1);
}

#[test]
fn a_corrupt_database_is_reported_as_a_store_fault() {
    let garbage = TempFile::new("garbage");
    std::fs::write(&garbage.0, vec![0x5a; 8192]).unwrap();
    let error = Store::open(&garbage.0)
        .err()
        .expect("garbage must not open");
    assert_eq!(store_fault(&error), Some(StoreFault::Corrupt), "{error:#}");

    let damaged = TempFile::new("damaged");
    {
        let mut store = Store::open(&damaged.0).unwrap();
        let entries: Vec<Entry> = (0..2_000)
            .map(|i| {
                entry(
                    &format!("/x/file-{i:05}.txt"),
                    "file.txt",
                    Some(i),
                    false,
                    0,
                )
            })
            .collect();
        store.save_entries(&entries).unwrap();
        store
            .connection
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
    }
    let mut bytes = std::fs::read(&damaged.0).unwrap();
    assert!(bytes.len() > 16_384, "{} bytes", bytes.len());
    for byte in &mut bytes[4096..] {
        *byte = 0xa5;
    }
    std::fs::write(&damaged.0, bytes).unwrap();
    let error = Store::open(&damaged.0)
        .and_then(|store| store.load_index())
        .err()
        .expect("damaged pages must not load");
    assert_eq!(store_fault(&error), Some(StoreFault::Corrupt), "{error:#}");
}

#[test]
fn a_database_from_a_newer_version_is_reported_as_a_store_fault() {
    let file = TempFile::new("newer");
    {
        let connection = Connection::open(&file.0).unwrap();
        connection
            .execute_batch(&format!("PRAGMA user_version = {};", SCHEMA_VERSION + 1))
            .unwrap();
    }
    let error = Store::open(&file.0)
        .err()
        .expect("newer schema must not open");
    assert_eq!(
        store_fault(&error),
        Some(StoreFault::NewerSchema {
            found: SCHEMA_VERSION + 1
        })
    );
    assert!(format!("{error:#}").contains("newer than supported"));
}

#[test]
fn an_environment_failure_is_not_a_store_fault() {
    let directory = TempFile::new("directory");
    std::fs::create_dir(&directory.0).unwrap();
    let error = Store::open(&directory.0)
        .err()
        .expect("a directory must not open");
    assert_eq!(store_fault(&error), None, "{error:#}");
    std::fs::remove_dir(&directory.0).unwrap();
    assert_eq!(store_fault(&anyhow!("disk full")), None);
}

#[test]
fn sqlite_discards_version_one_cache() {
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(
            "CREATE TABLE entries (path TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL,
                   size INTEGER, created INTEGER, modified INTEGER, is_dir INTEGER NOT NULL,
                   attributes INTEGER NOT NULL);
                 CREATE INDEX entries_name_idx ON entries(name);
                 INSERT INTO entries VALUES ('C:/old', 'old', 1, NULL, NULL, 0, 0);
                 PRAGMA user_version = 1;",
        )
        .unwrap();
    let mut store = Store::from_connection(connection).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert!(store.load_entries().unwrap().is_empty());
    store
        .save_entries(&[entry("C:/new", "new", Some(1), false, 0)])
        .unwrap();
    assert_eq!(store.load_entries().unwrap().len(), 1);
}

#[test]
#[ignore = "manual 1M-entry memory/performance benchmark"]
fn benchmark_one_million_entries() {
    let build_started = Instant::now();
    let entries: Vec<Entry> = (0..1_000_000)
        .map(|index| {
            let name = if index % 5_000 == 0 {
                format!("x{:02}.txt", (index / 5_000) % 100)
            } else {
                format!("document-{index:07}.txt")
            };
            let path = if index % 5_000 == 0 {
                format!("C:/benchmark/{index}/{name}")
            } else {
                format!("C:/benchmark/{name}")
            };
            Entry {
                path,
                name,
                size: Some((index % 1_000_000) as u64),
                created: None,
                modified: None,
                is_dir: false,
                attributes: 0,
            }
        })
        .collect();
    let index = SearchIndex::new(entries);
    let build_elapsed = build_started.elapsed();

    let mut samples: [Vec<std::time::Duration>; 4] =
        std::array::from_fn(|_| Vec::with_capacity(100));
    let mut total_hits = [0usize; 4];
    for iteration in 0..100 {
        let mut value = 900_001 + iteration;
        if value % 5_000 == 0 {
            value += 1;
        }
        let expected_name = format!("document-{value:07}.txt");
        let cases = [
            SearchRequest {
                query: Some(expected_name.clone()),
                exact: true,
                ..Default::default()
            },
            SearchRequest {
                query: Some(format!("{value:07}")),
                ..Default::default()
            },
            SearchRequest {
                query: Some(format!("document-{value:07}.*")),
                ..Default::default()
            },
            SearchRequest {
                query: Some("x0O".into()),
                fuzzy: true,
                max_edits: Some(1),
                ..Default::default()
            },
        ];

        for (case_index, request) in cases.iter().enumerate() {
            let started = Instant::now();
            let results = index.search(request).unwrap();
            samples[case_index].push(started.elapsed());
            total_hits[case_index] += results.len();
            if case_index < 3 {
                assert_eq!(results.len(), 1);
                assert_eq!(results[0].name, expected_name);
            } else {
                assert_eq!(results.len(), 20);
            }
        }
    }

    let estimated_bytes = index.memory_report().total();
    let p95 = |values: &[std::time::Duration]| {
        let mut sorted = values.to_vec();
        sorted.sort_unstable();
        let rank = (sorted.len() * 95).div_ceil(100);
        sorted[rank - 1]
    };

    for query in ["d", "doc", "docum", "document-0900"] {
        let request = SearchRequest {
            query: Some(query.into()),
            fuzzy: true,
            rank: true,
            limit: Some(50),
            ..Default::default()
        };
        let timings: Vec<_> = (0..20)
            .map(|_| {
                let started = Instant::now();
                let results = index.search(&request).unwrap();
                assert_eq!(results.len(), 50);
                started.elapsed()
            })
            .collect();
        eprintln!("ranked fuzzy {query:?}: p95={:.2?}", p95(&timings));
    }
    for (query, rank) in [("q", false), ("q", true)] {
        let request = SearchRequest {
            query: Some(query.into()),
            rank,
            limit: Some(50),
            ..Default::default()
        };
        let timings: Vec<_> = (0..20)
            .map(|_| {
                let started = Instant::now();
                index.search(&request).unwrap();
                started.elapsed()
            })
            .collect();
        eprintln!("scan {query:?} rank={rank}: p95={:.2?}", p95(&timings));
    }
    for (query, extension, limit) in [
        (Some("document-0900"), None, None),
        (Some("documnet-0900123"), None, None),
        (Some("doc"), None, None),
        (Some("doc"), None, Some(20)),
        (None, Some("txt"), None),
    ] {
        for rank in [false, true] {
            let mut request = SearchRequest {
                query: query.map(str::to_owned),
                extensions: extension.into_iter().map(str::to_owned).collect(),
                limit,
                rank,
                ..Default::default()
            };
            request.fuzzy = input::fuzzy_by_default(&request);
            let mut hits = 0;
            let timings: Vec<_> = (0..10)
                .map(|_| {
                    let started = Instant::now();
                    hits = index.search(&request).unwrap().len();
                    started.elapsed()
                })
                .collect();
            eprintln!(
                "cli default {query:?} type={extension:?} limit={limit:?} rank={rank} fuzzy={}: hits={hits} p95={:.2?}",
                request.fuzzy,
                p95(&timings)
            );
        }
    }
    eprintln!(
        "1M entries: build={:.2?}; 100 searches each: exact hits={} p95={:.2?}, substring hits={} p95={:.2?}, wildcard hits={} p95={:.2?}, fuzzy-short hits={} p95={:.2?}; estimated retained index payload={:.1} MiB (array, arena and posting capacities plus hash table buckets; excludes allocator overhead)",
        build_elapsed,
        total_hits[0], p95(&samples[0]),
        total_hits[1], p95(&samples[1]),
        total_hits[2], p95(&samples[2]),
        total_hits[3], p95(&samples[3]),
        estimated_bytes as f64 / (1024.0 * 1024.0),
    );
    assert_eq!(total_hits, [100, 100, 100, 2_000]);
}

pub(super) fn rows_changed(store: &Store) -> u64 {
    store.connection.total_changes()
}

pub(super) fn by_path(mut entries: Vec<Entry>) -> Vec<Entry> {
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    entries
}

pub(super) fn stored_entries(store: &Store) -> Vec<Entry> {
    by_path(store.load_entries().unwrap())
}

pub(super) fn live_entries(index: &SearchIndex) -> Vec<Entry> {
    by_path(index.active_entries().collect())
}

pub(super) fn file(number: usize, size: u64) -> Entry {
    let name = format!("file{number}.txt");
    entry(
        &format!("C:/dir{}/{name}", number % 7),
        &name,
        Some(size),
        false,
        0,
    )
}

pub(super) fn checkpoint(volume: &str, next_usn: i64) -> Checkpoint {
    Checkpoint {
        volume: volume.into(),
        root_id: 5,
        journal_id: 9,
        next_usn,
        renames: vec![(11, file_name(10, &format!("before-{next_usn}.txt")))],
    }
}

pub(super) fn stored_renames(store: &Store) -> i64 {
    store
        .connection
        .query_row("SELECT COUNT(*) FROM renames", [], |row| row.get(0))
        .unwrap()
}

pub(super) fn names_of(list: &[(u64, u64, &'static str)]) -> impl Fn(&mut NameVisitor<'_>) {
    let list = list.to_vec();
    move |visit| {
        for &(id, parent, name) in &list {
            visit(id, parent, name, true);
        }
    }
}

pub(super) fn expected_names(list: &[(u64, u64, &'static str)]) -> Vec<(u64, FileName)> {
    list.iter()
        .map(|&(id, parent, name)| (id, file_name(parent, name)))
        .collect()
}

#[test]
fn paths_differing_only_in_case_are_stored_apart_under_the_exact_rule() {
    let mut store = Store::in_memory().unwrap().with_rule(PathRule::Exact);
    let mut index = exact(&["/r/Case/a.txt", "/r/case/a.txt", "/r/x\\", "/r/x/y"]);
    store.save_index(&index, &[], &[]).unwrap();
    let loaded = store.load_index().unwrap();
    assert_eq!(live_entries(&loaded), live_entries(&index));

    let added = slashed("/r/CASE/a.txt");
    index.apply_changes(vec![added], &["/r/Case".to_owned()]);
    store.save_index(&index, &[], &[]).unwrap();
    assert_eq!(stored_entries(&store), live_entries(&index));

    store
        .apply_changes(&[slashed("/r/case/B.txt")], &["/r/x".to_owned()])
        .unwrap();
    let paths: Vec<String> = stored_entries(&store)
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    assert_eq!(
        paths,
        ["/r/CASE/a.txt", "/r/case/B.txt", "/r/case/a.txt", "/r/x\\"]
    );
}
