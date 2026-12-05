use super::{parse_records, FileStat, ListedDirectory, UNIX_EPOCH_FILETIME, V2_HEADER};

/// A subdirectory's entry takes the times and attributes of the
/// directory its handle opened only when that is the directory
/// listed: the same file ID on the volume of the root (issue #110).
#[test]
fn a_directory_entry_takes_its_own_metadata_only_from_the_directory_listed() {
    const LISTED: i64 = UNIX_EPOCH_FILETIME + 10 * 10_000_000;
    let listed = || ListedDirectory {
        name: "sub".into(),
        created: LISTED,
        modified: LISTED,
        attributes: 0x10,
        parent: Some(7),
    };
    let own = FileStat {
        attributes: 0x12,
        reparse_tag: 0,
        size: 0,
        created: 20,
        modified: 30,
        links: 1,
    };
    let times = |entry: &compass_core::Entry| (entry.created, entry.modified, entry.attributes);
    let (entry, file) = listed().entry("C:\\r\\sub", 9, Some((9, 1, own)), Some(1));
    assert_eq!(times(&entry), (Some(20), Some(30), 0x12));
    assert_eq!(file, Some(crate::FileRef { id: 9, parent: 7 }));
    assert!(entry.is_dir && entry.size.is_none() && entry.name == "sub");
    for (own, root_serial) in [
        // Another directory has its name now.
        (Some((8, 1, own)), Some(1)),
        // On another volume (a mount point), or the root's unknown.
        (Some((9, 2, own)), Some(1)),
        (Some((9, 1, own)), None),
        // Its metadata could not be read.
        (None, Some(1)),
    ] {
        let (entry, _) = listed().entry("C:\\r\\sub", 9, own, root_serial);
        assert_eq!(times(&entry), (Some(10), Some(10), 0x10), "{own:?}");
    }
}

fn sample() -> Vec<u8> {
    let name = "a.txt"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    let len = V2_HEADER + name.len();
    let mut record = vec![0u8; len];
    record[0..4].copy_from_slice(&(len as u32).to_le_bytes());
    record[4..6].copy_from_slice(&2u16.to_le_bytes());
    record[8..16].copy_from_slice(&22u64.to_le_bytes());
    record[16..24].copy_from_slice(&11u64.to_le_bytes());
    record[24..32].copy_from_slice(&123i64.to_le_bytes());
    record[32..40].copy_from_slice(&456i64.to_le_bytes());
    record[56..58].copy_from_slice(&(name.len() as u16).to_le_bytes());
    record[58..60].copy_from_slice(&(V2_HEADER as u16).to_le_bytes());
    record[V2_HEADER..].copy_from_slice(&name);
    record
}
#[test]
fn parses_a_checked_v2_record() {
    let records = parse_records(&sample()).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].name, "a.txt");
    assert_eq!(records[0].id, 22);
}
#[test]
fn rejects_a_record_past_the_buffer() {
    let mut bytes = sample();
    bytes[0..4].copy_from_slice(&4096u32.to_le_bytes());
    assert!(parse_records(&bytes).is_err());
}
#[test]
fn rejects_a_filename_past_the_record() {
    let mut bytes = sample();
    bytes[56..58].copy_from_slice(&512u16.to_le_bytes());
    assert!(parse_records(&bytes).is_err());
}

/// One name in a file layout: its flags, its parent's ID and itself.
type LayoutName<'a> = (u32, u64, &'a str);

/// A `FSCTL_QUERY_FILE_LAYOUT` output buffer describing `files`,
/// each an ID and its names.
fn layout(files: &[(u64, &[LayoutName])]) -> Vec<u8> {
    let mut bytes = vec![0u8; 16];
    bytes[0..4].copy_from_slice(&(files.len() as u32).to_le_bytes());
    bytes[4..8].copy_from_slice(&16u32.to_le_bytes());
    for (index, (id, names)) in files.iter().enumerate() {
        let mut entry = vec![0u8; 40];
        entry[0..4].copy_from_slice(&1u32.to_le_bytes());
        entry[12..16].copy_from_slice(&0x20u32.to_le_bytes());
        entry[16..24].copy_from_slice(&id.to_le_bytes());
        if !names.is_empty() {
            entry[24..28].copy_from_slice(&40u32.to_le_bytes());
        }
        for (position, (flags, parent, name)) in names.iter().enumerate() {
            let units = name
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>();
            let mut record = vec![0u8; (24 + units.len()).next_multiple_of(8)];
            if position + 1 < names.len() {
                let length = record.len() as u32;
                record[0..4].copy_from_slice(&length.to_le_bytes());
            }
            record[4..8].copy_from_slice(&flags.to_le_bytes());
            record[8..16].copy_from_slice(&parent.to_le_bytes());
            record[16..20].copy_from_slice(&(units.len() as u32).to_le_bytes());
            record[24..24 + units.len()].copy_from_slice(&units);
            entry.extend(record);
        }
        if index + 1 < files.len() {
            let length = entry.len() as u32;
            entry[4..8].copy_from_slice(&length.to_le_bytes());
        }
        bytes.extend(entry);
    }
    bytes
}

