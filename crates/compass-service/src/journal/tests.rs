use super::*;
use crate::scope::path_eq;
use crate::state::{read_index, write_index, State};
use crate::test_support::{name_that_is_not_unicode, rename_with_retry, TempDir};
use compass_core::{attribute, native, path_identity_key};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};

const ROOT_ID: u64 = 1;
const BOGUS_ID: u64 = 0x0000_ffff_ffff_fff0;
static NEVER_CANCELLED: AtomicBool = AtomicBool::new(false);

fn journal_at(root: &Path) -> VolumeJournal {
    VolumeJournal::new(
        root.to_path_buf(),
        UsnCursor {
            journal_id: 0,
            next_usn: 0,
        },
        VolumeTree::new(root.to_path_buf(), ROOT_ID),
    )
}

fn change(id: u64, parent: u64, name: &str, reason: u32, directory: bool) -> UsnChange {
    UsnChange {
        file_reference_number: id,
        parent_file_reference_number: parent,
        usn: 0,
        reason,
        file_attributes: if directory { attribute::DIRECTORY } else { 0 },
        name: name.into(),
        name_is_unicode: true,
    }
}

fn apply_all(journal: &mut VolumeJournal, roots: &[PathBuf], records: &[UsnChange]) -> Delta {
    apply_all_denied(journal, roots, records, &HashSet::new())
}

fn apply_all_denied(
    journal: &mut VolumeJournal,
    roots: &[PathBuf],
    records: &[UsnChange],
    denied: &HashSet<String>,
) -> Delta {
    let scope = Scope {
        roots,
        exclusions: &[],
        cancel: &NEVER_CANCELLED,
    };
    let mut unread = |_| Err(std::io::ErrorKind::NotFound.into());
    apply_buffer(journal, records, &scope, denied, &mut unread).expect("not stopped")
}

#[cfg(windows)]
fn replay_excluding(
    journal: &mut VolumeJournal,
    roots: &[PathBuf],
    exclusions: &[PathBuf],
    records: &[UsnChange],
) -> Delta {
    let scope = Scope {
        roots,
        exclusions,
        cancel: &NEVER_CANCELLED,
    };
    let reader = FileIdReader::open(&journal.volume).unwrap();
    let mut read_by_id = |id| reader.metadata(id);
    apply_buffer(journal, records, &scope, &HashSet::new(), &mut read_by_id).expect("not stopped")
}

#[cfg(windows)]
fn replay_all(journal: &mut VolumeJournal, roots: &[PathBuf], records: &[UsnChange]) -> Delta {
    replay_excluding(journal, roots, &[], records)
}

fn key(path: &Path) -> String {
    identity(path)
}

#[test]
fn a_name_that_is_not_unicode_is_replayed_like_any_other() {
    let temp = TempDir::new();
    let mut journal = journal_at(&temp.0);
    let odd = name_that_is_not_unicode();
    let text = native::text(&odd).into_owned();
    let mut replay = |records: &[UsnChange]| {
        let delta = apply_all(&mut journal, std::slice::from_ref(&temp.0), records);
        assert!(journal.unresolved.is_empty());
        let parts = delta.finish();
        assert!(parts.path_issues.is_empty(), "{:?}", parts.path_issues);
        let upserts: Vec<_> = parts.upserts.into_iter().map(|entry| entry.path).collect();
        (parts.removals, upserts)
    };
    let path = |parts: &[&str]| {
        let path = parts
            .iter()
            .fold(temp.0.clone(), |path, part| path.join(part));
        path.to_string_lossy().into_owned()
    };

    let folder = temp.0.join(&odd);
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join(&odd), "x").unwrap();
    let (_, made) = replay(&[
        change(30, ROOT_ID, &text, usn_reason::FILE_CREATE, true),
        change(31, 30, &text, usn_reason::FILE_CREATE, false),
    ]);
    assert_eq!(made, [path(&[&text]), path(&[&text, &text])]);

    std::fs::rename(folder.join(&odd), folder.join("good.txt")).unwrap();
    let (removed, made) = replay(&[
        change(31, 30, &text, usn_reason::RENAME_OLD_NAME, false),
        change(31, 30, "good.txt", usn_reason::RENAME_NEW_NAME, false),
    ]);
    assert_eq!(removed, [path(&[&text, &text])]);
    assert_eq!(made, [path(&[&text, "good.txt"])]);

    std::fs::rename(folder.join("good.txt"), folder.join(&odd)).unwrap();
    let (removed, made) = replay(&[
        change(31, 30, "good.txt", usn_reason::RENAME_OLD_NAME, false),
        change(31, 30, &text, usn_reason::RENAME_NEW_NAME, false),
    ]);
    assert_eq!(removed, [path(&[&text, "good.txt"])]);
    assert_eq!(made, [path(&[&text, &text])]);
}

#[test]
fn short_lived_and_renamed_directories_do_not_fail_replay() {
    let temp = TempDir::new();
    let root = temp.0.clone();
    std::fs::create_dir_all(root.join("final")).unwrap();
    std::fs::write(root.join("final").join("a.txt"), "a").unwrap();
    let mut journal = journal_at(&root);
    let delta = apply_all(
        &mut journal,
        std::slice::from_ref(&root),
        &[
            change(10, ROOT_ID, "tmp", usn_reason::FILE_CREATE, true),
            change(11, 10, "a.txt", usn_reason::FILE_CREATE, false),
            change(10, ROOT_ID, "tmp", usn_reason::RENAME_OLD_NAME, true),
            change(10, ROOT_ID, "final", usn_reason::RENAME_NEW_NAME, true),
            change(20, ROOT_ID, "gone", usn_reason::FILE_CREATE, true),
            change(21, 20, "x.txt", usn_reason::FILE_CREATE, false),
            change(21, 20, "x.txt", usn_reason::FILE_DELETE, false),
            change(20, ROOT_ID, "gone", usn_reason::FILE_DELETE, true),
        ],
    );
    assert!(journal.unresolved.is_empty());
    let parts = delta.finish();
    assert!(parts.path_issues.is_empty(), "{:?}", parts.path_issues);
    let upserted: Vec<String> = parts
        .upserts
        .iter()
        .map(|entry| path_identity_key(&entry.path))
        .collect();
    assert_eq!(
        upserted,
        vec![
            key(&root.join("final")),
            key(&root.join("final").join("a.txt"))
        ]
    );
    assert!(parts
        .removals
        .iter()
        .any(|path| path_eq(Path::new(path), &root.join("tmp"))));
    assert!(!journal.tree.contains(20));
    assert_eq!(
        journal.tree.known_path(11),
        Some(root.join("final").join("a.txt"))
    );
}

#[test]
fn unknown_parents_are_counted_instead_of_failing_replay() {
    let temp = TempDir::new();
    let mut journal = journal_at(&temp.0);
    let record = change(30, BOGUS_ID, "lost.txt", usn_reason::FILE_CREATE, false);
    let delta = apply_all(&mut journal, std::slice::from_ref(&temp.0), &[record]);
    assert_eq!(journal.unresolved.len(), 1);
    assert!(delta.is_empty());
}

#[test]
fn what_could_not_be_placed_is_told_with_the_volume_it_is_on() {
    let shared: SharedState = Arc::new(RwLock::new(State::new(Vec::new())));
    let mut journals = [journal_at(Path::new("C:\\")), journal_at(Path::new("E:\\"))];
    journals[1].unresolved.insert(BOGUS_ID);
    record_journal_counts(&shared, &journals);
    let status = shared.read().unwrap().status();
    let told: Vec<_> = status
        .conditions
        .iter()
        .map(|condition| (condition.code.as_str(), condition.path.as_deref()))
        .collect();
    assert_eq!(told, [(code::JOURNAL_UNPLACEABLE, Some("E:\\"))]);
}

#[test]
fn a_record_that_could_not_be_placed_is_settled_by_a_later_one() {
    let temp = TempDir::new();
    std::fs::write(temp.0.join("found.txt"), "x").unwrap();
    let mut journal = journal_at(&temp.0);
    let roots = vec![temp.0.clone()];
    let lost = |id| file(id, BOGUS_ID, "lost.txt", usn_reason::FILE_CREATE);
    apply_all(&mut journal, &roots, &[lost(60), lost(61)]);
    assert_eq!(journal.unresolved.len(), 2);
    let deleted = file(60, BOGUS_ID, "lost.txt", usn_reason::FILE_DELETE);
    apply_all(&mut journal, &roots, &[deleted]);
    assert_eq!(journal.unresolved.len(), 1);
    let parts = apply_all(
        &mut journal,
        &roots,
        &[file(61, ROOT_ID, "found.txt", usn_reason::RENAME_NEW_NAME)],
    )
    .finish();
    assert_eq!(upserted(&parts), vec![key(&temp.0.join("found.txt"))]);
    assert!(!journal.has_unresolved());
}

