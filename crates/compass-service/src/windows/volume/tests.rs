use super::*;
use crate::windows::state::new_index_cell;
use compass_windows::NtfsRecord;
use std::sync::Arc;

fn record(id: u64, parent: u64, name: &str, attributes: u32) -> NtfsRecord {
    NtfsRecord {
        file_reference_number: id,
        parent_file_reference_number: parent,
        name: name.into(),
        name_is_unicode: true,
        attributes,
    }
}

/// The tree a snapshot makes, the name-only entries indexed for it and
/// the number of non-Unicode names skipped.
fn from_snapshot(snapshot: VolumeSnapshot) -> (VolumeTree, Vec<Entry>, usize) {
    let (root, root_id) = (
        snapshot.volume_root.clone(),
        snapshot.root_file_reference_number,
    );
    let mut index = SearchIndex::default();
    let (_, skipped) = index_snapshot(&mut index, snapshot, |_| true, true);
    let entries = index.active_entries().collect();
    let tree = VolumeTree::in_index(new_index_cell(index), root, root_id);
    (tree, entries, skipped)
}

#[test]
fn volume_tree_derives_paths_and_rejects_orphans_and_cycles() {
    let snapshot = VolumeSnapshot {
        volume_root: PathBuf::from("C:\\"),
        root_file_reference_number: 5,
        records: vec![
            record(10, 5, "docs", attribute::DIRECTORY),
            record(11, 10, "a.txt", attribute::ARCHIVE),
            record(12, 99, "orphan.txt", 0),
            record(20, 21, "loop-a", attribute::DIRECTORY),
            record(21, 20, "loop-b", attribute::DIRECTORY),
        ],
    };
    let (mut tree, mut entries, skipped) = from_snapshot(snapshot);
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    let paths: Vec<_> = entries.iter().map(|entry| entry.path.as_str()).collect();
    assert_eq!(paths, vec!["C:\\docs", "C:\\docs\\a.txt"]);
    assert_eq!(skipped, 0);
    assert!(entries[0].is_dir && !entries[1].is_dir);
    assert!(tree.known_path(20).is_none() && tree.known_path(21).is_none());
    assert!(matches!(tree.path_of(12), Err(Unresolved::Missing(99))));

    // Renaming a directory is one update; descendants follow automatically.
    tree.insert(10, 5, "papers", true);
    assert_eq!(
        tree.path_of(11).ok(),
        Some(PathBuf::from("C:\\papers\\a.txt"))
    );
}

#[test]
fn links_can_be_added_removed_and_promoted() {
    let mut tree = VolumeTree::new(PathBuf::from("C:\\"), 5);
    tree.insert(10, 5, "one", true);
    tree.insert(11, 5, "two", true);
    assert!(tree.add_link(30, Link::new(10, "a.txt", true)));
    assert!(!tree.add_link(30, Link::new(10, "a.txt", true)));
    assert!(tree.add_link(30, Link::new(11, "b.txt", true)));
    assert_eq!(tree.links(30).len(), 2);
    assert!(tree.has_link(30, 11, "b.txt") && !tree.has_link(30, 11, "a.txt"));
    // Removing the first name promotes the other one.
    assert!(tree.remove_link(30, 10, "a.txt"));
    assert_eq!(tree.known_path(30), Some(PathBuf::from("C:\\two\\b.txt")));
    assert!(!tree.remove_link(30, 10, "a.txt"));
    // The node goes with its last name.
    assert!(tree.remove_link(30, 11, "b.txt"));
    assert!(!tree.contains(30));
    // `insert` leaves exactly one name.
    tree.add_link(31, Link::new(10, "x", true));
    tree.add_link(31, Link::new(11, "y", true));
    tree.insert(31, 10, "z", true);
    assert_eq!(tree.links(31), vec![Link::new(10, "z", true)]);
}

#[test]
fn linked_names_are_adopted_only_for_known_files() {
    let mut tree = VolumeTree::new(PathBuf::from("C:\\"), 5);
    tree.insert(10, 5, "one", true);
    tree.insert(11, 5, "two", true);
    tree.add_link(30, Link::new(10, "a.txt", true));
    tree.add_link(31, Link::new(10, "c.txt", true));
    tree.add_link(31, Link::new(11, "d.txt", true));
    let linked = [
        // Known under its first name: gains the second.
        record(30, 10, "a.txt", attribute::ARCHIVE),
        record(30, 11, "b.txt", attribute::ARCHIVE),
        // Already known under both.
        record(31, 10, "c.txt", attribute::ARCHIVE),
        record(31, 11, "d.txt", attribute::ARCHIVE),
        // Unknown to the tree (one of NTFS's own files, say).
        record(40, 10, "e.txt", attribute::ARCHIVE),
        record(40, 11, "f.txt", attribute::ARCHIVE),
    ];
    assert_eq!(tree.adopt_links(&linked), vec![30]);
    assert!(tree.has_link(30, 11, "b.txt") && tree.links(30).len() == 2);
    assert_eq!(tree.links(31).len(), 2);
    assert!(!tree.contains(40));
}