#[test]
fn file_layout_names_only_files_with_several_and_never_their_dos_aliases() {
    use super::parse_layout;
    const PRIMARY: u32 = 1;
    const DOS: u32 = 2;
    let bytes = layout(&[
        // One name and its 8.3 alias: a single name.
        (
            5,
            &[(PRIMARY, 1, "Long name.txt"), (DOS, 1, "LONGNA~1.TXT")],
        ),
        // A name that is its own 8.3 form.
        (6, &[(PRIMARY | DOS, 1, "a.txt")]),
        // A hard link: a second name in another directory.
        (
            7,
            &[
                (PRIMARY, 1, "Linked file.txt"),
                (DOS, 1, "LINKED~1.TXT"),
                (0, 2, "other.txt"),
            ],
        ),
        (8, &[]),
    ]);
    let mut names = Vec::new();
    assert_eq!(parse_layout(&bytes, &mut names).unwrap(), 4);
    let names: Vec<_> = names
        .iter()
        .map(|record| {
            (
                record.file_reference_number,
                record.parent_file_reference_number,
                record.name.as_str(),
            )
        })
        .collect();
    assert_eq!(names, vec![(7, 1, "Linked file.txt"), (7, 2, "other.txt")]);
}

#[test]
fn rejects_a_file_layout_name_past_the_buffer() {
    use super::parse_layout;
    let mut bytes = layout(&[(7, &[(1, 1, "a.txt"), (0, 2, "b.txt")])]);
    // The first name's length, made larger than the buffer.
    bytes[16 + 40 + 16..16 + 40 + 20].copy_from_slice(&4096u32.to_le_bytes());
    assert!(parse_layout(&bytes, &mut Vec::new()).is_err());
    let mut bytes = layout(&[(7, &[(1, 1, "a.txt")])]);
    bytes[4..8].copy_from_slice(&4096u32.to_le_bytes());
    assert!(parse_layout(&bytes, &mut Vec::new()).is_err());
}

#[test]
fn keeps_a_record_with_an_unpaired_surrogate_name() {
    let mut bytes = sample();
    // Replace the first UTF-16 unit of "a.txt" with a lone surrogate.
    bytes[V2_HEADER..V2_HEADER + 2].copy_from_slice(&0xD800u16.to_le_bytes());
    let records = parse_records(&bytes).unwrap();
    assert_eq!(records.len(), 1);
    assert!(!records[0].name_is_unicode);
    assert_eq!(records[0].name, "\u{FFFD}.txt");
    assert_eq!(records[0].id, 22);
}

#[test]
fn resolves_a_directory_path_from_its_file_reference() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("compass-frn-{nonce}"));
    std::fs::create_dir(&dir).unwrap();
    let result = (|| -> anyhow::Result<std::path::PathBuf> {
        let id = super::file_reference(super::open_path(&dir)?.0)?;
        super::path_from_file_reference(&dir, id)
    })();
    let expected = std::fs::canonicalize(&dir).unwrap();
    std::fs::remove_dir(&dir).unwrap();
    let expected = expected.to_string_lossy();
    let expected = expected.strip_prefix(r"\\?\").unwrap_or(&expected);
    assert_eq!(
        compass_core::path_identity_key(&result.unwrap().to_string_lossy()),
        compass_core::path_identity_key(expected)
    );
}

#[test]
fn a_cursor_continues_only_within_the_records_its_journal_still_holds() {
    use crate::{UsnCursor, UsnJournal};
    let journal = UsnJournal {
        journal_id: 7,
        first_usn: 1_000,
        next_usn: 5_000,
    };
    let at = |journal_id, next_usn| UsnCursor {
        journal_id,
        next_usn,
    };
    assert!(journal.continues(&at(7, 1_000)));
    assert!(journal.continues(&at(7, 3_000)));
    // Nothing new since: still a valid place to wait.
    assert!(journal.continues(&at(7, 5_000)));
    // Records after the cursor were discarded.
    assert!(!journal.continues(&at(7, 999)));
    // The journal was deleted and recreated.
    assert!(!journal.continues(&at(8, 3_000)));
    // A cursor from the future: this journal started over.
    assert!(!journal.continues(&at(7, 5_001)));
}

