use super::*;
use crate::store::rows::{ENTRY_COUNT, NAME_BYTES};
use crate::store::tests::{
    checkpoint, expected_names, file, live_entries, names_of, rows_changed, saved_names,
    stored_entries,
};
use crate::store::{not_as_kept, Checkpoint};
use crate::tests::{entry, exact, folded};
use crate::PathRule;
use crate::{condition, NameVisitor};

#[test]
fn save_index_into_an_empty_store_round_trips() {
    let index = SearchIndex::new((0..40).map(|n| file(n, n as u64)).collect());
    let mut store = Store::in_memory().unwrap();
    store.save_index(&index, &[], &[("scope", "x")]).unwrap();
    assert_eq!(stored_entries(&store), live_entries(&index));
    assert_eq!(store.load_index().unwrap().len(), 40);
    assert_eq!(store.meta("scope").unwrap().as_deref(), Some("x"));
    assert_eq!(store.meta(ENTRY_COUNT).unwrap().as_deref(), Some("40"));
    assert_eq!(
        store.meta(NAME_BYTES).unwrap(),
        Some(index.name_bytes().to_string())
    );
}

#[test]
fn save_index_writes_only_the_rows_that_changed() {
    let mut index = folded((0..200).map(|n| file(n, 10)).collect());
    let mut store = Store::in_memory().unwrap().with_rule(PathRule::Folded);
    store.save_index(&index, &[], &[]).unwrap();

    index.insert(entry(
        "C:/dir1/a-much-longer-name.txt",
        "a-much-longer-name.txt",
        Some(1),
        false,
        0,
    ));
    index.delete_subtree("C:/dir2/file2.txt");
    index.insert(file(3, 99));
    index.insert(entry("C:/dir4/File4.TXT", "File4.TXT", Some(10), false, 0));
    let before = rows_changed(&store);
    store.save_index(&index, &[], &[]).unwrap();
    assert_eq!(rows_changed(&store) - before, 5);
    assert_eq!(stored_entries(&store), live_entries(&index));
    assert!(stored_entries(&store)
        .iter()
        .any(|stored| stored.path == "C:/dir4/File4.TXT"));
}

#[test]
fn saving_an_unchanged_index_again_writes_no_entries_or_names() {
    let index = SearchIndex::new((0..50).map(|n| file(n, 1)).collect());
    let names = names_of(&[(10, 5, "a"), (11, 10, "b"), (11, 5, "b2")]);
    let mut store = Store::in_memory().unwrap();
    let save = |store: &mut Store| {
        store
            .save_index(
                &index,
                &[VolumeImage {
                    checkpoint: checkpoint("c:", 7),
                    names: &names,
                }],
                &[("scope", "x")],
            )
            .unwrap();
    };
    save(&mut store);
    let before = rows_changed(&store);
    save(&mut store);
    assert_eq!(rows_changed(&store) - before, 1 + 2);
}

#[test]
fn save_index_rewrites_only_files_whose_names_changed() {
    let mut store = Store::in_memory().unwrap();
    let index = SearchIndex::default();
    let first_c = names_of(&[(10, 5, "a"), (11, 10, "b"), (11, 5, "b2"), (12, 10, "c")]);
    let first_c = &first_c;
    let others = names_of(&[(13, 10, "d"), (20, 5, "x")]);
    let first_c_all = |visit: &mut NameVisitor<'_>| {
        first_c(visit);
        others(visit);
    };
    let d = names_of(&[(30, 5, "y")]);
    store
        .save_index(
            &index,
            &[
                VolumeImage {
                    checkpoint: checkpoint("c:", 1),
                    names: &first_c_all,
                },
                VolumeImage {
                    checkpoint: checkpoint("d:", 1),
                    names: &d,
                },
            ],
            &[],
        )
        .unwrap();
    assert_eq!(saved_names(&store, "d:"), expected_names(&[(30, 5, "y")]));

    let second = names_of(&[
        (10, 5, "a"),
        (11, 10, "b"),
        (12, 10, "c"),
        (12, 5, "c2"),
        (14, 10, "e"),
        (20, 5, "x"),
    ]);
    let before = rows_changed(&store);
    store
        .save_index(
            &index,
            &[VolumeImage {
                checkpoint: checkpoint("c:", 2),
                names: &second,
            }],
            &[],
        )
        .unwrap();
    assert_eq!(rows_changed(&store) - before, 3 + 3 + 1 + 1 + 3 + 3);
    assert_eq!(
        saved_names(&store, "c:"),
        expected_names(&[
            (10, 5, "a"),
            (11, 10, "b"),
            (12, 10, "c"),
            (12, 5, "c2"),
            (14, 10, "e"),
            (20, 5, "x"),
        ])
    );
    assert!(saved_names(&store, "d:").is_empty());
    assert_eq!(store.checkpoints().unwrap(), vec![checkpoint("c:", 2)]);
}