#[test]
fn records_outside_the_roots_are_ignored() {
    let temp = TempDir::new();
    let scope = temp.0.join("scope");
    std::fs::create_dir_all(&scope).unwrap();
    std::fs::write(temp.0.join("other.txt"), "x").unwrap();
    std::fs::write(scope.join("in.txt"), "x").unwrap();
    let mut journal = journal_at(&temp.0);
    journal.tree.insert(2, ROOT_ID, "scope", true);
    let roots = vec![scope.clone()];

    let outside = change(40, ROOT_ID, "other.txt", usn_reason::DATA_EXTEND, false);
    assert!(apply_all(&mut journal, &roots, &[outside]).is_empty());

    let inside = change(41, 2, "in.txt", usn_reason::DATA_EXTEND, false);
    let parts = apply_all(&mut journal, &roots, &[inside]).finish();
    assert_eq!(parts.upserts.len(), 1);
    assert!(path_eq(
        Path::new(&parts.upserts[0].path),
        &scope.join("in.txt")
    ));
}

fn real_temp() -> (TempDir, PathBuf) {
    let temp = TempDir::new();
    let real = std::fs::canonicalize(&temp.0).unwrap();
    let real = real.to_string_lossy();
    let real = PathBuf::from(real.strip_prefix(r"\\?\").unwrap_or(&real));
    (temp, real)
}

fn directory(id: u64, parent: u64, name: &str, reason: u32) -> UsnChange {
    change(id, parent, name, reason, true)
}

#[cfg(windows)]
fn renamed_directory_fixture() -> (TempDir, PathBuf, u64, u64) {
    use compass_windows::file_reference_number;
    let (temp, root) = real_temp();
    let parent = root.join("parent");
    std::fs::create_dir_all(parent.join("old")).unwrap();
    std::fs::write(parent.join("old").join("a.txt"), "a").unwrap();
    rename_with_retry(parent.join("old"), parent.join("new")).unwrap();
    let parent_id = file_reference_number(&parent).unwrap();
    let moved_id = file_reference_number(&parent.join("new")).unwrap();
    (temp, root, parent_id, moved_id)
}

#[cfg(windows)]
#[test]
fn a_record_about_a_denied_folder_reads_it_again_in_full() {
    use compass_windows::file_reference_number;
    let (_temp, root) = real_temp();
    let parent = root.join("parent");
    let private = parent.join("private");
    std::fs::create_dir_all(&private).unwrap();
    std::fs::write(private.join("inner.txt"), "a").unwrap();
    let parent_id = file_reference_number(&parent).unwrap();
    let private_id = file_reference_number(&private).unwrap();
    let roots = vec![root.clone()];
    let record = directory(
        private_id,
        parent_id,
        "private",
        usn_reason::SECURITY_CHANGE | usn_reason::CLOSE,
    );

    let mut journal = journal_at(&root);
    let parts = apply_all(&mut journal, &roots, std::slice::from_ref(&record)).finish();
    assert_eq!(upserted(&parts), vec![key(&private)]);
    assert!(parts.rescanned.is_empty());

    let mut journal = journal_at(&root);
    let denied = HashSet::from([key(&private)]);
    let parts = apply_all_denied(&mut journal, &roots, &[record], &denied).finish();
    assert_eq!(
        upserted(&parts),
        vec![key(&private), key(&private.join("inner.txt"))]
    );
    assert_eq!(
        parts.rescanned,
        vec![private.to_string_lossy().into_owned()]
    );
    assert!(parts.path_issues.is_empty(), "{:?}", parts.path_issues);
}

#[cfg(windows)]
#[test]
fn a_change_of_what_a_name_above_a_link_leads_to_is_noted_and_no_other() {
    const BOX: u64 = 10;
    const MNT: u64 = 11;
    let (_temp, root) = real_temp();
    let mount = root.join("box").join("mnt");
    let rebound = |known_as: &str, records: &[UsnChange]| {
        let mut journal = journal_at(&root);
        journal.tree.insert(BOX, ROOT_ID, known_as, true);
        journal.tree.insert(MNT, BOX, "mnt", true);
        let exclusions = std::slice::from_ref(&mount);
        let roots = std::slice::from_ref(&root);
        replay_excluding(&mut journal, roots, exclusions, records)
            .rebound()
            .covers(&mount)
    };
    let renamed = |from: &str, to: &str| {
        [
            directory(BOX, ROOT_ID, from, usn_reason::RENAME_OLD_NAME),
            directory(BOX, ROOT_ID, to, usn_reason::RENAME_NEW_NAME),
        ]
    };
    assert!(rebound("box", &renamed("box", "away")));
    assert!(rebound("away", &renamed("away", "box")));
    assert!(!rebound("boxer", &renamed("boxer", "away")));
    for (id, parent, name) in [(BOX, ROOT_ID, "box"), (MNT, BOX, "mnt")] {
        let told = |reason| rebound("box", &[directory(id, parent, name, reason)]);
        assert!(told(usn_reason::FILE_DELETE), "{name}");
        assert!(told(usn_reason::FILE_CREATE), "{name}");
        assert!(told(usn_reason::REPARSE_POINT_CHANGE), "{name}");
        assert!(!told(usn_reason::SECURITY_CHANGE), "{name}");
    }
}

#[cfg(windows)]
#[test]
fn a_directory_renamed_below_a_parent_the_tree_cannot_place_is_moved() {
    let (_temp, root, parent_id, moved_id) = renamed_directory_fixture();
    let mut journal = journal_at(&root);
    journal.tree.insert(moved_id, parent_id, "old", true);
    assert_eq!(journal.tree.known_path(moved_id), None);
    let roots = vec![root.clone()];
    let parts = apply_all(
        &mut journal,
        &roots,
        &[
            directory(moved_id, parent_id, "old", usn_reason::RENAME_OLD_NAME),
            directory(moved_id, parent_id, "new", usn_reason::RENAME_NEW_NAME),
            directory(
                moved_id,
                parent_id,
                "new",
                usn_reason::RENAME_NEW_NAME | usn_reason::CLOSE,
            ),
        ],
    )
    .finish();
    let parent = root.join("parent");
    assert_eq!(removed(&parts), vec![key(&parent.join("old"))]);
    assert_eq!(
        upserted(&parts),
        vec![
            key(&parent.join("new")),
            key(&parent.join("new").join("a.txt"))
        ]
    );
    assert!(journal.unresolved.is_empty());
    assert!(journal.renaming.is_empty());
    assert_eq!(
        journal.tree.known_path(moved_id).map(|path| key(&path)),
        Some(key(&parent.join("new")))
    );
}

#[cfg(windows)]
#[test]
fn a_rename_under_way_goes_with_the_position() {
    let (_temp, root, parent_id, moved_id) = renamed_directory_fixture();
    let roots = vec![root.clone()];
    let mut journal = journal_at(&root);
    journal.tree.insert(moved_id, parent_id, "old", true);
    let old = directory(moved_id, parent_id, "old", usn_reason::RENAME_OLD_NAME);
    let new = directory(moved_id, parent_id, "new", usn_reason::RENAME_NEW_NAME);
    apply_all(&mut journal, &roots, &[old]);
    assert_eq!(
        journal.take_change().checkpoint.renames,
        vec![(
            moved_id,
            FileName {
                parent: parent_id,
                name: "old".into(),
                unicode: true
            }
        )]
    );
    apply_all(&mut journal, &roots, &[new]);
    assert!(journal.take_change().checkpoint.renames.is_empty());
}

#[test]
fn a_rename_split_by_a_restart_renames_the_name_its_old_name_record_gave() {
    use crate::persistence::{Notes, Persistence};
    use compass_core::Store;

    let (temp, mut journal) = linked_fixture();
    let a = temp.0.join("one").join("a.txt");
    let b = temp.0.join("two").join("b.txt");
    let c = temp.0.join("two").join("c.txt");
    std::fs::hard_link(&a, &c).unwrap();
    let roots = vec![temp.0.clone()];
    let units = unit_notes(&journal, true);
    let notes = Notes {
        units: &units,
        full_scan_unix: Some(42),
        recovery: &[],
    };
    let mut persistence = Persistence::new(Store::in_memory().unwrap());

    let delta = apply_all(
        &mut journal,
        &roots,
        &[file(FILE, TWO, "b.txt", usn_reason::RENAME_OLD_NAME)],
    );
    assert!(delta.is_empty());
    journal.cursor = UsnCursor {
        journal_id: 9,
        next_usn: 2_000,
    };
    let index = journal.tree.index_cell();
    persistence
        .replace_all(
            &read_index(&index),
            std::slice::from_mut(&mut journal),
            &notes,
            &[],
        )
        .unwrap();

    let checkpoint = persistence.saved().unwrap().checkpoints[0].clone();
    assert_eq!(
        checkpoint.renames,
        vec![(
            FILE,
            FileName {
                parent: TWO,
                name: "b.txt".into(),
                unicode: true
            }
        )]
    );
    let tree = saved_tree(&mut persistence, &journal);
    let mut resumed = VolumeJournal::resumed(journal.volume.clone(), &checkpoint, tree);
    assert_eq!(resumed.checkpoint(), checkpoint);
    let parts = apply_all(
        &mut resumed,
        &roots,
        &[file(FILE, TWO, "c.txt", usn_reason::RENAME_NEW_NAME)],
    )
    .finish();
    assert_eq!(removed(&parts), vec![key(&b)]);
    assert_eq!(upserted(&parts), vec![key(&a), key(&c)]);
    assert!(resumed.renaming.is_empty());
}

#[cfg(windows)]
#[test]
fn a_renamed_directory_the_tree_never_knew_is_moved_by_its_rename_records() {
    let (_temp, root, parent_id, moved_id) = renamed_directory_fixture();
    let mut journal = journal_at(&root);
    let roots = vec![root.clone()];
    let parts = apply_all(
        &mut journal,
        &roots,
        &[
            directory(moved_id, parent_id, "old", usn_reason::RENAME_OLD_NAME),
            directory(moved_id, parent_id, "new", usn_reason::RENAME_NEW_NAME),
        ],
    )
    .finish();
    let parent = root.join("parent");
    assert_eq!(removed(&parts), vec![key(&parent.join("old"))]);
    assert_eq!(
        upserted(&parts),
        vec![
            key(&parent.join("new")),
            key(&parent.join("new").join("a.txt"))
        ]
    );
}

#[cfg(windows)]
#[test]
fn a_renamed_directory_of_unknown_origin_still_has_its_contents_indexed() {
    let (_temp, root, parent_id, moved_id) = renamed_directory_fixture();
    let mut journal = journal_at(&root);
    let roots = vec![root.clone()];
    let parent = root.join("parent");
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &NEVER_CANCELLED,
    };
    let mut delta = Delta::default();
    let mut buffer = Buffer::default();
    let new_name = directory(moved_id, parent_id, "new", usn_reason::RENAME_NEW_NAME);
    apply_usn_change(
        &mut journal,
        &new_name,
        &scope,
        &mut delta,
        &mut buffer,
        &HashSet::new(),
    );
    let parts = delta.finish();
    assert!(parts.removals.is_empty(), "{:?}", parts.removals);
    assert_eq!(
        upserted(&parts),
        vec![
            key(&parent.join("new")),
            key(&parent.join("new").join("a.txt"))
        ]
    );
    assert!(journal.unresolved.is_empty());

    std::fs::remove_file(parent.join("new").join("a.txt")).unwrap();
    let mut delta = Delta::default();
    let closed = directory(
        moved_id,
        parent_id,
        "new",
        usn_reason::RENAME_NEW_NAME | usn_reason::CLOSE,
    );
    apply_usn_change(
        &mut journal,
        &closed,
        &scope,
        &mut delta,
        &mut buffer,
        &HashSet::new(),
    );
    assert!(delta.is_empty(), "the directory was walked a second time");
}

#[cfg(windows)]
#[test]
fn a_rename_from_a_parent_nothing_can_place_is_counted_as_unresolved() {
    let (_temp, root, parent_id, moved_id) = renamed_directory_fixture();
    let mut journal = journal_at(&root);
    let roots = vec![root.clone()];
    let parts = apply_all(
        &mut journal,
        &roots,
        &[
            directory(moved_id, BOGUS_ID, "old", usn_reason::RENAME_OLD_NAME),
            directory(moved_id, parent_id, "new", usn_reason::RENAME_NEW_NAME),
        ],
    )
    .finish();
    assert!(parts.removals.is_empty(), "{:?}", parts.removals);
    assert_eq!(upserted(&parts).len(), 2);
    assert!(journal.has_unresolved());
    std::fs::remove_dir_all(root.join("parent").join("new")).unwrap();
    let deleted = directory(moved_id, parent_id, "new", usn_reason::FILE_DELETE);
    apply_all(&mut journal, &roots, &[deleted]);
    assert!(journal.has_unresolved());
}

#[test]
fn files_awaiting_deletion_are_dropped_without_a_warning() {
    let temp = TempDir::new();
    let holding = temp.0.join("$Extend").join("$Deleted");
    std::fs::create_dir_all(&holding).unwrap();
    std::fs::create_dir_all(temp.0.join("docs")).unwrap();
    std::fs::write(holding.join("00030000000012AB"), "x").unwrap();
    let mut journal = journal_at(&temp.0);
    journal.tree.insert(2, ROOT_ID, "docs", true);
    journal.tree.insert(3, ROOT_ID, "$Extend", true);
    journal.tree.insert(4, 3, "$Deleted", true);
    journal
        .tree
        .add_link(FILE, Link::new(2, "report.txt", true));
    let roots = vec![temp.0.clone()];
    let parts = apply_all(
        &mut journal,
        &roots,
        &[
            file(FILE, 2, "report.txt", usn_reason::RENAME_OLD_NAME),
            file(FILE, 4, "00030000000012AB", usn_reason::RENAME_NEW_NAME),
            file(FILE, 4, "00030000000012AB", usn_reason::BASIC_INFO_CHANGE),
        ],
    )
    .finish();
    assert!(parts.upserts.is_empty(), "{:?}", parts.upserts);
    assert!(parts.path_issues.is_empty(), "{:?}", parts.path_issues);
    assert!(removed(&parts).contains(&key(&temp.0.join("docs").join("report.txt"))));
}

#[test]
fn ntfs_files_under_extend_are_removed_and_never_indexed() {
    let temp = TempDir::new();
    let txf = temp.0.join("$Extend").join("$RmMetadata").join("$TxfLog");
    std::fs::create_dir_all(&txf).unwrap();
    std::fs::write(txf.join("$TxfLog.blf"), "log").unwrap();
    let mut journal = journal_at(&temp.0);
    journal.tree.insert(3, ROOT_ID, "$Extend", true);
    journal.tree.insert(5, 3, "$RmMetadata", true);
    journal.tree.insert(6, 5, "$TxfLog", true);
    let roots = vec![temp.0.clone()];
    let parts = apply_all(
        &mut journal,
        &roots,
        &[
            file(FILE, 6, "$TxfLog.blf", usn_reason::DATA_EXTEND),
            directory(5, 3, "$RmMetadata", usn_reason::BASIC_INFO_CHANGE),
        ],
    )
    .finish();
    assert!(parts.upserts.is_empty(), "{:?}", parts.upserts);
    assert!(parts.path_issues.is_empty(), "{:?}", parts.path_issues);
    let removals = removed(&parts);
    assert!(
        removals.contains(&key(&txf.join("$TxfLog.blf"))),
        "{removals:?}"
    );
    assert!(removals.contains(&key(&temp.0.join("$Extend").join("$RmMetadata"))));
}

#[cfg(windows)]
#[test]
fn only_the_volume_roots_extend_directory_is_ntfs_internal() {
    let volume = Path::new("C:\\");
    for internal in [
        "C:\\$Extend",
        "c:\\$EXTEND\\$deleted\\0003",
        "C:\\$Extend\\$RmMetadata\\$TxfLog\\$TxfLog.blf",
        "C:\\$Extend\\$Deleted-not",
    ] {
        assert!(ntfs_internal(volume, Path::new(internal)), "{internal}");
    }
    for ordinary in [
        "C:\\Users\\$Extend\\$Deleted\\0003",
        "C:\\$Extend-not\\file",
        "C:\\Extend\\file",
    ] {
        assert!(!ntfs_internal(volume, Path::new(ordinary)), "{ordinary}");
    }
}

const ONE: u64 = 2;
const TWO: u64 = 3;
const FILE: u64 = 30;

fn linked_fixture() -> (TempDir, VolumeJournal) {
    let temp = TempDir::new();
    std::fs::create_dir_all(temp.0.join("one")).unwrap();
    std::fs::create_dir_all(temp.0.join("two")).unwrap();
    std::fs::write(temp.0.join("one").join("a.txt"), "a").unwrap();
    let mut journal = journal_at(&temp.0);
    journal.tree.insert(ONE, ROOT_ID, "one", true);
    journal.tree.insert(TWO, ROOT_ID, "two", true);
    journal.tree.add_link(FILE, Link::new(ONE, "a.txt", true));
    (temp, journal)
}

fn upserted(parts: &crate::delta::DeltaParts) -> Vec<String> {
    let mut keys: Vec<String> = parts
        .upserts
        .iter()
        .map(|entry| path_identity_key(&entry.path))
        .collect();
    keys.sort();
    keys
}

fn removed(parts: &crate::delta::DeltaParts) -> Vec<String> {
    let mut keys: Vec<String> = parts
        .removals
        .iter()
        .map(|path| path_identity_key(path))
        .collect();
    keys.sort();
    keys
}

fn file(id: u64, parent: u64, name: &str, reason: u32) -> UsnChange {
    change(id, parent, name, reason, false)
}

fn saved_tree(
    persistence: &mut crate::persistence::Persistence,
    journal: &VolumeJournal,
) -> VolumeTree {
    let saved = persistence.saved().expect("saved state");
    assert_eq!(saved.checkpoints, vec![journal.checkpoint()]);
    let index = crate::state::new_index_cell(SearchIndex::default());
    persistence
        .load_tree(&saved.checkpoints[0], index, journal.volume.clone(), || {
            true
        })
        .unwrap()
        .expect("not interrupted")
}

#[test]
fn a_volume_is_saved_and_restored_with_its_names_and_position() {
    use crate::persistence::{Notes, Persistence};
    use compass_core::Store;

    let (temp, mut journal) = linked_fixture();
    journal.tree.add_link(FILE, Link::new(TWO, "b.txt", true));
    journal
        .tree
        .add_link(40, Link::new(ONE, "\u{FFFD}.bin", false));
    journal.cursor = UsnCursor {
        journal_id: 9,
        next_usn: 1_234,
    };
    assert!(journal.unsaved());
    let mut persistence = Persistence::new(Store::in_memory().unwrap());
    let key = VolumeJournal::volume_key(journal.volume());
    let units = unit_notes(&journal, true);
    let notes = Notes {
        units: &units,
        full_scan_unix: Some(42),
        recovery: &[],
    };
    let index = journal.tree.index_cell();
    write_index(&index).insert(crate::test_support::entry("C:\\one\\a.txt"));
    persistence
        .replace_all(
            &read_index(&index),
            std::slice::from_mut(&mut journal),
            &notes,
            &[],
        )
        .unwrap();
    assert!(!journal.unsaved());

    let saved = persistence.saved().unwrap();
    assert_eq!(saved.units, units);
    assert_eq!(saved.full_scan_unix, Some(42));
    assert_eq!(saved.checkpoints[0].volume, key);
    assert_eq!(saved.checkpoints[0].next_usn, 1_234);
    assert_eq!(saved.checkpoints[0].root_id, ROOT_ID);
    let restored = saved_tree(&mut persistence, &journal);
    for id in [ONE, TWO, FILE, 40] {
        assert_eq!(restored.links(id), journal.tree.links(id), "names of {id}");
    }
    assert_eq!(
        restored.known_path(FILE),
        Some(temp.0.join("one").join("a.txt"))
    );
    assert_eq!(restored.links(FILE).len(), 2);

    let incomplete = unit_notes(&journal, false);
    persistence
        .replace_all(
            &read_index(&index),
            std::slice::from_mut(&mut journal),
            &Notes {
                units: &incomplete,
                ..notes
            },
            &[],
        )
        .unwrap();
    assert!(!persistence.saved().unwrap().units[&key].resumable);
    persistence
        .replace_all(&read_index(&index), &mut [], &notes, &[])
        .unwrap();
    assert!(persistence.saved().unwrap().checkpoints.is_empty());
}

fn unit_notes(journal: &VolumeJournal, resumable: bool) -> crate::persistence::UnitNotes {
    let note = crate::persistence::UnitNote {
        scope: "everything".into(),
        resumable,
        volume: None,
        scanned_unix: None,
    };
    std::collections::BTreeMap::from([(VolumeJournal::volume_key(journal.volume()), note)])
}

#[test]
fn each_batch_is_saved_with_the_names_it_changed_and_the_position_it_reached() {
    use crate::persistence::{commit_delta, Notes, Persistence};
    use crate::state::{State, UnitScan};
    use crate::units::Unit;
    use compass_core::Store;
    use std::sync::{Arc, RwLock};

    let (temp, mut journal) = linked_fixture();
    let a = temp.0.join("one").join("a.txt");
    let b = temp.0.join("two").join("b.txt");
    let roots = vec![temp.0.clone()];
    let key = VolumeJournal::volume_key(journal.volume());
    let units = vec![Unit {
        key: key.clone(),
        volume: journal.volume().to_path_buf(),
        roots: roots.clone(),
    }];
    let shared = Arc::new(RwLock::new(State::new(Vec::new())));
    {
        let mut state = shared.write().unwrap();
        state.set_units(units.clone());
        state.finish_full_scan(crate::state::FullScan {
            index: journal.tree.index_cell(),
            scanned: vec![(
                key.clone(),
                UnitScan {
                    complete: true,
                    conditions: Vec::new(),
                    ..UnitScan::default()
                },
            )],
            whole: true,
            unreadable: Vec::new(),
            rescan_reason: None,
            awaiting: Vec::new(),
        });
    }
    let mut persistence = Persistence::new(Store::in_memory().unwrap());
    let saved_units = unit_notes(&journal, true);
    let notes = Notes {
        units: &saved_units,
        full_scan_unix: Some(42),
        recovery: &[],
    };
    let index = journal.tree.index_cell();
    persistence
        .replace_all(
            &read_index(&index),
            std::slice::from_mut(&mut journal),
            &notes,
            &[],
        )
        .unwrap();
    let resumable =
        |persistence: &mut Persistence| persistence.saved().unwrap().units[&key].resumable;

    std::fs::hard_link(&a, &b).unwrap();
    let record = file(FILE, TWO, "b.txt", usn_reason::HARD_LINK_CHANGE);
    let delta = apply_all(&mut journal, &roots, &[record]);
    journal.cursor.next_usn = 2_000;
    assert!(journal.unsaved());
    commit_delta(
        &shared,
        &mut persistence,
        delta,
        std::slice::from_mut(&mut journal),
        &units,
        "c:",
    );
    assert!(!journal.unsaved());
    assert_eq!(shared.read().unwrap().status().indexed_entries, 2);
    assert!(resumable(&mut persistence));
    assert_eq!(persistence.saved().unwrap().checkpoints[0].next_usn, 2_000);
    assert_eq!(saved_tree(&mut persistence, &journal).links(FILE).len(), 2);

    commit_delta(
        &shared,
        &mut persistence,
        Delta::default(),
        std::slice::from_mut(&mut journal),
        &units,
        "c:",
    );
    assert_eq!(persistence.saved().unwrap().checkpoints[0].next_usn, 2_000);

    std::fs::remove_file(&a).unwrap();
    std::fs::remove_file(&b).unwrap();
    let delta = apply_all(
        &mut journal,
        &roots,
        &[file(FILE, ONE, "a.txt", usn_reason::FILE_DELETE)],
    );
    journal.cursor.next_usn = 3_000;
    commit_delta(
        &shared,
        &mut persistence,
        delta,
        std::slice::from_mut(&mut journal),
        &units,
        "c:",
    );
    assert_eq!(shared.read().unwrap().status().indexed_entries, 0);
    assert!(saved_tree(&mut persistence, &journal)
        .links(FILE)
        .is_empty());
    assert!(resumable(&mut persistence));

    let lost = file(60, BOGUS_ID, "lost.txt", usn_reason::FILE_CREATE);
    let delta = apply_all(&mut journal, &roots, &[lost]);
    assert!(delta.is_empty() && journal.has_unresolved());
    journal.cursor.next_usn = 4_000;
    commit_delta(
        &shared,
        &mut persistence,
        delta,
        std::slice::from_mut(&mut journal),
        &units,
        "c:",
    );
    assert!(!resumable(&mut persistence));
    assert_eq!(persistence.saved().unwrap().checkpoints[0].next_usn, 4_000);
    assert_eq!(saved_tree(&mut persistence, &journal).links(60).len(), 1);

    let mut watched = Delta::default();
    watched.upsert(crate::test_support::entry(
        &temp.0.join("w.txt").to_string_lossy(),
    ));
    commit_delta(&shared, &mut persistence, watched, &mut [], &units, "c:");
    assert!(!resumable(&mut persistence));

    let deleted = file(60, BOGUS_ID, "lost.txt", usn_reason::FILE_DELETE);
    let delta = apply_all(&mut journal, &roots, &[deleted]);
    journal.cursor.next_usn = 5_000;
    commit_delta(
        &shared,
        &mut persistence,
        delta,
        std::slice::from_mut(&mut journal),
        &units,
        "c:",
    );
    assert!(resumable(&mut persistence));
    assert_eq!(persistence.saved().unwrap().checkpoints[0].next_usn, 5_000);
}

#[test]
fn adding_a_hard_link_keeps_the_existing_name() {
    let (temp, mut journal) = linked_fixture();
    let a = temp.0.join("one").join("a.txt");
    let b = temp.0.join("two").join("b.txt");
    std::fs::hard_link(&a, &b).unwrap();
    let roots = vec![temp.0.clone()];
    let record = file(FILE, TWO, "b.txt", usn_reason::HARD_LINK_CHANGE);
    let parts = apply_all(&mut journal, &roots, &[record]).finish();
    assert!(parts.removals.is_empty(), "{:?}", parts.removals);
    assert_eq!(upserted(&parts), vec![key(&a), key(&b)]);
    assert_eq!(journal.tree.links(FILE).len(), 2);
}

#[test]
fn a_record_naming_an_unknown_link_adds_it_instead_of_moving() {
    let (temp, mut journal) = linked_fixture();
    let a = temp.0.join("one").join("a.txt");
    let b = temp.0.join("two").join("b.txt");
    std::fs::hard_link(&a, &b).unwrap();
    let roots = vec![temp.0.clone()];
    let record = file(FILE, TWO, "b.txt", usn_reason::DATA_EXTEND);
    let parts = apply_all(&mut journal, &roots, &[record]).finish();
    assert!(parts.removals.is_empty(), "{:?}", parts.removals);
    assert_eq!(upserted(&parts), vec![key(&a), key(&b)]);
}

#[test]
fn a_write_refreshes_the_metadata_of_every_name() {
    let (temp, mut journal) = linked_fixture();
    let a = temp.0.join("one").join("a.txt");
    let b = temp.0.join("two").join("b.txt");
    std::fs::hard_link(&a, &b).unwrap();
    journal.tree.add_link(FILE, Link::new(TWO, "b.txt", true));
    std::fs::write(&a, "now eleven!").unwrap();
    let roots = vec![temp.0.clone()];
    let record = file(FILE, ONE, "a.txt", usn_reason::DATA_EXTEND);
    let parts = apply_all(&mut journal, &roots, &[record]).finish();
    assert_eq!(parts.upserts.len(), 2);
    assert!(parts.upserts.iter().all(|entry| entry.size == Some(11)));
}

#[test]
fn removing_a_link_is_detected_even_when_the_record_names_another() {
    let (temp, mut journal) = linked_fixture();
    let a = temp.0.join("one").join("a.txt");
    let b = temp.0.join("two").join("b.txt");
    std::fs::hard_link(&a, &b).unwrap();
    journal.tree.add_link(FILE, Link::new(TWO, "b.txt", true));
    std::fs::remove_file(&b).unwrap();
    let roots = vec![temp.0.clone()];
    let record = file(FILE, ONE, "a.txt", usn_reason::HARD_LINK_CHANGE);
    let parts = apply_all(&mut journal, &roots, &[record]).finish();
    assert_eq!(removed(&parts), vec![key(&b)]);
    assert_eq!(upserted(&parts), vec![key(&a)]);
    assert_eq!(
        journal.tree.links(FILE),
        vec![Link::new(ONE, "a.txt", true)]
    );
}

#[test]
fn renaming_one_link_leaves_the_others() {
    let (temp, mut journal) = linked_fixture();
    let a = temp.0.join("one").join("a.txt");
    let b = temp.0.join("two").join("b.txt");
    let c = temp.0.join("two").join("c.txt");
    std::fs::hard_link(&a, &b).unwrap();
    journal.tree.add_link(FILE, Link::new(TWO, "b.txt", true));
    std::fs::rename(&b, &c).unwrap();
    let roots = vec![temp.0.clone()];
    let parts = apply_all(
        &mut journal,
        &roots,
        &[
            file(FILE, TWO, "b.txt", usn_reason::RENAME_OLD_NAME),
            file(FILE, TWO, "c.txt", usn_reason::RENAME_NEW_NAME),
        ],
    )
    .finish();
    assert_eq!(removed(&parts), vec![key(&b)]);
    assert_eq!(upserted(&parts), vec![key(&a), key(&c)]);
}

#[test]
fn renaming_a_link_the_tree_never_knew_removes_its_old_name() {
    let (temp, mut journal) = linked_fixture();
    let a = temp.0.join("one").join("a.txt");
    let b = temp.0.join("two").join("b.txt");
    let c = temp.0.join("two").join("c.txt");
    std::fs::hard_link(&a, &c).unwrap();
    let roots = vec![temp.0.clone()];
    let parts = apply_all(
        &mut journal,
        &roots,
        &[
            file(FILE, TWO, "b.txt", usn_reason::RENAME_OLD_NAME),
            file(FILE, TWO, "c.txt", usn_reason::RENAME_NEW_NAME),
        ],
    )
    .finish();
    assert_eq!(removed(&parts), vec![key(&b)]);
    assert_eq!(upserted(&parts), vec![key(&a), key(&c)]);
}

#[test]
fn a_single_name_file_is_still_moved_by_a_rename() {
    let (temp, mut journal) = linked_fixture();
    let a = temp.0.join("one").join("a.txt");
    let moved = temp.0.join("two").join("moved.txt");
    std::fs::rename(&a, &moved).unwrap();
    let roots = vec![temp.0.clone()];
    let parts = apply_all(
        &mut journal,
        &roots,
        &[file(FILE, TWO, "moved.txt", usn_reason::RENAME_NEW_NAME)],
    )
    .finish();
    assert_eq!(removed(&parts), vec![key(&a)]);
    assert_eq!(upserted(&parts), vec![key(&moved)]);
    assert_eq!(journal.tree.links(FILE).len(), 1);
}

#[test]
fn deleting_the_last_name_removes_every_name() {
    let (temp, mut journal) = linked_fixture();
    let a = temp.0.join("one").join("a.txt");
    let b = temp.0.join("two").join("b.txt");
    journal.tree.add_link(FILE, Link::new(TWO, "b.txt", true));
    std::fs::remove_file(&a).unwrap();
    let roots = vec![temp.0.clone()];
    let record = file(FILE, ONE, "a.txt", usn_reason::FILE_DELETE);
    let parts = apply_all(&mut journal, &roots, &[record]).finish();
    assert_eq!(removed(&parts), vec![key(&a), key(&b)]);
    assert!(journal.tree.links(FILE).is_empty());
}

#[test]
#[ignore = "requires an administrator and a local NTFS temporary directory"]
fn live_hard_links_survive_journal_replay() {
    use compass_core::SearchIndex;
    use compass_windows::{file_reference_number, query_usn_cursor, volume_root};

    let temp = TempDir::new();
    let volume = volume_root(&temp.0).unwrap();
    let root_id = file_reference_number(&volume).unwrap();
    let cursor = query_usn_cursor(&volume).unwrap();
    let mut journal = VolumeJournal::new(
        volume.clone(),
        cursor,
        VolumeTree::new(volume.clone(), root_id),
    );
    let roots = vec![temp.0.clone()];
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &NEVER_CANCELLED,
    };
    let mut index = SearchIndex::new(Vec::new());
    let one = temp.0.join("one");
    let two = temp.0.join("two");

    let mut check = |step: &str, index: &mut SearchIndex| {
        let target = query_usn_cursor(&volume).unwrap().next_usn;
        for _ in 0..4096 {
            let (delta, _) = replay_journal(&mut journal, &scope, &HashSet::new()).unwrap();
            let parts = delta.finish();
            index.apply_changes(parts.upserts, &parts.removals);
            if journal.cursor.next_usn >= target {
                break;
            }
        }
        let describe = |path: &Path, size: Option<u64>| {
            let relative = path.strip_prefix(&temp.0).unwrap().display().to_string();
            format!("{relative} ({size:?} bytes)")
        };
        let mut indexed: Vec<String> = index
            .active_entries()
            .filter(|entry| !entry.is_dir)
            .map(|entry| describe(Path::new(&entry.path), entry.size))
            .collect();
        let mut on_disk: Vec<String> = [&one, &two]
            .iter()
            .flat_map(|dir| std::fs::read_dir(dir).unwrap())
            .map(|entry| {
                let entry = entry.unwrap();
                describe(&entry.path(), Some(entry.metadata().unwrap().len()))
            })
            .collect();
        indexed.sort();
        on_disk.sort();
        assert_eq!(indexed, on_disk, "after: {step}");
    };

    std::fs::create_dir(&one).unwrap();
    std::fs::create_dir(&two).unwrap();
    let a = one.join("a.txt");
    std::fs::write(&a, "a").unwrap();
    check("create one\\a.txt", &mut index);
    std::fs::hard_link(&a, two.join("b.txt")).unwrap();
    check("add hard link two\\b.txt", &mut index);
    let append = |path: &Path| {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(b"more").unwrap();
    };
    append(&a);
    check("append through one\\a.txt", &mut index);
    append(&two.join("b.txt"));
    check("append through two\\b.txt", &mut index);
    std::fs::rename(two.join("b.txt"), two.join("c.txt")).unwrap();
    check("rename two\\b.txt to c.txt", &mut index);
    std::fs::hard_link(&a, one.join("d.txt")).unwrap();
    check("add a third name one\\d.txt", &mut index);
    std::fs::remove_file(two.join("c.txt")).unwrap();
    check("remove link two\\c.txt", &mut index);
    std::fs::remove_file(&a).unwrap();
    check("remove link one\\a.txt", &mut index);
    std::fs::remove_file(one.join("d.txt")).unwrap();
    check("delete the last name one\\d.txt", &mut index);
}

