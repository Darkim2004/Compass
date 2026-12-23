use super::{
    is_on_volume, is_share, list_directory, open_directory, utf16_name, FileStat, ListedDirectory,
    Listing, FILE_LIST_DIRECTORY, UNIX_EPOCH_FILETIME, WITHOUT_IDS, WITH_IDS,
};

#[test]
fn an_opened_folder_is_on_a_volume_only_when_its_path_starts_with_the_volumes_guid() {
    const VOLUME: &str = "\\\\?\\Volume{0a1b2c3d-0000-0000-0000-100000000000}\\";
    let on = |path: &str| is_on_volume(path, VOLUME);
    assert!(on(VOLUME));
    assert!(on(&format!("{}Users\\me", VOLUME.to_uppercase())));
    assert!(!on(
        "\\\\?\\Volume{0a1b2c3d-0000-0000-0000-200000000000}\\Users"
    ));
    assert!(!on("C:\\Users"));
    assert!(!on("\\\\?\\UNC\\server\\share"));
}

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
    let (entry, file) = listed().entry("C:\\r\\sub", Some(9), Some((9, 1, own)), Some(1));
    let (without_id, no_file) = listed().entry("C:\\r\\sub", None, Some((9, 1, own)), Some(1));
    assert_eq!((&without_id, no_file), (&entry, None));
    assert_eq!(times(&entry), (Some(20), Some(30), 0x12));
    assert_eq!(file, Some(crate::FileRef { id: 9, parent: 7 }));
    assert!(entry.is_dir && entry.size.is_none() && entry.name == "sub");
    for (own, root_serial) in [
        (Some((8, 1, own)), Some(1)),
        (Some((9, 2, own)), Some(1)),
        (Some((9, 1, own)), None),
        (None, Some(1)),
    ] {
        let (entry, _) = listed().entry("C:\\r\\sub", Some(9), own, root_serial);
        assert_eq!(times(&entry), (Some(10), Some(10), 0x10), "{own:?}");
    }
}

#[test]
fn only_a_root_written_as_a_share_is_opened_by_path() {
    for (root, share) in [
        (r"\\server\share", true),
        (r"\\?\UNC\server\share\folder", true),
        (r"C:\", false),
        (r"\\?\C:\folder", false),
    ] {
        assert_eq!(is_share(std::path::Path::new(root)), share, "{root}");
    }
}

#[test]
fn a_listing_without_ids_gives_the_same_rows_through_the_same_handle() {
    use std::fs;

    let root = std::env::temp_dir().join(format!("compass-windows-listing-{}", std::process::id()));
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("a.txt"), "12345").unwrap();
    for file in 0..600 {
        fs::write(root.join(format!("{file:03}-{}.txt", "n".repeat(100))), "").unwrap();
    }
    let linked = std::process::Command::new("cmd.exe")
        .args(["/C", "mklink", "/J"])
        .arg(root.join("junction"))
        .arg(root.join("sub"))
        .output();
    let handle = open_directory(&root, FILE_LIST_DIRECTORY).unwrap();
    let rows = |listing: &Listing| {
        let mut rows = Vec::new();
        let mut ids = 0;
        let listed = list_directory(&handle, listing, &mut [0u64; 8 * 1024], &mut |listed| {
            ids += usize::from(listed.id.is_some());
            rows.push((
                listed.name.to_vec(),
                (listed.attributes, listed.reparse_tag, listed.size),
                (listed.created, listed.modified),
            ));
            true
        });
        assert!(matches!(listed, Ok(true)));
        (rows, ids)
    };
    let (with_ids, ids) = rows(&WITH_IDS);
    let (without_ids, no_ids) = rows(&WITHOUT_IDS);
    drop(handle);
    fs::remove_dir_all(&root).unwrap();
    assert!(linked.is_ok_and(|output| output.status.success()));
    assert_eq!(with_ids, without_ids);
    assert_eq!((ids, no_ids), (with_ids.len(), 0));
    assert_eq!(with_ids.len(), 2 + 1 + 600 + 2);
    assert!(with_ids
        .iter()
        .any(|(_, (_, tag, _), _)| *tag == 0xA000_0003));
}

#[test]
fn a_directory_whose_name_ends_in_a_dot_is_not_opened_as_its_twin() {
    use std::fs;
    use std::path::Path;

    let root = std::env::temp_dir().join(format!("compass-windows-twin-{}", std::process::id()));
    let (dotted, twin) = (root.join("folder."), root.join("folder"));
    for (folder, file) in [(&dotted, "dotted.txt"), (&twin, "twin.txt")] {
        let folder = crate::verbatim(folder);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join(file), "x").unwrap();
    }
    let files = |folder: &Path| {
        let handle = open_directory(folder, FILE_LIST_DIRECTORY).unwrap();
        let mut names = Vec::new();
        let listed = list_directory(&handle, &WITH_IDS, &mut [0u64; 1024], &mut |listed| {
            names.extend(utf16_name(listed.name));
            true
        });
        assert!(matches!(listed, Ok(true)));
        names.retain(|name| name.ends_with(".txt"));
        names
    };
    let listed = [files(&dotted), files(&twin)];
    fs::remove_dir_all(&root).unwrap();
    assert_eq!(listed, [["dotted.txt"], ["twin.txt"]]);
}