#[test]
fn names_out_of_id_order_are_an_error_and_change_nothing() {
    let index = SearchIndex::default();
    let mut store = Store::in_memory().unwrap();
    let good = names_of(&[(10, 5, "a"), (11, 10, "b")]);
    let save = |store: &mut Store, names: &dyn Fn(&mut NameVisitor<'_>), usn| {
        store.save_index(
            &index,
            &[VolumeImage {
                checkpoint: checkpoint("c:", usn),
                names,
            }],
            &[],
        )
    };

    let backwards = names_of(&[(12, 5, "c"), (11, 5, "b")]);
    let error = save(&mut store, &backwards, 1).unwrap_err();
    assert!(format!("{error:#}").contains("increasing"), "{error:#}");
    assert!(store.checkpoints().unwrap().is_empty());
    assert!(saved_names(&store, "c:").is_empty());

    save(&mut store, &good, 2).unwrap();
    let split = names_of(&[(10, 5, "a"), (11, 10, "b"), (10, 5, "a")]);
    for bad in [&backwards, &split] {
        let error = save(&mut store, bad, 3).unwrap_err();
        assert!(format!("{error:#}").contains("increasing"), "{error:#}");
        assert_eq!(store.checkpoints().unwrap(), vec![checkpoint("c:", 2)]);
        assert_eq!(
            saved_names(&store, "c:"),
            expected_names(&[(10, 5, "a"), (11, 10, "b")])
        );
    }
}

#[test]
fn names_with_the_top_bit_set_are_ordered_as_signed_integers() {
    let index = SearchIndex::default();
    let high = 0xFFFE_0000_0000_0010u64;
    let image = |visit: &mut NameVisitor<'_>| {
        visit(high, 5, "h", true);
        visit(10, 5, "a", true);
    };
    let mut store = Store::in_memory().unwrap();
    for usn in [1, 2] {
        store
            .save_index(
                &index,
                &[VolumeImage {
                    checkpoint: checkpoint("c:", usn),
                    names: &image,
                }],
                &[],
            )
            .unwrap();
    }
    assert_eq!(saved_names(&store, "c:").len(), 2);
}

#[test]
fn a_forgotten_volume_leaves_nothing_but_the_other_volumes() {
    let index = folded(vec![
        entry("C:/a.txt", "a.txt", Some(1), false, 0),
        entry("D:/w", "w", None, true, 0),
        entry("D:/w/b.txt", "b.txt", Some(1), false, 0),
    ]);
    let names = names_of(&[(10, 5, "a")]);
    let mut store = Store::in_memory().unwrap().with_rule(PathRule::Folded);
    store
        .save_index_with_recovery(
            &index,
            &[
                VolumeImage {
                    checkpoint: checkpoint("c:", 1),
                    names: &names,
                },
                VolumeImage {
                    checkpoint: checkpoint("d:", 1),
                    names: &names,
                },
            ],
            &[("units", "both")],
            &[
                Condition::warning(condition::code::SCAN_ACCESS_DENIED, "denied")
                    .with_path("D:/w/locked"),
            ],
        )
        .unwrap();

    store
        .forget_volume("d:", &["D:\\".to_owned()], &[("units", "c only")])
        .unwrap();
    let paths: Vec<String> = store
        .load_entries()
        .unwrap()
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    assert_eq!(paths, ["C:/a.txt"]);
    assert!(store.recovery().unwrap().is_empty());
    assert_eq!(store.checkpoints().unwrap(), vec![checkpoint("c:", 1)]);
    assert!(saved_names(&store, "d:").is_empty());
    assert_eq!(saved_names(&store, "c:").len(), 1);
    assert_eq!(store.meta("units").unwrap().as_deref(), Some("c only"));
}