#[test]
fn repeated_records_in_one_buffer_read_metadata_once() {
    let temp = TempDir::new();
    let file = temp.0.join("log.txt");
    std::fs::write(&file, "x").unwrap();
    let mut journal = journal_at(&temp.0);
    let roots = vec![temp.0.clone()];
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &NEVER_CANCELLED,
    };
    let write = change(50, ROOT_ID, "log.txt", usn_reason::DATA_EXTEND, false);
    let mut delta = Delta::default();
    let mut buffer = Buffer::default();
    apply_usn_change(
        &mut journal,
        &write,
        &scope,
        &mut delta,
        &mut buffer,
        &HashSet::new(),
    );
    std::fs::remove_file(&file).unwrap();
    apply_usn_change(
        &mut journal,
        &write,
        &scope,
        &mut delta,
        &mut buffer,
        &HashSet::new(),
    );
    let parts = delta.finish();
    assert_eq!(parts.upserts.len(), 1);
    assert!(parts.removals.is_empty());

    let parts = apply_all(&mut journal, &roots, &[write]).finish();
    assert!(parts.upserts.is_empty());
    assert_eq!(parts.removals.len(), 1);
}

#[cfg(windows)]
#[test]
fn attributes_come_from_the_read_not_from_the_records_of_the_buffer() {
    use std::os::windows::fs::MetadataExt;
    let temp = TempDir::new();
    let folder = temp.0.join("folder");
    let document = temp.0.join("document.txt");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(&document, "x").unwrap();
    let paths = [folder, document];
    let originals: Vec<std::fs::Permissions> = paths
        .iter()
        .map(|path| {
            let original = std::fs::metadata(path).unwrap().permissions();
            let mut read_only = original.clone();
            read_only.set_readonly(true);
            std::fs::set_permissions(path, read_only).unwrap();
            original
        })
        .collect();
    let on_disk: Vec<u32> = paths
        .iter()
        .map(|path| std::fs::symlink_metadata(path).unwrap().file_attributes())
        .collect();
    let carrying = |mut record: UsnChange, attributes: u32| {
        record.file_attributes = attributes;
        record
    };
    let mut journal = journal_at(&temp.0);
    let delta = apply_all(
        &mut journal,
        std::slice::from_ref(&temp.0),
        &[
            directory(60, ROOT_ID, "folder", usn_reason::FILE_CREATE),
            carrying(
                directory(60, ROOT_ID, "folder", usn_reason::BASIC_INFO_CHANGE),
                attribute::DIRECTORY | attribute::HIDDEN,
            ),
            carrying(
                file(61, ROOT_ID, "document.txt", usn_reason::FILE_CREATE),
                attribute::ARCHIVE,
            ),
            carrying(
                file(61, ROOT_ID, "document.txt", usn_reason::BASIC_INFO_CHANGE),
                attribute::ARCHIVE | attribute::HIDDEN,
            ),
        ],
    );
    for (path, original) in paths.iter().zip(originals) {
        std::fs::set_permissions(path, original).unwrap();
    }
    let parts = delta.finish();
    for (path, attributes) in paths.iter().zip(on_disk) {
        assert_ne!(attributes & attribute::READONLY, 0, "{}", path.display());
        assert_eq!(
            upsert_at(&parts, path).map(|entry| entry.attributes),
            Some(attributes),
            "{}",
            path.display()
        );
    }
}

