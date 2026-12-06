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