#[test]
fn a_kept_volume_is_left_as_stored_by_a_whole_save() {
    let denied = |path: &str| {
        Condition::warning(condition::code::SCAN_ACCESS_DENIED, "denied").with_path(path)
    };
    let names = names_of(&[(10, 5, "a")]);
    let paths = |store: &Store| -> Vec<String> {
        let mut paths: Vec<String> = store
            .load_entries()
            .unwrap()
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        paths.sort();
        paths
    };
    for doomed_limit in [MAX_DOOMED_KEYS, 0] {
        let mut store = Store::in_memory().unwrap().with_rule(PathRule::Folded);
        store
            .save_index_with_recovery(
                &folded(vec![
                    entry("C:/a.txt", "a.txt", Some(1), false, 0),
                    entry("C:/gone.txt", "gone.txt", Some(1), false, 0),
                    entry("E:/old.txt", "old.txt", Some(1), false, 0),
                    entry("E:/mnt/stale.txt", "stale.txt", Some(1), false, 0),
                ]),
                &[
                    VolumeImage {
                        checkpoint: checkpoint("c:", 1),
                        names: &names,
                    },
                    VolumeImage {
                        checkpoint: checkpoint("e:", 7),
                        names: &names,
                    },
                ],
                &[],
                &[denied("C:/locked"), denied("E:/locked")],
            )
            .unwrap();

        let index = folded(vec![
            entry("C:/a.txt", "a.txt", Some(2), false, 0),
            entry("C:/b.txt", "b.txt", Some(1), false, 0),
            entry("E:/new.txt", "new.txt", Some(1), false, 0),
            entry("E:/mnt/fresh.txt", "fresh.txt", Some(1), false, 0),
        ]);
        store
            .save_index_limited(
                &index,
                &[
                    VolumeImage {
                        checkpoint: checkpoint("c:", 2),
                        names: &names,
                    },
                    VolumeImage {
                        checkpoint: checkpoint("e:", 8),
                        names: &names_of(&[]),
                    },
                ],
                &[],
                &[denied("C:/other"), denied("E:/other")],
                &Kept {
                    roots: &["E:\\".to_owned()],
                    inside: &["E:\\mnt".to_owned()],
                    volumes: &["e:".to_owned()],
                    ..Kept::default()
                },
                &LeftOut::default(),
                doomed_limit,
            )
            .unwrap();

        assert_eq!(
            paths(&store),
            ["C:/a.txt", "C:/b.txt", "E:/mnt/fresh.txt", "E:/old.txt"],
            "limit {doomed_limit}"
        );
        let size = |path: &str| {
            store
                .load_entries()
                .unwrap()
                .into_iter()
                .find(|entry| entry.path == path)
                .and_then(|entry| entry.size)
        };
        assert_eq!(size("C:/a.txt"), Some(2));
        let recovery: Vec<String> = store
            .recovery()
            .unwrap()
            .into_iter()
            .map(|condition| condition.path.unwrap())
            .collect();
        assert_eq!(recovery, ["C:/other", "E:/locked"]);
        assert_eq!(
            store.checkpoints().unwrap(),
            vec![checkpoint("c:", 2), checkpoint("e:", 7)]
        );
        assert_eq!(saved_names(&store, "e:").len(), 1);
    }
}