#[test]
fn the_records_of_a_moved_directory_follow_it_and_are_indexed_afresh() {
    use crate::state::{FullScan, State};
    use crate::test_support::entry;
    use std::sync::{Arc, RwLock};

    const IN: u64 = 10;
    const OUT: u64 = 11;
    const DIR: u64 = 20;
    const A: u64 = 21;
    const STALE: u64 = 22;
    let (_temp, root) = real_temp();
    let (inside, outside) = (root.join("in"), root.join("out"));
    std::fs::create_dir_all(inside.join("new")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(inside.join("new").join("a.txt"), "a").unwrap();
    let mut journal = journal_at(&root);
    journal.tree.insert(IN, ROOT_ID, "in", true);
    journal.tree.insert(OUT, ROOT_ID, "out", true);
    journal.tree.insert(DIR, IN, "old", true);
    journal.tree.add_link(A, Link::new(DIR, "a.txt", true));
    journal
        .tree
        .add_link(STALE, Link::new(DIR, "stale.txt", true));
    let index = journal.tree.index_cell();
    let old = inside.join("old");
    for path in [old.clone(), old.join("a.txt"), old.join("stale.txt")] {
        write_index(&index).insert(entry(&path.to_string_lossy()));
    }
    let shared = Arc::new(RwLock::new(State::new(Vec::new())));
    shared.write().unwrap().finish_full_scan(FullScan {
        index: Arc::clone(&index),
        scanned: vec![(
            String::new(),
            crate::state::UnitScan {
                complete: true,
                conditions: Vec::new(),
                ..Default::default()
            },
        )],
        whole: true,
        unreadable: Vec::new(),
        rescan_reason: None,
        awaiting: Vec::new(),
    });
    let indexed = || {
        let mut keys: Vec<String> = read_index(&index)
            .active_entries()
            .map(|entry| path_identity_key(&entry.path))
            .collect();
        keys.sort();
        keys
    };
    let roots = vec![inside.clone()];

    let delta = apply_all(
        &mut journal,
        &roots,
        &[
            directory(DIR, IN, "old", usn_reason::RENAME_OLD_NAME),
            directory(DIR, IN, "new", usn_reason::RENAME_NEW_NAME),
        ],
    );
    let new = inside.join("new");
    assert_eq!(
        indexed(),
        vec![
            key(&new),
            key(&new.join("a.txt")),
            key(&new.join("stale.txt"))
        ]
    );
    shared.write().unwrap().apply_delta(delta.finish());
    assert_eq!(indexed(), vec![key(&new), key(&new.join("a.txt"))]);

    rename_with_retry(&new, outside.join("new")).unwrap();
    let parts = apply_all(
        &mut journal,
        &roots,
        &[
            directory(DIR, IN, "new", usn_reason::RENAME_OLD_NAME),
            directory(DIR, OUT, "new", usn_reason::RENAME_NEW_NAME),
        ],
    )
    .finish();
    assert!(indexed().is_empty());
    assert_eq!(removed(&parts), vec![key(&new)]);
    assert!(parts.upserts.is_empty() && parts.moved.is_empty());
    assert_eq!(
        journal.tree.known_path(A).map(|path| key(&path)),
        Some(key(&outside.join("new").join("a.txt")))
    );
    shared.write().unwrap().apply_delta(parts);
    assert!(indexed().is_empty());

    let back = inside.join("back");
    rename_with_retry(outside.join("new"), &back).unwrap();
    let delta = apply_all(
        &mut journal,
        &roots,
        &[
            directory(DIR, OUT, "new", usn_reason::RENAME_OLD_NAME),
            directory(DIR, IN, "back", usn_reason::RENAME_NEW_NAME),
        ],
    );
    shared.write().unwrap().apply_delta(delta.finish());
    assert_eq!(indexed(), vec![key(&back), key(&back.join("a.txt"))]);
    assert!(journal.unresolved.is_empty());
}

#[test]
fn a_directory_moved_where_no_path_leads_loses_its_records() {
    use crate::test_support::entry;

    const DIR: u64 = 20;
    let (_temp, root) = real_temp();
    std::fs::create_dir_all(root.join("dir")).unwrap();
    let mut journal = journal_at(&root);
    journal.tree.insert(DIR, ROOT_ID, "dir", true);
    journal.tree.add_link(21, Link::new(DIR, "a.txt", true));
    let index = journal.tree.index_cell();
    let dir = root.join("dir");
    write_index(&index).insert(entry(&dir.join("a.txt").to_string_lossy()));
    let roots = vec![root.clone()];
    let parts = apply_all(
        &mut journal,
        &roots,
        &[
            directory(DIR, ROOT_ID, "dir", usn_reason::RENAME_OLD_NAME),
            directory(DIR, BOGUS_ID, "lost", usn_reason::RENAME_NEW_NAME),
        ],
    )
    .finish();
    assert_eq!(read_index(&index).len(), 0, "records without a path");
    assert_eq!(removed(&parts), vec![key(&dir)]);
    assert!(journal.has_unresolved());
    assert_eq!(journal.tree.known_path(21), None);
    assert_eq!(journal.tree.links(21).len(), 1, "the file is still known");
}

#[cfg(windows)]
fn parent_fixture() -> (TempDir, PathBuf, PathBuf, u64, VolumeJournal) {
    use compass_windows::file_reference_number;
    let (temp, root) = real_temp();
    let dir = root.join("dir");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "a").unwrap();
    let dir_id = file_reference_number(&dir).unwrap();
    let root_id = file_reference_number(&root).unwrap();
    let mut journal = VolumeJournal::new(
        root.clone(),
        UsnCursor {
            journal_id: 0,
            next_usn: 0,
        },
        VolumeTree::new(root.clone(), root_id),
    );
    journal.tree.insert(dir_id, root_id, "dir", true);
    seed_rows(&journal, &[root.clone(), dir.clone()]);
    (temp, root, dir, dir_id, journal)
}