#[test]
fn fsctl_codes_match_the_windows_sdk() {
    assert_eq!(super::FSCTL_ENUM_USN_DATA, 0x0009_00B3);
    assert_eq!(super::FSCTL_READ_USN_JOURNAL, 0x0009_00BB);
    assert_eq!(super::FSCTL_QUERY_USN_JOURNAL, 0x0009_00F4);
    assert_eq!(super::FSCTL_CREATE_USN_JOURNAL, 0x0009_00E7);
    assert_eq!(std::mem::size_of::<super::CreateJournalData>(), 16);
    assert_eq!(super::FSCTL_READ_FILE_USN_DATA, 0x0009_00EB);
    assert_eq!(super::FSCTL_QUERY_FILE_LAYOUT, 0x0009_0277);
    assert_eq!(std::mem::size_of::<super::QueryFileLayoutInput>(), 32);
}

#[test]
fn unknown_file_reference_is_an_error() {
    assert!(super::path_from_file_reference(&std::env::temp_dir(), 0x0000_ffff_ffff_fff0).is_err());
}

fn system_drive_root() -> std::path::PathBuf {
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    std::path::PathBuf::from(format!("{}\\", drive.trim_end_matches('\\')))
}

#[test]
fn logical_drives_lists_the_system_drive_as_fixed() {
    let root = system_drive_root();
    let drives = crate::logical_drives().unwrap();
    let system = drives
        .iter()
        .find(|drive| {
            drive
                .root
                .to_string_lossy()
                .eq_ignore_ascii_case(&root.to_string_lossy())
        })
        .unwrap_or_else(|| panic!("{} is not in {drives:?}", root.display()));
    assert_eq!(system.kind, crate::DriveKind::Fixed);
    let roots: Vec<_> = drives.iter().map(|drive| drive.root.clone()).collect();
    let mut sorted = roots.clone();
    sorted.sort();
    assert_eq!(roots, sorted, "drives are in letter order");
}

#[test]
fn discovered_roots_are_the_fixed_drives() {
    let expected: Vec<_> = crate::logical_drives()
        .unwrap()
        .into_iter()
        .filter(|drive| drive.kind == crate::DriveKind::Fixed)
        .map(|drive| drive.root)
        .collect();
    assert_eq!(crate::discover_roots(), expected);
}

#[test]
fn a_volume_identity_has_a_guid_and_the_root_id() {
    let root = system_drive_root();
    let identity = crate::volume_identity(&root, false).unwrap();
    let guid = identity.guid.expect("the system volume has a GUID name");
    assert!(guid.starts_with(r"\\?\Volume{"), "{guid}");
    assert_eq!(
        identity.root_id,
        crate::file_reference_number(&root).unwrap()
    );
    assert_eq!(
        identity.journal,
        crate::JournalState::Unknown("not queried".to_string())
    );
}

#[test]
fn the_identity_of_an_unassigned_letter_is_an_error() {
    let assigned = crate::logical_drives().unwrap();
    let letter = ('D'..='Z')
        .rev()
        .find(|letter| {
            let root = format!("{letter}:\\");
            !assigned
                .iter()
                .any(|drive| drive.root.as_os_str() == root.as_str())
        })
        .expect("a free drive letter");
    let root = std::path::PathBuf::from(format!("{letter}:\\"));
    assert!(crate::volume_identity(&root, false).is_err());
    // Nothing is there, which is evidence, not a failed probe.
    assert_eq!(crate::mount(&root, false), crate::Mount::Absent);
    assert_eq!(super::mount_error_state(&root, 21), crate::Mount::Absent);
    assert!(matches!(
        super::mount_error_state(&root, 5),
        crate::Mount::Unknown(_)
    ));
}

#[test]
fn journal_failures_are_absent_only_when_they_say_there_is_no_journal() {
    use crate::JournalState::{Absent, Unknown};
    for code in [1, 50, 1178, 1179] {
        assert_eq!(super::journal_error_state(code), Absent, "{code}");
    }
    // ERROR_ACCESS_DENIED: not elevated.
    assert!(matches!(super::journal_error_state(5), Unknown(_)));
}

#[test]
fn journal_sizes_are_read_after_the_id_and_the_usns() {
    let mut data = vec![0u8; 80];
    data[40..48].copy_from_slice(&(2u64 << 20).to_le_bytes());
    data[48..56].copy_from_slice(&(512u64 << 10).to_le_bytes());
    assert_eq!(
        super::parse_sizes(&data).unwrap(),
        crate::JournalSizes {
            maximum: 2 << 20,
            allocation_delta: 512 << 10,
        }
    );
    assert!(super::parse_sizes(&data[..48]).is_err());
}