#[test]
fn a_save_with_kept_roots_reads_and_writes_only_what_is_not_kept() {
    for doomed_limit in [MAX_DOOMED_KEYS, 0] {
        let mut store = Store::in_memory().unwrap().with_rule(PathRule::Folded);
        store
            .save_index(
                &folded(vec![
                    entry("C:/work/a.txt", "a.txt", Some(1), false, 0),
                    entry("C:/work/sub/b.txt", "b.txt", Some(1), false, 0),
                    entry("C:/work-old/x.txt", "x.txt", Some(1), false, 0),
                    entry("C:/work.txt", "work.txt", Some(1), false, 0),
                    entry("D:/d.txt", "d.txt", Some(1), false, 0),
                ]),
                &[],
                &[],
            )
            .unwrap();
        store
            .connection
            .execute(
                "INSERT INTO entries VALUES ('c:/work/unreadable.txt', 'C:/work/unreadable.txt',
                 'unreadable.txt', 'not a size', 0, 0, 0, 0)",
                [],
            )
            .unwrap();

        let index = folded(vec![
            entry("D:/d.txt", "d.txt", Some(2), false, 0),
            entry("D:/e.txt", "e.txt", Some(1), false, 0),
        ]);
        store
            .save_index_limited(
                &index,
                &[],
                &[],
                &[],
                &Kept {
                    roots: &["C:\\work".to_owned()],
                    ..Kept::default()
                },
                &LeftOut::default(),
                doomed_limit,
            )
            .unwrap();

        let keys: Vec<String> = {
            let mut statement = store
                .connection
                .prepare("SELECT key FROM entries ORDER BY key")
                .unwrap();
            let rows = statement.query_map([], |row| row.get(0)).unwrap();
            rows.collect::<rusqlite::Result<_>>().unwrap()
        };
        assert_eq!(
            keys,
            [
                "c:/work/a.txt",
                "c:/work/sub/b.txt",
                "c:/work/unreadable.txt",
                "d:/d.txt",
                "d:/e.txt"
            ],
            "limit {doomed_limit}"
        );
        // The hints follow the rows the save changed: the row written behind the store's back was never counted.
        assert_eq!(store.meta(ENTRY_COUNT).unwrap().as_deref(), Some("4"));
        let name_bytes = ["a.txt", "b.txt", "d.txt", "e.txt"]
            .iter()
            .map(|name| name.len())
            .sum::<usize>();
        assert_eq!(
            store.meta(NAME_BYTES).unwrap(),
            Some(name_bytes.to_string())
        );
    }
}

#[test]
fn stored_hints_out_of_range_give_way_to_what_the_save_counted() {
    for (entries, name_bytes) in [(usize::MAX, usize::MAX), (0, 0)] {
        let mut store = Store::in_memory().unwrap().with_rule(PathRule::Folded);
        store
            .save_index(
                &folded(vec![
                    entry("C:/a.txt", "a.txt", Some(1), false, 0),
                    entry("D:/old.txt", "old.txt", Some(1), false, 0),
                ]),
                &[],
                &[],
            )
            .unwrap();
        store.set_meta(ENTRY_COUNT, &entries.to_string()).unwrap();
        store.set_meta(NAME_BYTES, &name_bytes.to_string()).unwrap();
        store
            .save_index_keeping(
                &folded(vec![entry("D:/d.txt", "d.txt", Some(1), false, 0)]),
                &[],
                &[],
                &[],
                &Kept {
                    roots: &["C:\\".to_owned()],
                    ..Kept::default()
                },
                &LeftOut::default(),
            )
            .unwrap();
        let expected_entries = match entries {
            0 => 1,
            _ => usize::MAX,
        };
        assert_eq!(
            store.meta(ENTRY_COUNT).unwrap(),
            Some(expected_entries.to_string())
        );
        assert!(store.meta(NAME_BYTES).unwrap().is_some());
    }
}

