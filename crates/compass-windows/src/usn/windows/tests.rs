use super::{parse_records, V2_HEADER};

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

#[test]
fn keeps_a_record_with_an_unpaired_surrogate_name() {
    let mut bytes = sample();
    bytes[V2_HEADER..V2_HEADER + 2].copy_from_slice(&0xD800u16.to_le_bytes());
    let records = parse_records(&bytes).unwrap();
    assert_eq!(records.len(), 1);
    assert!(!records[0].name_is_unicode);
    assert_eq!(records[0].name, "\u{FFFD}.txt");
    assert_eq!(records[0].id, 22);
}

#[test]
fn journal_failures_are_absent_only_when_they_say_there_is_no_journal() {
    use crate::JournalState::{Absent, Unknown};
    for code in [1, 50, 1178, 1179] {
        assert_eq!(super::journal_error_state(code), Absent, "{code}");
    }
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

const DISPOSABLE_LABEL: &str = "COMPASS-J95";

#[test]
#[ignore = "requires an administrator and a fresh disposable NTFS volume (see the doc)"]
fn a_missing_journal_is_created_on_the_volume_named_only() {
    use crate::JournalCreation::{Created, Existing, Refused, Withdrawn};
    let guid = std::env::var("COMPASS_TEST_JOURNAL_VOLUME")
        .expect("COMPASS_TEST_JOURNAL_VOLUME names the disposable volume");
    let (device, _) = crate::volume_device(&guid).expect("a volume GUID path");
    let volume = crate::ffi::open_handle(
        &device,
        crate::ffi::GENERIC_READ,
        crate::ffi::FILE_ATTRIBUTE_NORMAL,
    )
    .unwrap();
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
    let other = facts.serial ^ 1;
    let go = || true;
    assert!(matches!(
        crate::create_usn_journal(&guid, other, 32 * MIB, 8 * MIB, &go).unwrap(),
        Refused(_)
    ));
    assert!(absent());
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
    assert_eq!(
        crate::create_usn_journal(&guid, facts.serial, 16 * MIB, 4 * MIB, &go).unwrap(),
        Existing
    );
    let now = super::parse_sizes(&super::query_journal_data(volume.0).unwrap()).unwrap();
    assert_eq!(now, sizes);
}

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
        let entries = crate::enumerate_ntfs_with_ids(&root)?;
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