#[test]
fn names_found_on_disk_are_noted_and_second_names_reported() {
    let mut tree = VolumeTree::new(PathBuf::from("C:\\"), 5);
    tree.insert(10, 5, "one", true);
    tree.insert(11, 5, "two", true);
    tree.add_link(30, Link::new(10, "a.dll", true));
    // The name the enumeration gave: nothing new.
    assert!(!tree.note_name(30, 10, "a.dll"));
    assert!(!tree.has_several_names(30));
    // A second name is a hard link, reported once.
    assert!(tree.note_name(30, 11, "a.dll"));
    assert!(!tree.note_name(30, 11, "a.dll"));
    assert!(tree.has_several_names(30));
    assert_eq!(tree.links(30).len(), 2);
    // A file the enumeration did not have gets its first name.
    assert!(!tree.note_name(31, 10, "new.txt"));
    assert_eq!(tree.known_path(31), Some(PathBuf::from("C:\\one\\new.txt")));
    assert!(tree.note_name(31, 11, "new-too.txt"));
}

#[test]
fn walked_entries_are_indexed_and_named_in_one_step() {
    let entry = |path: &str, is_dir: bool| Entry {
        path: path.into(),
        name: path.rsplit('\\').next().unwrap().into(),
        size: Some(1),
        created: None,
        modified: None,
        is_dir,
        attributes: 0,
    };
    let file = |id, parent| Some(FileRef { id, parent });
    let mut tree = VolumeTree::new(PathBuf::from("C:\\"), 5);
    assert!(!tree.index_walked(entry("C:\\one", true), file(10, 5)));
    assert!(!tree.index_walked(entry("C:\\one\\a.txt", false), file(30, 10)));
    assert!(
        tree.index_walked(entry("C:\\one\\b.txt", false), file(30, 10)),
        "a second name"
    );
    assert!(!tree.index_walked(entry("C:\\one\\no-id.txt", false), None));
    assert_eq!(
        tree.links(30),
        vec![Link::new(10, "a.txt", true), Link::new(10, "b.txt", true)]
    );
    assert_eq!(tree.known_path(10), Some(PathBuf::from("C:\\one")));
    assert_eq!(read_index(&tree.index).len(), 4);

    // A moved directory takes its records along; they can be dropped
    // without forgetting the files.
    tree.insert(11, 5, "two", true);
    tree.insert(10, 11, "one", true);
    assert!(read_index(&tree.index).contains_path("C:\\two\\one\\a.txt"));
    tree.clear_records(10);
    assert_eq!(read_index(&tree.index).len(), 0);
    assert_eq!(
        tree.known_path(30),
        Some(PathBuf::from("C:\\two\\one\\a.txt"))
    );
}

