use super::*;
use crate::test_support::name_that_is_not_unicode;
use compass_core::{native, Entry};

fn everything(shared: &SharedState) -> BTreeMap<String, Entry> {
    let request = SearchRequest {
        kind: "any".into(),
        ..SearchRequest::default()
    };
    let found = shared.read().unwrap().query(&request).unwrap().entries;
    let by_path = |mut entry: Entry| {
        // Windows tells the date of a folder late, whatever its name.
        entry.modified = entry.modified.filter(|_| !entry.is_dir);
        (entry.path.clone(), entry)
    };
    found.into_iter().map(by_path).collect()
}

type Step<'a> = (
    &'a str,
    &'a dyn Fn() -> std::io::Result<()>,
    Option<&'a Path>,
);

fn follow_every_kind_of_change() -> Scanner {
    let temp = TempDir::new();
    let name = name_that_is_not_unicode();
    let root = temp.0.join(&name);
    let folder = root.join(&name);
    std::fs::create_dir_all(folder.join("inner")).unwrap();
    let roots = vec![native::text_path(&root)];
    let (mut scanner, shared) = watched_scanner(roots, temp.0.join("data"), |_| false);
    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();

    let file = folder.join(&name);
    let moved = folder.join("inner").join(&name);
    let with_folder = root.join("good/inner").join(&name);
    let steps: [Step; 7] = [
        ("made", &|| std::fs::write(&file, "x"), Some(&file)),
        ("changed", &|| std::fs::write(&file, "longer"), Some(&file)),
        (
            "renamed to a Unicode name",
            &|| std::fs::rename(&file, folder.join("good.txt")),
            None,
        ),
        (
            "moved and renamed back",
            &|| std::fs::rename(folder.join("good.txt"), &moved),
            Some(&moved),
        ),
        (
            "its folder renamed",
            &|| std::fs::rename(&folder, root.join("good")),
            Some(&with_folder),
        ),
        (
            "its folder renamed back",
            &|| std::fs::rename(root.join("good"), &folder),
            Some(&moved),
        ),
        ("removed", &|| std::fs::remove_file(&moved), None),
    ];
    for (what, change, now) in steps {
        change().unwrap();
        follow_until_quiet(&mut scanner);
        let followed = everything(&shared);
        let named = followed.values().filter(|entry| !entry.is_dir);
        let named = named.map(|entry| native::path(Path::new(&entry.path)).into_owned());
        let named: Vec<PathBuf> = named.filter(|path| path.ends_with(&name)).collect();
        assert_eq!(
            named,
            now.map(Path::to_path_buf).into_iter().collect::<Vec<_>>(),
            "{what}"
        );
        scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
        assert_eq!(everything(&shared), followed, "{what}, then scanned again");
    }
    scanner
}

#[test]
fn a_name_that_is_not_unicode_is_followed_as_a_scan_reads_it() {
    follow_every_kind_of_change();
}

#[cfg(not(windows))]
#[test]
#[ignore = "requires root and a temporary folder on ext4, XFS or btrfs"]
fn as_root_a_name_that_is_not_unicode_is_followed_with_the_whole_disk() {
    let scanner = follow_every_kind_of_change();
    assert_eq!(scanner.due(&[]), None, "it needs no walk every 15 minutes");
}