#[test]
fn a_kept_volume_must_be_stored_as_expected_or_nothing_is_written() {
    let names = names_of(&[(10, 5, "a")]);
    let mut store = Store::in_memory().unwrap().with_rule(PathRule::Folded);
    store
        .save_index(
            &folded(vec![
                entry("C:/a.txt", "a.txt", Some(1), false, 0),
                entry("E:/e.txt", "e.txt", Some(1), false, 0),
            ]),
            &[VolumeImage {
                checkpoint: checkpoint("c:", 3),
                names: &names,
            }],
            &[],
        )
        .unwrap();
    let before = stored_entries(&store);
    let index = folded(vec![entry("E:/f.txt", "f.txt", Some(1), false, 0)]);
    let save = |store: &mut Store, expected: &[Checkpoint], absent: &[String]| {
        store.save_index_keeping(
            &index,
            &[],
            &[],
            &[],
            &Kept {
                roots: &["C:\\".to_owned()],
                volumes: &["c:".to_owned()],
                checkpoints: expected,
                absent,
                ..Kept::default()
            },
            &LeftOut {
                roots: &["E:\\".to_owned()],
            },
        )
    };
    let mut renamed = checkpoint("c:", 3);
    renamed.renames.clear();
    for (expected, absent) in [
        (vec![checkpoint("c:", 4)], vec![]),
        (vec![renamed], vec![]),
        (vec![checkpoint("d:", 3)], vec![]),
        (vec![checkpoint("c:", 3)], vec!["c:".to_owned()]),
    ] {
        let refused = save(&mut store, &expected, &absent).unwrap_err();
        assert!(not_as_kept(&refused), "{refused:#}");
        assert_eq!(stored_entries(&store), before);
    }
    save(&mut store, &[checkpoint("c:", 3)], &["e:".to_owned()]).unwrap();
    assert_eq!(stored_paths(&store), ["C:/a.txt"]);
    assert_eq!(store.checkpoints().unwrap(), [checkpoint("c:", 3)]);
    assert_eq!(saved_names(&store, "c:").len(), 1);
}

fn denied(path: &str) -> Condition {
    Condition::warning(condition::code::SCAN_ACCESS_DENIED, "denied").with_path(path)
}

fn stored_paths(store: &Store) -> Vec<String> {
    stored_entries(store)
        .into_iter()
        .map(|entry| entry.path)
        .collect()
}

fn recovery_paths(store: &Store) -> Vec<String> {
    store
        .recovery()
        .unwrap()
        .into_iter()
        .map(|condition| condition.path.unwrap())
        .collect()
}

#[test]
fn nothing_is_stored_under_a_left_out_root() {
    let mut store = Store::in_memory().unwrap().with_rule(PathRule::Folded);
    store
        .save_index_with_recovery(
            &folded(vec![
                entry("C:/a.txt", "a.txt", Some(1), false, 0),
                entry("E:/one.txt", "one.txt", Some(1), false, 0),
                entry("E:/two.txt", "two.txt", Some(1), false, 0),
            ]),
            &[],
            &[],
            &[denied("C:/locked"), denied("E:/locked")],
        )
        .unwrap();

    let index = folded(vec![
        entry("C:/a.txt", "a.txt", Some(1), false, 0),
        entry("C:/bb.txt", "bb.txt", Some(1), false, 0),
        entry("E:/one.txt", "one.txt", Some(1), false, 0),
        entry("E:/three.txt", "three.txt", Some(1), false, 0),
    ]);
    let left_out = ["e:/".to_owned()];
    store
        .save_index_keeping(
            &index,
            &[],
            &[],
            &[denied("C:/locked"), denied("E:/locked"), denied("E:/new")],
            &Kept::default(),
            &LeftOut { roots: &left_out },
        )
        .unwrap();

    assert_eq!(stored_paths(&store), ["C:/a.txt", "C:/bb.txt"]);
    assert_eq!(recovery_paths(&store), ["C:/locked"]);
    assert_eq!(store.meta(ENTRY_COUNT).unwrap().as_deref(), Some("2"));
    assert_eq!(store.meta(NAME_BYTES).unwrap().as_deref(), Some("11"));
    assert_eq!(store.load_index().unwrap().len(), 2);

    let before = rows_changed(&store);
    store
        .save_index_keeping(
            &index,
            &[],
            &[],
            &[denied("C:/locked")],
            &Kept::default(),
            &LeftOut { roots: &left_out },
        )
        .unwrap();
    assert_eq!(rows_changed(&store) - before, 2, "recovery rewritten only");
}

