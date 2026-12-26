use crate::index::tests::record;
use crate::{attribute, Entry, PathRule, SearchIndex};

fn file(path: &str, inode: u64, size: u64) -> Entry {
    Entry {
        inode,
        size: Some(size),
        ..record(path)
    }
}

fn read(path: &str, inode: u64, size: u64) -> Entry {
    Entry {
        linked: true,
        ..file(path, inode, size)
    }
}

fn folder(path: &str) -> Entry {
    Entry {
        is_dir: true,
        attributes: attribute::DIRECTORY,
        ..record(path)
    }
}

fn index_of(entries: Vec<Entry>) -> SearchIndex {
    let mut index = SearchIndex::with_rule(PathRule::Exact);
    index.extend(entries);
    index
}

fn outdated(index: &SearchIndex, read: &[Entry]) -> Vec<String> {
    let mut paths = index.outdated_names(read.iter());
    paths.sort();
    paths
}

#[test]
fn the_other_names_of_a_file_that_changed_are_outdated() {
    let index = index_of(vec![
        folder("/d"),
        file("/d/a", 7, 2),
        file("/d/b", 7, 2),
        file("/d/c", 8, 2),
    ]);
    assert_eq!(
        outdated(&index, &[read("/d/new", 7, 5000)]),
        ["/d/a", "/d/b"]
    );
    assert!(outdated(&index, &[read("/d/new", 7, 2)]).is_empty());
}

#[test]
fn only_a_linked_file_is_looked_for() {
    let index = index_of(vec![folder("/d"), file("/d/a", 7, 2), file("/d/c", 8, 2)]);
    let read = [
        Entry {
            modified: Some(9),
            ..folder("/d")
        },
        file("/d/c2", 8, 5000),
        read("/d/a2", 7, 5000),
    ];
    assert_eq!(outdated(&index, &read), ["/d/a"]);
}

#[test]
fn a_name_is_outdated_by_size_time_and_protection_but_not_by_being_hidden() {
    let index = index_of(vec![file("/d/a", 7, 2)]);
    let same = read("/d/.b", 7, 2);
    let changes = [
        (
            Entry {
                size: Some(3),
                ..same.clone()
            },
            true,
        ),
        (
            Entry {
                modified: Some(3),
                ..same.clone()
            },
            true,
        ),
        (
            Entry {
                attributes: attribute::READONLY,
                ..same.clone()
            },
            true,
        ),
        (
            Entry {
                attributes: attribute::HIDDEN,
                ..same.clone()
            },
            false,
        ),
    ];
    for (changed, is_outdated) in changes {
        assert_eq!(
            !outdated(&index, std::slice::from_ref(&changed)).is_empty(),
            is_outdated,
            "{changed:?}"
        );
    }
}

#[test]
fn a_path_answers_for_the_file_that_is_there_now() {
    let mut index = index_of(vec![
        file("/d/a", 7, 2),
        file("/d/b", 7, 2),
        file("/d/c", 7, 2),
    ]);
    index.apply_changes(vec![file("/d/a", 9, 2)], &["/d/b".into()]);
    assert_eq!(outdated(&index, &[read("/d/new", 7, 5000)]), ["/d/c"]);
    assert_eq!(outdated(&index, &[read("/d/new", 9, 5000)]), ["/d/a"]);
    index.insert(file("/d/b", 10, 2));
    assert_eq!(outdated(&index, &[read("/d/new", 7, 5000)]), ["/d/c"]);
}

#[test]
fn numbers_survive_compaction_and_copies() {
    let names = |n: u64| [format!("/d/{n}/a"), format!("/d/{n}/b")];
    let mut index = index_of(
        (1..=600)
            .flat_map(|n| names(n).map(|path| file(&path, n, 2)))
            .collect(),
    );
    let removed: Vec<String> = (1..=590).map(|n| format!("/d/{n}")).collect();
    index.apply_changes(Vec::new(), &removed);
    index.compact();
    let copy = index_of(index.active_entries().collect());
    for index in [&index, &copy] {
        assert_eq!(outdated(index, &[read("/d/new", 595, 5000)]), names(595));
        assert!(outdated(index, &[read("/d/new", 5, 5000)]).is_empty());
    }
}

#[test]
fn where_a_volume_knows_its_files_by_id_no_number_is_kept_or_told() {
    for rule in [PathRule::Exact, PathRule::Folded] {
        let mut index = SearchIndex::with_rule(rule);
        let volume = index.add_volume("/v", 5);
        index.insert_identified(file("/v/a", 7, 2), volume, 100);
        assert_eq!(index.record("/v/a").unwrap().inode, 0);
        assert!(index.knows_file(volume, 100));
        assert!(outdated(&index, &[read("/v/b", 7, 5000), read("/v/c", 100, 5000)]).is_empty());

        let mut copy = SearchIndex::with_rule(rule);
        copy.extend(index.active_entries());
        let volume = copy.add_volume("/v", 5);
        copy.add_name(volume, 100, 5, "a");
        assert!(copy.knows_file(volume, 5) && copy.knows_file(volume, 100));
    }
}