fn seed_rows(journal: &VolumeJournal, paths: &[PathBuf]) {
    let index = journal.tree.index_cell();
    let mut index = write_index(&index);
    for path in paths {
        index.insert(Entry {
            is_dir: true,
            size: None,
            ..crate::test_support::entry(&path.to_string_lossy())
        });
    }
}

fn linked_rows() -> (TempDir, VolumeJournal) {
    let (temp, journal) = linked_fixture();
    seed_rows(&journal, &[temp.0.join("one"), temp.0.join("two")]);
    (temp, journal)
}

fn upsert_at<'a>(parts: &'a crate::delta::DeltaParts, path: &Path) -> Option<&'a Entry> {
    parts
        .upserts
        .iter()
        .find(|entry| path_eq(Path::new(&entry.path), path))
}

#[cfg(windows)]
fn modified(path: &Path) -> Option<i64> {
    crate::metadata::entry_from_path(path, "").unwrap().modified
}

#[cfg(windows)]
fn set_modified(path: &Path, seconds: u64) {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
        .unwrap();
}

#[cfg(windows)]
#[test]
fn a_directory_whose_entries_changed_is_read_again() {
    let (_temp, root, dir, dir_id, mut journal) = parent_fixture();
    let roots = vec![root.clone()];
    set_modified(&dir, 1_000_000_000);
    for reason in [usn_reason::FILE_CREATE, usn_reason::FILE_DELETE] {
        let parts = replay_all(&mut journal, &roots, &[file(40, dir_id, "b.txt", reason)]).finish();
        let entry = upsert_at(&parts, &dir).expect("the directory is read again");
        assert!(entry.is_dir && entry.size.is_none() && entry.name == "dir");
        assert_eq!(entry.modified, Some(1_000_000_000));
        assert!(parts.path_issues.is_empty(), "{:?}", parts.path_issues);
    }
    let write = file(41, dir_id, "a.txt", usn_reason::DATA_EXTEND);
    let parts = replay_all(&mut journal, &roots, &[write]).finish();
    assert!(upsert_at(&parts, &dir).is_none());
}