#[test]
fn rows_left_out_are_deleted_without_rewriting_the_rest() {
    let stored: Vec<Entry> = (0..20)
        .map(|n| entry(&format!("C:/f{n}"), &format!("f{n}"), Some(1), false, 0))
        .chain((0..30).map(|n| entry(&format!("E:/w{n}"), &format!("w{n}"), Some(1), false, 0)))
        .collect();
    let mut store = Store::in_memory().unwrap().with_rule(PathRule::Folded);
    store.save_index(&folded(stored.clone()), &[], &[]).unwrap();

    let before = rows_changed(&store);
    store
        .save_index_limited(
            &folded(stored),
            &[],
            &[],
            &[],
            &Kept::default(),
            &LeftOut {
                roots: &["E:\\".to_owned()],
            },
            0,
        )
        .unwrap();
    assert_eq!(rows_changed(&store) - before, 30 + 2);
    assert_eq!(stored_paths(&store).len(), 20);
    assert!(stored_paths(&store)
        .iter()
        .all(|path| path.starts_with("C:")));
}

#[test]
fn a_path_both_kept_and_left_out_is_refused_and_changes_nothing() {
    let names = names_of(&[(10, 5, "a.txt")]);
    let mut store = Store::in_memory().unwrap().with_rule(PathRule::Folded);
    store
        .save_index_with_recovery(
            &folded(vec![
                entry("E:/Pending/a.txt", "a.txt", Some(1), false, 0),
                entry("D:/d.txt", "d.txt", Some(1), false, 0),
            ]),
            &[VolumeImage {
                checkpoint: checkpoint("e:", 7),
                names: &names,
            }],
            &[],
            &[denied("E:/Pending/locked")],
        )
        .unwrap();
    let kept = Kept {
        roots: &["E:\\Pending".to_owned()],
        inside: &[],
        volumes: &["e:".to_owned()],
        ..Kept::default()
    };
    for left_out in ["e:/", "E:\\PENDING\\", "e:/pending/deeper"] {
        let refused = store.save_index_keeping(
            &SearchIndex::with_rule(PathRule::Folded),
            &[],
            &[],
            &[],
            &kept,
            &LeftOut {
                roots: &[left_out.to_owned()],
            },
        );
        assert!(refused.is_err(), "{left_out}");
        assert_eq!(stored_paths(&store), ["D:/d.txt", "E:/Pending/a.txt"]);
        assert_eq!(recovery_paths(&store), ["E:/Pending/locked"]);
        assert_eq!(store.checkpoints().unwrap(), vec![checkpoint("e:", 7)]);
    }

    store
        .save_index_keeping(
            &SearchIndex::with_rule(PathRule::Folded),
            &[],
            &[],
            &[],
            &kept,
            &LeftOut {
                roots: &["D:\\".to_owned(), "E:\\Pendingx".to_owned()],
            },
        )
        .unwrap();
    assert_eq!(stored_paths(&store), ["E:/Pending/a.txt"]);
    assert_eq!(recovery_paths(&store), ["E:/Pending/locked"]);
    assert_eq!(store.checkpoints().unwrap(), vec![checkpoint("e:", 7)]);
}

#[test]
fn a_root_left_out_inside_a_kept_volume_is_not_kept_with_it() {
    let names = names_of(&[(10, 5, "a.txt"), (11, 5, "mnt")]);
    let mut store = Store::in_memory().unwrap().with_rule(PathRule::Folded);
    store
        .save_index(
            &folded(vec![
                entry("E:/a.txt", "a.txt", Some(1), false, 0),
                entry("E:/mnt/before.txt", "before.txt", Some(1), false, 0),
            ]),
            &[VolumeImage {
                checkpoint: checkpoint("e:", 7),
                names: &names,
            }],
            &[],
        )
        .unwrap();
    let index = folded(vec![
        entry("E:/a.txt", "a.txt", Some(2), false, 0),
        entry("E:/mnt/linked.txt", "linked.txt", Some(1), false, 0),
        entry("D:/d.txt", "d.txt", Some(1), false, 0),
    ]);
    let link = ["E:\\mnt".to_owned()];
    let save = |store: &mut Store, inside: &[String]| {
        store.save_index_keeping(
            &index,
            &[],
            &[],
            &[],
            &Kept {
                roots: &["E:\\".to_owned()],
                inside,
                volumes: &["e:".to_owned()],
                ..Kept::default()
            },
            &LeftOut { roots: &link },
        )
    };
    let before = stored_entries(&store);
    assert!(save(&mut store, &[]).is_err());
    assert_eq!(stored_entries(&store), before);

    save(&mut store, &link).unwrap();
    let sizes: Vec<(String, Option<u64>)> = stored_entries(&store)
        .into_iter()
        .map(|entry| (entry.path, entry.size))
        .collect();
    assert_eq!(
        sizes,
        [
            ("D:/d.txt".to_owned(), Some(1)),
            ("E:/a.txt".to_owned(), Some(1))
        ]
    );
    assert_eq!(store.checkpoints().unwrap(), [checkpoint("e:", 7)]);
    assert_eq!(saved_names(&store, "e:").len(), 2);
}