#[test]
fn changes_are_tracked_once_asked_for_and_a_tree_restores_from_its_names() {
    let mut tree = VolumeTree::new(PathBuf::from("C:\\"), 5);
    tree.insert(10, 5, "one", true);
    tree.insert(11, 5, "two", true);
    tree.add_link(30, Link::new(10, "a.txt", true));
    tree.add_link(30, Link::new(11, "b.txt", true));
    tree.add_link(31, Link::new(10, "\u{FFFD}.bin", false));
    // Built by a scan: saved whole, so nothing is tracked yet.
    assert!(!tree.has_changes() && tree.take_changes().is_empty());

    let restore = |tree: &VolumeTree| {
        let mut names: Vec<(u64, FileName)> = Vec::new();
        tree.for_each_name(&mut |id, parent, name, unicode| {
            names.push((
                id,
                FileName {
                    parent,
                    name: name.into(),
                    unicode,
                },
            ));
        });
        // Saved in ID order, which is not parents first.
        names.reverse();
        VolumeTree::restore(
            new_index_cell(SearchIndex::default()),
            PathBuf::from("C:\\"),
            tree.root_id(),
            |restore| {
                for (id, name) in names {
                    restore(id, name);
                }
                Ok::<bool, ()>(true)
            },
        )
        .unwrap()
        .unwrap()
    };
    let restored = restore(&tree);
    for id in [10, 11, 31, 99] {
        assert_eq!(restored.links(id), tree.links(id), "names of {id}");
    }
    let mut both = (restored.links(30), tree.links(30));
    both.0.sort_by(|left, right| left.name.cmp(&right.name));
    both.1.sort_by(|left, right| left.name.cmp(&right.name));
    assert_eq!(both.0, both.1);
    assert_eq!(both.0.len(), 2);
    assert_eq!(restored.known_path(11), Some(PathBuf::from("C:\\two")));
    // An interrupted load yields no tree.
    let interrupted = VolumeTree::restore(
        new_index_cell(SearchIndex::default()),
        PathBuf::from("C:\\"),
        5,
        |_| Ok::<bool, ()>(false),
    );
    assert!(interrupted.unwrap().is_none());

    tree.track_changes();
    let changed = |tree: &mut VolumeTree| {
        let mut changes = tree.take_changes();
        changes.sort_by_key(|(id, _)| *id);
        changes
            .into_iter()
            .map(|(id, names)| (id, names.len()))
            .collect::<Vec<_>>()
    };
    // Repeating what the tree already has changes nothing.
    tree.insert(10, 5, "one", true);
    assert!(!tree.add_link(30, Link::new(10, "a.txt", true)));
    assert!(!tree.remove_link(30, 10, "missing.txt"));
    assert!(!tree.has_changes());
    // A rename, a removed name, a new file and a forgotten one.
    tree.insert(10, 5, "uno", true);
    assert!(tree.remove_link(30, 11, "b.txt"));
    assert!(!tree.note_name(32, 11, "new.txt"));
    tree.remove(31);
    assert!(tree.has_changes());
    assert_eq!(changed(&mut tree), vec![(10, 1), (30, 1), (31, 0), (32, 1)]);
    // Handed over once.
    assert!(!tree.has_changes() && tree.take_changes().is_empty());
    // The first name going leaves another, which is also a change.
    tree.add_link(30, Link::new(11, "c.txt", true));
    assert!(tree.remove_link(30, 10, "a.txt"));
    assert_eq!(changed(&mut tree), vec![(30, 1)]);
    assert_eq!(
        restore(&tree).known_path(30),
        Some(PathBuf::from("C:\\two\\c.txt"))
    );
    // A name taken by another file (the two differ only in case) is a
    // change to the file that lost it.
    tree.add_link(40, Link::new(11, "C.TXT", true));
    assert_eq!(changed(&mut tree), vec![(30, 0), (40, 1)]);
}

#[test]
fn a_restored_tree_shares_the_nodes_of_the_records_already_loaded() {
    let entry = |path: &str| Entry {
        path: path.into(),
        name: path.rsplit('\\').next().unwrap().into(),
        size: Some(1),
        created: None,
        modified: None,
        is_dir: false,
        attributes: 0,
    };
    let index = new_index_cell(SearchIndex::new(vec![
        entry("C:\\one\\a.txt"),
        entry("C:\\one\\deep\\b.txt"),
    ]));
    let nodes = read_index(&index).memory_report().nodes;
    let names = [
        (31u64, 20u64, "b.txt"),
        (30, 10, "a.txt"),
        (20, 10, "deep"),
        (10, 5, "one"),
        (40, 5, "outside-the-index"),
    ];
    let mut tree = VolumeTree::restore(Arc::clone(&index), PathBuf::from("C:\\"), 5, |restore| {
        for (id, parent, name) in names {
            restore(
                id,
                FileName {
                    parent,
                    name: name.into(),
                    unicode: true,
                },
            );
        }
        Ok::<bool, ()>(true)
    })
    .unwrap()
    .unwrap();
    assert_eq!(
        tree.known_path(31),
        Some(PathBuf::from("C:\\one\\deep\\b.txt"))
    );
    // Only the file that has no record needed a node of its own.
    assert_eq!(read_index(&index).memory_report().nodes, nodes + 1);
    // The journal renames a directory: the records follow at once.
    tree.insert(10, 5, "uno", true);
    assert!(read_index(&index).contains_path("C:\\uno\\deep\\b.txt"));
    assert!(!read_index(&index).contains_path("C:\\one\\a.txt"));
}