#[cfg(windows)]
#[test]
fn a_rename_reads_the_directory_left_and_the_one_entered() {
    use compass_windows::file_reference_number;
    let (_temp, root, dir, dir_id, mut journal) = parent_fixture();
    let other = root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let other_id = file_reference_number(&other).unwrap();
    journal
        .tree
        .insert(other_id, journal.tree.root_id(), "other", true);
    seed_rows(&journal, std::slice::from_ref(&other));
    journal
        .tree
        .add_link(FILE, Link::new(dir_id, "a.txt", true));
    rename_with_retry(dir.join("a.txt"), other.join("a.txt")).unwrap();
    let roots = vec![root.clone()];
    let old = file(FILE, dir_id, "a.txt", usn_reason::RENAME_OLD_NAME);
    let parts = replay_all(&mut journal, &roots, &[old]).finish();
    assert_eq!(upserted(&parts), vec![key(&dir)]);
    let new = file(FILE, other_id, "a.txt", usn_reason::RENAME_NEW_NAME);
    let parts = replay_all(&mut journal, &roots, &[new]).finish();
    assert_eq!(
        upserted(&parts),
        vec![key(&other), key(&other.join("a.txt"))]
    );
    assert_eq!(removed(&parts), vec![key(&dir.join("a.txt"))]);
}

