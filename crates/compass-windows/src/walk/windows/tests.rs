use super::{FileStat, ListedDirectory, UNIX_EPOCH_FILETIME};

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
        (Some((8, 1, own)), Some(1)),
        (Some((9, 2, own)), Some(1)),
        (Some((9, 1, own)), None),
        (None, Some(1)),
    ] {
        let (entry, _) = listed().entry("C:\\r\\sub", 9, own, root_serial);
        assert_eq!(times(&entry), (Some(10), Some(10), 0x10), "{own:?}");
    }
}