#[test]
fn a_tree_copied_into_another_index_knows_the_same_and_tracks_the_same() {
    let entry = |path: &str| Entry {
        path: path.into(),
        name: path.rsplit('\\').next().unwrap().into(),
        size: Some(1),
        created: None,
        modified: None,
        is_dir: false,
        attributes: 0,
    };
    let records = || vec![entry("C:\\one\\a.txt"), entry("C:\\two\\b.txt")];
    let mut tree = VolumeTree::in_index(
        new_index_cell(SearchIndex::new(records())),
        PathBuf::from("C:\\"),
        5,
    );
    tree.insert(10, 5, "one", true);
    tree.insert(11, 5, "two", true);
    tree.add_link(30, Link::new(10, "a.txt", true));
    // A hard link, and a name outside what is indexed.
    tree.add_link(30, Link::new(11, "b.txt", true));
    tree.add_link(40, Link::new(10, "\u{FFFD}.bin", false));
    tree.track_changes();
    tree.insert(12, 5, "new", true);

    let index = new_index_cell(SearchIndex::new(records()));
    let nodes = read_index(&index).memory_report().nodes;
    let mut copy = tree.copy_into(Arc::clone(&index), || true).unwrap();
    for id in [10, 11, 12, 30, 40] {
        assert_eq!(copy.links(id), tree.links(id), "names of {id}");
    }
    assert_eq!(copy.known_path(30), Some(PathBuf::from("C:\\one\\a.txt")));
    // The records' nodes are the copy's: only the names without a
    // record (`new`, the non-Unicode one) needed nodes.
    assert_eq!(read_index(&index).memory_report().nodes, nodes + 2);
    // Changes not yet saved are still to be saved, and the copy goes on
    // tracking its own.
    copy.insert(10, 5, "uno", true);
    let mut changes: Vec<u64> = copy.take_changes().into_iter().map(|(id, _)| id).collect();
    changes.sort_unstable();
    assert_eq!(changes, [10, 12]);
    assert!(read_index(&index).contains_path("C:\\uno\\a.txt"));
    // The original is untouched.
    assert_eq!(tree.known_path(30), Some(PathBuf::from("C:\\one\\a.txt")));

    // A stop while the names are collected adds none of them.
    for id in 100..5_100 {
        tree.insert(id, 5, &format!("{id}"), true);
    }
    let index = new_index_cell(SearchIndex::new(records()));
    let nodes = read_index(&index).memory_report().nodes;
    let mut asked = 0;
    let stopped = tree.copy_into(Arc::clone(&index), || {
        asked += 1;
        false
    });
    assert!(stopped.is_none());
    assert_eq!(asked, 1);
    assert_eq!(read_index(&index).memory_report().nodes, nodes);
}

#[test]
fn renaming_a_node_many_times_does_not_grow_the_index_without_bound() {
    let mut tree = VolumeTree::new(PathBuf::from("C:\\"), 5);
    tree.insert(10, 5, "docs", true);
    tree.add_link(11, Link::new(10, "kept.txt", true));
    let long = "x".repeat(700);
    for round in 0..10_000u32 {
        tree.insert(12, 10, &format!("{round}{long}"), true);
        // What a batch of journal records ends with.
        write_index(&tree.index).apply_changes(Vec::new(), &[]);
    }
    // 7 MB was written; compaction bounds the names by the garbage it
    // tolerates (about as much as the live names, or 1 MiB).
    let names = read_index(&tree.index).memory_report().names;
    assert!(names <= 3 << 20, "{names} bytes");
    assert_eq!(
        tree.known_path(11),
        Some(PathBuf::from("C:\\docs\\kept.txt"))
    );
    assert_eq!(
        tree.known_path(12),
        Some(PathBuf::from(format!("C:\\docs\\9999{long}")))
    );
    tree.remove(12);
    assert!(!tree.contains(12));
}

#[test]
fn a_snapshot_reporting_several_names_keeps_them_all() {
    let snapshot = VolumeSnapshot {
        volume_root: PathBuf::from("C:\\"),
        root_file_reference_number: 5,
        records: vec![
            record(10, 5, "one", attribute::DIRECTORY),
            record(11, 5, "two", attribute::DIRECTORY),
            record(30, 10, "a.dll", 0),
            record(30, 11, "a.dll", 0),
        ],
    };
    let (tree, mut entries, _) = from_snapshot(snapshot);
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    let paths: Vec<_> = entries.iter().map(|entry| entry.path.as_str()).collect();
    assert_eq!(
        paths,
        vec!["C:\\one", "C:\\one\\a.dll", "C:\\two", "C:\\two\\a.dll"]
    );
    assert_eq!(tree.links(30).len(), 2);
}

#[test]
fn non_unicode_names_are_skipped_when_building_the_tree() {
    let mut bad = record(10, 5, "\u{FFFD}dir", attribute::DIRECTORY);
    bad.name_is_unicode = false;
    let snapshot = VolumeSnapshot {
        volume_root: PathBuf::from("C:\\"),
        root_file_reference_number: 5,
        records: vec![
            bad,
            record(11, 10, "inside.txt", 0),
            record(12, 5, "fine.txt", 0),
        ],
    };
    let (tree, entries, skipped) = from_snapshot(snapshot);
    let paths: Vec<_> = entries.iter().map(|entry| entry.path.as_str()).collect();
    assert_eq!(paths, vec!["C:\\fine.txt"]);
    assert_eq!(skipped, 1);
    assert!(matches!(tree.path_of(11), Err(Unresolved::NonUnicode)));
}