#[cfg(windows)]
#[test]
fn an_excluded_entry_still_has_its_directory_read_again() {
    let (_temp, root, dir, dir_id, mut journal) = parent_fixture();
    let excluded = dir.join("private.txt");
    std::fs::write(&excluded, "x").unwrap();
    let created = file(40, dir_id, "private.txt", usn_reason::FILE_CREATE);
    let parts = replay_excluding(
        &mut journal,
        std::slice::from_ref(&root),
        std::slice::from_ref(&excluded),
        &[created],
    )
    .finish();
    assert_eq!(upserted(&parts), vec![key(&dir)]);
}

fn replay_counting(
    journal: &mut VolumeJournal,
    roots: &[PathBuf],
    records: &[UsnChange],
    stat: FileStat,
) -> (crate::delta::DeltaParts, Vec<u64>) {
    let scope = Scope {
        roots,
        exclusions: &[],
        cancel: &NEVER_CANCELLED,
    };
    let mut read = Vec::new();
    let mut read_by_id = |id| {
        read.push(id);
        Ok(stat)
    };
    let delta = apply_buffer(journal, records, &scope, &HashSet::new(), &mut read_by_id).unwrap();
    (delta.finish(), read)
}

fn directory_stat(modified: i64) -> FileStat {
    FileStat {
        attributes: attribute::DIRECTORY,
        reparse_tag: 0,
        size: 0,
        created: 1,
        modified,
        links: 1,
    }
}

#[test]
fn a_directory_outside_the_roots_is_not_read() {
    let (_temp, mut journal) = linked_rows();
    let roots = vec![journal.volume.join("two")];
    let created = file(40, ONE, "b.txt", usn_reason::FILE_CREATE);
    let (parts, read) = replay_counting(&mut journal, &roots, &[created], directory_stat(5));
    assert!(read.is_empty(), "{read:?}");
    assert!(parts.upserts.is_empty());
}

#[test]
fn a_directory_with_a_record_of_its_own_is_read_once() {
    let (_temp, mut journal) = linked_rows();
    let roots = vec![journal.volume.clone()];
    let (parts, read) = replay_counting(
        &mut journal,
        &roots,
        &[
            directory(ONE, ROOT_ID, "one", usn_reason::BASIC_INFO_CHANGE),
            file(40, ONE, "b.txt", usn_reason::FILE_CREATE),
        ],
        directory_stat(5),
    );
    assert!(read.is_empty(), "{read:?}");
    let one = journal.volume.join("one");
    assert_ne!(upsert_at(&parts, &one).unwrap().modified, Some(5));
}

#[cfg(windows)]
#[test]
fn a_hard_link_change_reads_every_directory_holding_a_name() {
    let (temp, mut journal) = linked_rows();
    let roots = vec![temp.0.clone()];
    std::fs::hard_link(temp.0.join("one\\a.txt"), temp.0.join("two\\b.txt")).unwrap();
    let added = file(FILE, ONE, "a.txt", usn_reason::HARD_LINK_CHANGE);
    journal.tree.add_link(FILE, Link::new(TWO, "b.txt", true));
    let (parts, mut read) = replay_counting(&mut journal, &roots, &[added], directory_stat(5));
    read.sort_unstable();
    assert_eq!(read, vec![ONE, TWO]);
    for directory in ["one", "two"] {
        let entry = upsert_at(&parts, &temp.0.join(directory)).unwrap();
        assert_eq!((entry.modified, entry.is_dir), (Some(5), true));
    }
}

#[test]
fn a_volume_root_read_again_is_named_as_a_scan_names_it() {
    let volume = PathBuf::from("C:\\");
    let mut journal = VolumeJournal::new(
        volume.clone(),
        UsnCursor {
            journal_id: 0,
            next_usn: 0,
        },
        VolumeTree::new(volume.clone(), ROOT_ID),
    );
    seed_rows(&journal, std::slice::from_ref(&volume));
    let created = file(
        40,
        ROOT_ID,
        "compass-test-never-there.txt",
        usn_reason::FILE_DELETE,
    );
    let roots = vec![volume.clone()];
    let (parts, _) = replay_counting(&mut journal, &roots, &[created], directory_stat(5));
    let entry = upsert_at(&parts, &volume).unwrap();
    assert_eq!((entry.path.as_str(), entry.name.as_str()), ("C:\\", "C:\\"));
}

