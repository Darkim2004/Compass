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

fn follow_until_quiet(scanner: &mut Scanner) {
    let mut quiet_since = Instant::now();
    while quiet_since.elapsed() < Duration::from_millis(300) {
        let mut scan = None;
        let (_, paths) = scanner.take_in(None, &mut Vec::new(), &mut scan);
        assert_eq!(scan, None, "the watch lost changes");
        if !paths.is_empty() {
            scanner.apply_watched(&paths);
            quiet_since = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn what_a_watch_reports_brings_the_index_to_what_is_on_disk() {
    use std::io::Write;

    let (_temp, mut scanner, shared) = scanned_with(&["before.txt", "old/deep/in.txt"], None);
    let root = scanner.units[0].roots[0].clone();
    let mut growing = std::fs::File::create(root.join("growing.txt")).unwrap();
    std::thread::scope(|scope| {
        let writer = scope.spawn(|| {
            for _ in 0..50 {
                growing.write_all(b"ten bytes.").unwrap();
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        std::fs::create_dir_all(root.join("new/deeper")).unwrap();
        std::fs::write(root.join("new/deeper/in.txt"), "").unwrap();
        std::fs::rename(root.join("old"), root.join("new/moved")).unwrap();
        std::fs::remove_file(root.join("before.txt")).unwrap();
        while !writer.is_finished() {
            follow_until_quiet(&mut scanner);
        }
    });
    follow_until_quiet(&mut scanner);
    assert_eq!(
        paths_under(&shared, &root),
        ["growing.txt", "new/deeper/in.txt", "new/moved/deep/in.txt"]
    );
    let request = SearchRequest {
        query: Some("growing.txt".into()),
        ..SearchRequest::default()
    };
    let found = shared.read().unwrap().query(&request).unwrap().entries;
    let metadata = std::fs::metadata(root.join("growing.txt")).unwrap();
    let modified = metadata.modified().unwrap();
    let modified = modified.duration_since(std::time::UNIX_EPOCH).unwrap();
    assert_eq!(found[0].size, Some(500));
    assert_eq!(found[0].modified, Some(modified.as_secs() as i64));
}