#[test]
fn recovery_paths_are_saved_with_the_index_and_follow_its_changes() {
    let denied = |path: &str| {
        Condition::warning(
            condition::code::SCAN_ACCESS_DENIED,
            format!("cannot scan {path}: Access is denied"),
        )
        .with_path(path)
    };
    let mut store = Store::in_memory().unwrap().with_rule(PathRule::Folded);
    let index = folded(vec![entry("C:/w", "w", None, true, 0)]);
    store
        .save_index_with_recovery(
            &index,
            &[],
            &[],
            &[
                denied("C:/w/private"),
                denied("C:/w/b/locked"),
                denied("C:/w/c"),
                Condition::warning(condition::code::SCAN_FAILED, "scan failed"),
            ],
        )
        .unwrap();
    let paths = |store: &Store| -> Vec<String> {
        store
            .recovery()
            .unwrap()
            .into_iter()
            .map(|condition| condition.path.unwrap())
            .collect()
    };
    assert_eq!(paths(&store), ["C:/w/b/locked", "C:/w/c", "C:/w/private"]);
    assert_eq!(store.recovery().unwrap()[2], denied("C:/w/private"));

    store
        .apply_checkpointed_with_recovery(
            &[entry("C:/W/Private", "Private", None, true, 0)],
            &["C:/w/b".to_owned()],
            &[],
            &[],
            &Recovery {
                add: &[denied("C:/w/d"), denied("C:/W/C"), denied("C:/w/e.txt")],
                rescanned: &[],
            },
        )
        .unwrap();
    assert_eq!(
        paths(&store),
        ["C:/W/C", "C:/w/d", "C:/w/e.txt", "C:/w/private"]
    );

    store
        .apply_checkpointed_with_recovery(
            &[entry("C:/w/E.txt", "E.txt", Some(1), false, 0)],
            &[],
            &[],
            &[],
            &Recovery {
                add: &[],
                rescanned: &["C:/W/private".to_owned(), "C:/w/c".to_owned()],
            },
        )
        .unwrap();
    assert_eq!(paths(&store), ["C:/w/d"]);

    store.save_index(&index, &[], &[]).unwrap();
    assert!(store.recovery().unwrap().is_empty());
}

#[test]
fn save_index_removes_notes_that_are_no_longer_given() {
    let index = SearchIndex::default();
    let mut store = Store::in_memory().unwrap();
    store
        .save_index(&index, &[], &[("a", "1"), ("b", "2")])
        .unwrap();
    let before = rows_changed(&store);
    store
        .save_index(&index, &[], &[("a", "1"), ("c", "3")])
        .unwrap();
    assert_eq!(rows_changed(&store) - before, 2);
    assert_eq!(store.meta("a").unwrap().as_deref(), Some("1"));
    assert_eq!(store.meta("b").unwrap(), None);
    assert_eq!(store.meta("c").unwrap().as_deref(), Some("3"));
}

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn random_index(rng: &mut XorShift) -> SearchIndex {
    let mut index = SearchIndex::default();
    for number in 0..600usize {
        if rng.next().is_multiple_of(2) {
            continue;
        }
        let mut record = file(number, rng.next() % 3);
        if rng.next().is_multiple_of(6) {
            record.path = record.path.to_uppercase();
            record.name = record.name.to_uppercase();
        }
        index.insert(record);
    }
    index
}