#[cfg(windows)]
#[test]
fn what_is_no_longer_a_directory_or_cannot_be_read_is_left_alone() {
    let (_temp, mut journal) = linked_rows();
    let roots = vec![journal.volume.clone()];
    let created = file(40, ONE, "b.txt", usn_reason::FILE_CREATE);
    let junction = FileStat {
        attributes: attribute::DIRECTORY | attribute::REPARSE_POINT,
        reparse_tag: 0xA000_0003,
        ..directory_stat(5)
    };
    let plain = FileStat {
        attributes: attribute::ARCHIVE,
        ..directory_stat(5)
    };
    for stat in [junction, plain] {
        let (parts, read) =
            replay_counting(&mut journal, &roots, std::slice::from_ref(&created), stat);
        assert_eq!(read, vec![ONE]);
        assert!(parts.upserts.is_empty(), "{:?}", parts.upserts);
        assert_eq!(
            removed(&parts),
            vec![key(&journal.volume.join("one\\b.txt"))]
        );
    }
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &NEVER_CANCELLED,
    };
    let mut denied = |_| Err(std::io::ErrorKind::PermissionDenied.into());
    let parts = apply_buffer(
        &mut journal,
        &[created],
        &scope,
        &HashSet::new(),
        &mut denied,
    )
    .unwrap()
    .finish();
    assert!(parts.upserts.is_empty() && parts.path_issues.is_empty());
    assert_eq!(
        removed(&parts),
        vec![key(&journal.volume.join("one\\b.txt"))]
    );
}

#[cfg(windows)]
#[test]
fn a_directory_is_read_by_its_id_not_by_its_path() {
    let (_temp, root, dir, dir_id, mut journal) = parent_fixture();
    let moved = root.join("moved");
    rename_with_retry(&dir, &moved).unwrap();
    set_modified(&moved, 1_000_000_000);
    std::fs::create_dir(&dir).unwrap();
    set_modified(&dir, 1_200_000_000);
    let created = file(40, dir_id, "b.txt", usn_reason::FILE_CREATE);
    let parts = replay_all(&mut journal, std::slice::from_ref(&root), &[created]).finish();
    assert_eq!(modified(&dir), Some(1_200_000_000));
    assert_eq!(
        upsert_at(&parts, &dir).unwrap().modified,
        Some(1_000_000_000)
    );
}

#[test]
fn a_directory_below_a_removed_path_is_not_read_again() {
    let (temp, mut journal) = linked_rows();
    let roots = vec![temp.0.clone()];
    const INNER: u64 = 50;
    journal.tree.insert(INNER, TWO, "inner", true);
    seed_rows(&journal, &[temp.0.join("two\\inner")]);
    std::fs::remove_dir_all(temp.0.join("two")).unwrap();
    let (parts, read) = replay_counting(
        &mut journal,
        &roots,
        &[
            directory(TWO, ROOT_ID, "two", usn_reason::BASIC_INFO_CHANGE),
            file(40, INNER, "b.txt", usn_reason::FILE_CREATE),
        ],
        directory_stat(5),
    );
    assert!(read.is_empty(), "{read:?}");
    assert!(parts.upserts.is_empty(), "{:?}", parts.upserts);
    assert!(removed(&parts).contains(&key(&temp.0.join("two"))));
}

#[test]
fn a_directory_whose_row_is_gone_is_not_read_again() {
    let (temp, mut journal) = linked_rows();
    let roots = vec![temp.0.clone()];
    rename_with_retry(temp.0.join("two"), temp.0.join("moved")).unwrap();
    let (parts, _) = replay_counting(
        &mut journal,
        &roots,
        &[directory(
            TWO,
            ROOT_ID,
            "two",
            usn_reason::BASIC_INFO_CHANGE,
        )],
        directory_stat(5),
    );
    assert_eq!(removed(&parts), vec![key(&temp.0.join("two"))]);
    let index = journal.tree.index_cell();
    write_index(&index).apply_changes(parts.upserts, &parts.removals);
    let created = file(40, TWO, "b.txt", usn_reason::FILE_CREATE);
    let (parts, read) = replay_counting(&mut journal, &roots, &[created], directory_stat(5));
    assert!(read.is_empty(), "{read:?}");
    assert!(parts.upserts.is_empty(), "{:?}", parts.upserts);
}

#[cfg(windows)]
#[test]
fn a_hard_link_first_seen_in_its_record_reads_both_directories() {
    let (temp, mut journal) = linked_rows();
    let roots = vec![temp.0.clone()];
    std::fs::hard_link(temp.0.join("one\\a.txt"), temp.0.join("two\\b.txt")).unwrap();
    let added = file(FILE, TWO, "b.txt", usn_reason::HARD_LINK_CHANGE);
    let (parts, mut read) = replay_counting(&mut journal, &roots, &[added], directory_stat(5));
    read.sort_unstable();
    assert_eq!(read, vec![ONE, TWO]);
    assert_eq!(
        upserted(&parts),
        vec![
            key(&temp.0.join("one")),
            key(&temp.0.join("one\\a.txt")),
            key(&temp.0.join("two")),
            key(&temp.0.join("two\\b.txt")),
        ]
    );
}

#[cfg(windows)]
#[test]
fn a_buffer_a_stop_cut_short_is_abandoned() {
    use std::sync::atomic::AtomicBool;
    let (_temp, root, parent_id, moved_id) = renamed_directory_fixture();
    let mut journal = journal_at(&root);
    journal.tree.insert(moved_id, parent_id, "old", true);
    let roots = vec![root.clone()];
    let stopped = AtomicBool::new(true);
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &stopped,
    };
    let records = [
        directory(moved_id, parent_id, "old", usn_reason::RENAME_OLD_NAME),
        directory(moved_id, parent_id, "new", usn_reason::RENAME_NEW_NAME),
    ];
    let mut read_by_id = |_| -> std::io::Result<FileStat> { panic!("read after a stop") };
    let delta = apply_buffer(
        &mut journal,
        &records,
        &scope,
        &HashSet::new(),
        &mut read_by_id,
    );
    assert!(delta.is_none());
}

#[test]
fn a_name_windows_would_rewrite_stays_and_is_read_from_its_own_file() {
    use compass_windows::verbatim;

    let (_temp, root) = real_temp();
    let (dotted, spaced) = (root.join("folder."), root.join("space "));
    let moved = dotted.join("moved.");
    let twin = root.join("twin.txt.");
    let files = [
        twin.clone(),
        root.join("nul"),
        spaced.join("inside.txt"),
        moved.join("inside.txt"),
    ];
    std::fs::create_dir_all(verbatim(&moved)).unwrap();
    std::fs::create_dir(verbatim(&spaced)).unwrap();
    for file in &files {
        std::fs::write(verbatim(file), "own").unwrap();
    }
    std::fs::write(root.join("twin.txt"), "the longer twin").unwrap();

    let mut journal = journal_at(&root);
    let roots = std::slice::from_ref(&root);
    let written = file(10, ROOT_ID, "twin.txt.", usn_reason::DATA_EXTEND);
    let records = [
        written.clone(),
        file(11, ROOT_ID, "nul", usn_reason::DATA_EXTEND),
        directory(20, ROOT_ID, "space ", usn_reason::FILE_CREATE),
        file(21, 20, "inside.txt", usn_reason::DATA_EXTEND),
        directory(30, ROOT_ID, "folder.", usn_reason::FILE_CREATE),
        directory(31, 30, "moved", usn_reason::RENAME_OLD_NAME),
        directory(31, 30, "moved.", usn_reason::RENAME_NEW_NAME),
    ];
    let parts = apply_all(&mut journal, roots, &records).finish();
    assert!(parts.path_issues.is_empty(), "{:?}", parts.path_issues);
    for folder in [&spaced, &dotted, &moved] {
        assert!(
            upsert_at(&parts, folder).is_some_and(|entry| entry.is_dir),
            "{folder:?}"
        );
    }
    for file in &files {
        let size = upsert_at(&parts, file).and_then(|entry| entry.size);
        assert_eq!(size, Some(3), "{file:?}");
    }

    std::fs::remove_file(verbatim(&twin)).unwrap();
    let parts = apply_all(&mut journal, roots, &[written]).finish();
    assert_eq!(removed(&parts), [key(&twin)]);
    assert!(parts.upserts.is_empty(), "{:?}", parts.upserts);
}
