use super::{journal_not_active, volume_device, UsnQueryError};

#[test]
fn a_volume_to_change_is_named_only_by_its_guid_path() {
    let guid = "\\\\?\\Volume{6c97f9a4-0000-0000-0000-100000000000}\\";
    assert_eq!(
        volume_device(guid).unwrap(),
        (
            "\\\\?\\Volume{6c97f9a4-0000-0000-0000-100000000000}".to_string(),
            guid.to_string()
        )
    );
    // As `Fingerprint` keeps it, in lower case.
    assert_eq!(
        volume_device(&guid.to_lowercase()).unwrap().1,
        "\\\\?\\Volume{6c97f9a4-0000-0000-0000-100000000000}\\"
    );
    for not_a_guid in [
        "E:\\",
        "E:",
        "\\\\.\\E:",
        "\\\\?\\E:\\",
        "C:\\mnt\\vol\\",
        "\\\\?\\Volume{6c97f9a4-0000-0000-0000-100000000000}",
        "\\\\?\\Volume{6c97f9a4-0000-0000-0000-100000000000}\\folder\\",
        "\\\\?\\Volume{6c97f9a4-0000-0000-0000-10000000000}\\",
        "\\\\?\\Volume{6c97f9a4-0000-0000-0000-10000000000g}\\",
        "\\\\?\\Volume{6c97f9a400000000000010000000000000}\\",
        "",
    ] {
        assert!(volume_device(not_a_guid).is_err(), "{not_a_guid}");
    }
}

#[test]
fn only_a_journal_not_active_is_one_to_create() {
    let query = |code| anyhow::Error::new(UsnQueryError { code });
    assert!(journal_not_active(&query(1179)));
    assert!(journal_not_active(
        &query(1179).context("query the journal of E:\\")
    ));
    // Being deleted, access denied, not supported.
    for code in [1178, 5, 1, 50] {
        assert!(!journal_not_active(&query(code)), "{code}");
    }
    // The volume could not be opened: no query was made.
    assert!(!journal_not_active(&anyhow::anyhow!(
        "open volume for E:\\: Win32 error 1179"
    )));
    assert_eq!(
        query(1179).to_string(),
        "FSCTL_QUERY_USN_JOURNAL failed with Win32 error 1179"
    );
}