/// The label the VM harness gives the disposable volume of
/// `a_missing_journal_is_created_on_the_volume_named_only`.
const DISPOSABLE_LABEL: &str = "COMPASS-J95";

/// Run on the test VM against a freshly formatted NTFS volume
/// labelled `COMPASS-J95`, named by its GUID path in
/// `COMPASS_TEST_JOURNAL_VOLUME` (a letter is refused). It deletes
/// no journal: it refuses to run unless the volume has none, and
/// leaves the one it creates.
#[test]
#[ignore = "requires an administrator and a fresh disposable NTFS volume (see the doc)"]
fn a_missing_journal_is_created_on_the_volume_named_only() {
    use crate::JournalCreation::{Created, Existing, Refused, Withdrawn};
    let guid = std::env::var("COMPASS_TEST_JOURNAL_VOLUME")
        .expect("COMPASS_TEST_JOURNAL_VOLUME names the disposable volume");
    let (device, _) = crate::volume_device(&guid).expect("a volume GUID path");
    let volume =
        super::open_handle(&device, super::GENERIC_READ, super::FILE_ATTRIBUTE_NORMAL).unwrap();
    let facts = super::volume_facts(volume.0).unwrap();
    assert_eq!(facts.label, DISPOSABLE_LABEL, "not the disposable volume");
    let absent = || {
        super::query_journal_data(volume.0)
            .is_err_and(|code| code as i32 == super::ERROR_JOURNAL_NOT_ACTIVE)
    };
    assert!(
        absent(),
        "the disposable volume must start without a journal"
    );
    const MIB: u64 = 1 << 20;
    // Another volume's serial: nothing is done.
    let other = facts.serial ^ 1;
    let go = || true;
    assert!(matches!(
        crate::create_usn_journal(&guid, other, 32 * MIB, 8 * MIB, &go).unwrap(),
        Refused(_)
    ));
    assert!(absent());
    // Withdrawn by the caller after the volume's own query said
    // there is none: nothing is done.
    let asked = std::cell::Cell::new(false);
    let withdraw = || {
        asked.set(true);
        false
    };
    assert_eq!(
        crate::create_usn_journal(&guid, facts.serial, 32 * MIB, 8 * MIB, &withdraw).unwrap(),
        Withdrawn
    );
    assert!(asked.get());
    assert!(absent());
    let created = crate::create_usn_journal(&guid, facts.serial, 32 * MIB, 8 * MIB, &go);
    let Ok(Created(Ok(sizes))) = created else {
        panic!("{created:?}");
    };
    assert!(sizes.maximum > 0 && sizes.allocation_delta > 0, "{sizes:?}");
    // An active journal is left as it is, whatever is asked.
    assert_eq!(
        crate::create_usn_journal(&guid, facts.serial, 16 * MIB, 4 * MIB, &go).unwrap(),
        Existing
    );
    let now = super::parse_sizes(&super::query_journal_data(volume.0).unwrap()).unwrap();
    assert_eq!(now, sizes);
}

#[test]
#[ignore = "requires an administrator and a local NTFS system drive"]
fn a_volume_identity_reports_the_active_journal() {
    let root = system_drive_root();
    let journal = crate::query_usn_journal(&root).unwrap();
    let identity = crate::volume_identity(&root, true).unwrap();
    assert_eq!(
        identity.journal,
        crate::JournalState::Active(journal.journal_id)
    );
}

#[test]
#[ignore = "requires an administrator and a local NTFS temporary directory"]
fn live_ntfs_layout_names_every_hard_link() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("compass-layout-{nonce}"));
    let (one, two) = (root.join("one"), root.join("two"));
    std::fs::create_dir_all(&one).unwrap();
    std::fs::create_dir_all(&two).unwrap();
    // A long name, which gets an 8.3 alias where those are made.
    let first = one.join(format!("first name {nonce}.txt"));
    let linked = two.join(format!("second name {nonce}.txt"));
    let single = one.join(format!("single {nonce}.txt"));
    std::fs::write(&first, "x").unwrap();
    std::fs::hard_link(&first, &linked).unwrap();
    std::fs::write(&single, "y").unwrap();
    let result = (|| -> anyhow::Result<()> {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let names = crate::enumerate_linked_names(&root, &cancel)?;
        let id = crate::file_reference_number(&first)?;
        let mut found: Vec<(u64, String)> = names
            .iter()
            .filter(|record| record.file_reference_number == id)
            .map(|record| (record.parent_file_reference_number, record.name.clone()))
            .collect();
        found.sort();
        let mut expected = vec![
            (crate::file_reference_number(&one)?, file_name(&first)),
            (crate::file_reference_number(&two)?, file_name(&linked)),
        ];
        expected.sort();
        anyhow::ensure!(found == expected, "names {found:?}, expected {expected:?}");
        let single_id = crate::file_reference_number(&single)?;
        anyhow::ensure!(
            !names
                .iter()
                .any(|record| record.file_reference_number == single_id),
            "a file with one name was reported"
        );
        Ok(())
    })();
    std::fs::remove_dir_all(&root).unwrap();
    result.unwrap();
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name().unwrap().to_string_lossy().into_owned()
}