#[test]
fn save_index_equals_the_index_after_random_changes() {
    for seed in 1..=5u64 {
        let mut rng = XorShift(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut store = Store::in_memory().unwrap();
        for _ in 0..4 {
            let index = random_index(&mut rng);
            store.save_index(&index, &[], &[]).unwrap();
            assert_eq!(stored_entries(&store), live_entries(&index), "seed {seed}");
            assert_eq!(store.load_index().unwrap().len(), index.len());
        }
    }
}

#[test]
fn too_many_stale_keys_fall_back_to_rewriting_the_table() {
    let first = SearchIndex::new((0..20).map(|n| file(n, 1)).collect());
    let mut second = SearchIndex::new((0..20).map(|n| file(n, 1)).collect());
    for number in 0..3 {
        second.delete_subtree(&file(number, 1).path);
    }
    second.insert(file(5, 2));

    let mut store = Store::in_memory().unwrap();
    store.save_index(&first, &[], &[]).unwrap();
    let before = rows_changed(&store);
    store
        .save_index_limited(
            &second,
            &[],
            &[],
            &[],
            &Kept::default(),
            &LeftOut::default(),
            2,
        )
        .unwrap();
    assert!(rows_changed(&store) - before >= 20 + 17);
    assert_eq!(stored_entries(&store), live_entries(&second));

    let mut store = Store::in_memory().unwrap();
    store.save_index(&first, &[], &[]).unwrap();
    let before = rows_changed(&store);
    store
        .save_index_limited(
            &second,
            &[],
            &[],
            &[],
            &Kept::default(),
            &LeftOut::default(),
            3,
        )
        .unwrap();
    assert!(rows_changed(&store) - before <= 3 + 1 + 2);
    assert_eq!(stored_entries(&store), live_entries(&second));
}

#[test]
fn a_rescan_settles_only_the_denied_paths_spelled_as_its_root_under_the_exact_rule() {
    let mut store = Store::in_memory().unwrap().with_rule(PathRule::Exact);
    store
        .save_index_with_recovery(
            &exact(&["/r/a.txt"]),
            &[],
            &[],
            &[
                denied("/r/Case"),
                denied("/r/Case/in"),
                denied("/r/case/in"),
            ],
        )
        .unwrap();
    store
        .apply_checkpointed_with_recovery(
            &[],
            &[],
            &[],
            &[],
            &Recovery {
                add: &[],
                rescanned: &["/r/case".to_owned()],
            },
        )
        .unwrap();
    assert_eq!(recovery_paths(&store), ["/r/Case", "/r/Case/in"]);
}

#[test]
fn a_kept_or_left_out_root_does_not_cover_its_namesake_under_the_exact_rule() {
    for doomed_limit in [MAX_DOOMED_KEYS, 0] {
        let mut store = Store::in_memory().unwrap().with_rule(PathRule::Exact);
        store
            .save_index(&exact(&["/Kept/old", "/kept/old"]), &[], &[])
            .unwrap();
        store
            .save_index_limited(
                &exact(&["/Kept/new", "/kept/new", "/Out/a", "/out/a"]),
                &[],
                &[],
                &[denied("/Out"), denied("/out")],
                &Kept {
                    roots: &["/Kept".to_owned()],
                    ..Kept::default()
                },
                &LeftOut {
                    roots: &["/Out".to_owned()],
                },
                doomed_limit,
            )
            .unwrap();
        assert_eq!(stored_paths(&store), ["/Kept/old", "/kept/new", "/out/a"]);
        assert_eq!(recovery_paths(&store), ["/out"]);
    }
}

#[test]
fn an_index_of_the_other_rule_is_refused_and_changes_nothing() {
    let mut store = Store::in_memory().unwrap().with_rule(PathRule::Folded);
    let stored = entry("/r/a.txt", "a.txt", Some(1), false, 0);
    store
        .save_index(&folded(vec![stored.clone()]), &[], &[])
        .unwrap();
    let other = exact(&["/r/Case/b.txt", "/r/case/b.txt"]);
    assert!(store.save_index(&other, &[], &[]).is_err());
    assert_eq!(stored_entries(&store), [stored]);
}
