type LayoutName<'a> = (u32, u64, &'a str);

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
            let units = compass_core::native::units(name)
                .into_iter()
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
        (
            5,
            &[(PRIMARY, 1, "Long name.txt"), (DOS, 1, "LONGNA~1.TXT")],
        ),
        (6, &[(PRIMARY | DOS, 1, "a.txt")]),
        (
            7,
            &[
                (PRIMARY, 1, "Linked file.txt"),
                (DOS, 1, "LINKED~1.TXT"),
                (0, 2, "oth\u{10F0E9}r.txt"),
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
    assert_eq!(
        names,
        vec![(7, 1, "Linked file.txt"), (7, 2, "oth\u{10F0E9}r.txt")]
    );
}

#[test]
fn rejects_a_file_layout_name_past_the_buffer() {
    use super::parse_layout;
    let mut bytes = layout(&[(7, &[(1, 1, "a.txt"), (0, 2, "b.txt")])]);
    bytes[16 + 40 + 16..16 + 40 + 20].copy_from_slice(&4096u32.to_le_bytes());
    assert!(parse_layout(&bytes, &mut Vec::new()).is_err());
    let mut bytes = layout(&[(7, &[(1, 1, "a.txt")])]);
    bytes[4..8].copy_from_slice(&4096u32.to_le_bytes());
    assert!(parse_layout(&bytes, &mut Vec::new()).is_err());
}

#[test]
fn resolves_a_directory_path_from_its_file_reference() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    for not_unicode in ["", "\u{10F000}"] {
        let dir = std::env::temp_dir().join(format!("compass-frn-{nonce}{not_unicode}"));
        let native = crate::verbatim(&dir);
        std::fs::create_dir(&native).unwrap();
        let result = (|| -> anyhow::Result<std::path::PathBuf> {
            let id = crate::ffi::file_reference(crate::ffi::open_path(&dir)?.0)?;
            super::path_from_file_reference(&dir, id)
        })();
        let expected = std::fs::canonicalize(&native).unwrap();
        std::fs::remove_dir(&native).unwrap();
        let expected = compass_core::native::text(expected.as_os_str());
        let expected = expected.strip_prefix(r"\\?\").unwrap_or(&expected);
        assert_eq!(
            compass_core::path_identity_key(&result.unwrap().to_string_lossy()),
            compass_core::path_identity_key(expected)
        );
    }
}

#[test]
fn unknown_file_reference_is_an_error() {
    assert!(super::path_from_file_reference(&std::env::temp_dir(), 0x0000_ffff_ffff_fff0).is_err());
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
