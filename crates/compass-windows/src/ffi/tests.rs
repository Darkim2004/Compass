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
fn a_verbatim_path_keeps_every_name_as_it_is_spelled() {
    for (path, expected) in [
        (r"C:\", r"\\?\C:\"),
        (r"C:\a.\b \nul", r"\\?\C:\a.\b \nul"),
        ("C:/a/b.", r"\\?\C:\a\b."),
        (r"\\server\share\a.\b ", r"\\?\UNC\server\share\a.\b "),
        (r"\\?\C:\a.", r"\\?\C:\a."),
        (r"\\.\C:\a.", r"\\.\C:\a."),
        ("C:a.", "C:a."),
    ] {
        let verbatim = super::verbatim(std::path::Path::new(path));
        assert_eq!(verbatim.to_str(), Some(expected), "{path}");
    }
}