/// A buffer of journal records ends wherever the records fill it,
/// so it can end between the two records of a rename (issue #96).
/// Renames with long names fill some twenty buffers; a boundary
/// falls after an old-name record about once in three.
#[test]
#[ignore = "requires an administrator and a local NTFS temporary directory"]
fn live_journal_buffer_can_end_inside_a_rename() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("compass-split-{nonce}"));
    std::fs::create_dir_all(&root).unwrap();
    let result = (|| -> anyhow::Result<()> {
        let start = crate::query_usn_cursor(&root)?;
        let padding = "n".repeat(150);
        let mut current = root.join(format!("{padding}-0"));
        std::fs::write(&current, "x")?;
        let id = crate::file_reference_number(&current)?;
        for step in 1..=20_000 {
            let next = root.join(format!("{padding}-{step}"));
            std::fs::rename(&current, &next)?;
            current = next;
        }
        let end = crate::query_usn_cursor(&root)?;
        let mut cursor = start;
        let (mut buffers, mut splits) = (0, 0);
        let mut ended_on_old_name = false;
        while cursor.next_usn < end.next_usn {
            let changes = crate::replay_usn_journal(&root, &mut cursor)?;
            buffers += 1;
            let ours: Vec<_> = changes
                .iter()
                .filter(|change| change.file_reference_number == id)
                .collect();
            if ended_on_old_name
                && ours
                    .first()
                    .is_some_and(|change| change.reason & crate::usn_reason::RENAME_NEW_NAME != 0)
            {
                splits += 1;
            }
            ended_on_old_name = ours.last().is_some_and(|change| {
                change.reason & crate::usn_reason::RENAME_OLD_NAME != 0
                    && change.reason & crate::usn_reason::RENAME_NEW_NAME == 0
            });
        }
        eprintln!("{buffers} buffers, {splits} ended inside a rename");
        anyhow::ensure!(splits > 0, "no buffer of {buffers} ended inside a rename");
        Ok(())
    })();
    std::fs::remove_dir_all(&root).unwrap();
    result.unwrap();
}

#[test]
#[ignore = "requires an administrator and a local NTFS temporary directory"]
fn live_ntfs_enumeration_and_journal() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("compass-usn-{nonce}"));
    std::fs::create_dir(&root).unwrap();
    let first_name = format!("probe-{nonce}.txt");
    let second_name = format!("renamed-{nonce}.txt");
    let first = root.join(&first_name);
    let second = root.join(&second_name);
    let result = (|| -> anyhow::Result<()> {
        let mut cursor = crate::query_usn_cursor(&root)?;
        std::fs::write(&first, b"probe")?;
        let entries = super::enumerate_ntfs_with_ids(&root)?;
        anyhow::ensure!(
            entries
                .iter()
                .any(|item| item.entry.name == first_name && item.entry.size.is_none()),
            "file missing from name-only seed"
        );
        std::fs::rename(&first, &second)?;
        std::fs::remove_file(&second)?;
        let target = crate::query_usn_cursor(&root)?.next_usn;
        let mut reasons = 0u32;
        for _ in 0..1024 {
            for event in super::replay_usn_journal(&root, &mut cursor)? {
                if event.name == first_name || event.name == second_name {
                    reasons |= event.reason;
                }
            }
            if cursor.next_usn >= target {
                break;
            }
        }
        let expected = crate::usn_reason::FILE_CREATE
            | crate::usn_reason::FILE_DELETE
            | crate::usn_reason::RENAME_NEW_NAME;
        anyhow::ensure!(
            reasons & expected == expected,
            "journal missed expected create/rename/delete events: {reasons:x}"
        );
        Ok(())
    })();
    let _ = std::fs::remove_file(first);
    let _ = std::fs::remove_file(second);
    std::fs::remove_dir(root).unwrap();
    result.unwrap();
}
