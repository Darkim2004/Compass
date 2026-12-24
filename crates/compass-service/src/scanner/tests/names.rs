use super::*;

fn paths_under(shared: &SharedState, root: &Path) -> Vec<String> {
    let request = SearchRequest {
        under: Some(root.display().to_string()),
        kind: "file".into(),
        ..SearchRequest::default()
    };
    let found = shared.read().unwrap().query(&request).unwrap();
    let mut paths: Vec<String> = found
        .entries
        .iter()
        .map(|entry| {
            let below = Path::new(&entry.path).strip_prefix(root).unwrap();
            below.display().to_string()
        })
        .collect();
    paths.sort();
    paths
}

fn scanned_with(files: &[&str], excluded: Option<&str>) -> (TempDir, Scanner, SharedState) {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    for file in files {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "x").unwrap();
    }
    let excluded = excluded.map(|name| root.join(name));
    let (mut scanner, shared) = watched_scanner(vec![root], temp.0.join("data"), |_| false);
    scanner.coverage.exclusions.extend(excluded);
    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
    (temp, scanner, shared)
}

#[test]
fn names_that_differ_only_in_case_are_indexed_and_removed_apart() {
    let files = [
        "Case/a.txt",
        "README.txt",
        "Readme.txt",
        "a\\b/inner.txt",
        "case/a.txt",
        "x",
        "x\\",
    ];
    let (_temp, mut scanner, shared) = scanned_with(&files, None);
    let root = scanner.units[0].roots[0].clone();
    assert_eq!(paths_under(&shared, &root), files);
    assert_eq!(paths_under(&shared, &root.join("Case")), ["a.txt"]);

    let removed = [root.join("README.txt"), root.join("x"), root.join("case")];
    std::fs::remove_file(&removed[0]).unwrap();
    std::fs::remove_file(&removed[1]).unwrap();
    std::fs::remove_dir_all(&removed[2]).unwrap();
    scanner.apply_watched(&removed);
    let left = ["Case/a.txt", "Readme.txt", "a\\b/inner.txt", "x\\"];
    assert_eq!(paths_under(&shared, &root), left);
}

#[test]
fn an_excluded_folder_does_not_exclude_its_namesake() {
    let (_temp, mut scanner, shared) = scanned_with(&["Case/a.txt", "case/a.txt"], Some("Case"));
    let root = scanner.units[0].roots[0].clone();
    assert_eq!(paths_under(&shared, &root), ["case/a.txt"]);

    let added = [root.join("Case/b.txt"), root.join("case/b.txt")];
    for path in &added {
        std::fs::write(path, "x").unwrap();
    }
    scanner.apply_watched(&added);
    assert_eq!(paths_under(&shared, &root), ["case/a.txt", "case/b.txt"]);
}
