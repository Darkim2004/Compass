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
    assert_eq!(crate::mount(&root, false), crate::Mount::Absent);
    assert_eq!(super::mount_error_state(&root, 21), crate::Mount::Absent);
}

#[test]
fn only_a_denied_open_is_told_as_denied() {
    const ACCESS_DENIED: u32 = 5;
    const SHARING_VIOLATION: u32 = 32;
    const IO_DEVICE: u32 = 1117;
    const FVE_LOCKED_VOLUME: u32 = 0x8031_0000;
    let denied = |mount| match mount {
        crate::Mount::Unknown { denied, .. } => denied,
        other => panic!("{other:?}"),
    };
    let root = std::path::Path::new("G:\\");
    assert!(denied(super::mount_error_state(root, ACCESS_DENIED)));
    for other in [SHARING_VIOLATION, IO_DEVICE, FVE_LOCKED_VOLUME] {
        assert!(!denied(super::mount_error_state(root, other)), "{other}");
    }
    assert!(!denied(crate::Mount::unread(&anyhow::anyhow!("no serial"))));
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
