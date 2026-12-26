use super::names::{paths_under, scanned_with};
use super::*;
use std::fs;

fn sizes(shared: &SharedState, root: &Path) -> Vec<(String, u64)> {
    let request = SearchRequest {
        kind: "file".into(),
        ..SearchRequest::default()
    };
    let found = shared.read().unwrap().query(&request).unwrap().entries;
    let below = |path: &str| Path::new(path).strip_prefix(root).unwrap().to_owned();
    let mut sizes: Vec<(String, u64)> = found
        .iter()
        .map(|entry| {
            (
                below(&entry.path).display().to_string(),
                entry.size.unwrap(),
            )
        })
        .collect();
    sizes.sort();
    sizes
}

fn listed(sizes: &[(&str, u64)]) -> Vec<(String, u64)> {
    let owned = |&(path, size): &(&str, u64)| (path.to_owned(), size);
    sizes.iter().map(owned).collect()
}

fn a_write_through_one_name_reaches_the_others() -> (TempDir, Scanner) {
    let (temp, mut scanner, shared) = scanned_with(&["a.txt", "plain.txt"], None);
    let root = scanner.units[0].roots[0].clone();
    fs::create_dir(root.join("deep")).unwrap();
    fs::hard_link(root.join("a.txt"), root.join("deep/b.txt")).unwrap();
    follow_until_quiet(&mut scanner);
    fs::write(root.join("deep/b.txt"), [0; 5000]).unwrap();
    follow_until_quiet(&mut scanner);
    let written = [("a.txt", 5000), ("deep/b.txt", 5000), ("plain.txt", 1)];
    assert_eq!(sizes(&shared, &root), listed(&written));
    (temp, scanner)
}

#[test]
fn a_write_through_a_link_made_since_the_scan_reaches_the_first_name() {
    a_write_through_one_name_reaches_the_others();
}

#[test]
#[ignore = "requires root and a temporary folder on ext4, XFS or btrfs"]
fn as_root_a_write_through_a_link_made_since_the_scan_reaches_the_first_name() {
    let (_temp, scanner) = a_write_through_one_name_reaches_the_others();
    assert_eq!(scanner.due(&[]), None, "the disk is followed whole");
}

#[test]
fn names_that_went_or_that_are_left_out_do_not_come_with_a_write() {
    let (_temp, mut scanner, shared) = scanned_with(&["a.txt", "out/kept.txt"], Some("out"));
    let root = scanner.units[0].roots[0].clone();
    for name in ["b.txt", "c.txt", "d.txt", "out/e.txt"] {
        fs::hard_link(root.join("a.txt"), root.join(name)).unwrap();
    }
    scanner.apply_watched(&Changed::at(
        ["b.txt", "c.txt", "d.txt"].map(|name| root.join(name)),
    ));
    fs::write(root.join("a.txt"), [0; 5000]).unwrap();
    fs::remove_file(root.join("b.txt")).unwrap();
    fs::remove_file(root.join("c.txt")).unwrap();
    fs::create_dir(root.join("c.txt")).unwrap();
    scanner.apply_watched(&Changed::at([root.join("a.txt"), root.join("b.txt")]));
    assert_eq!(
        paths_under(&shared, &root),
        ["a.txt", "c.txt", "d.txt"],
        "a folder is told by an event of its own"
    );
    let state = shared.read().unwrap();
    assert!(state.status().conditions.is_empty());
    drop(state);
    assert!(sizes(&shared, &root).contains(&("d.txt".into(), 5000)));
}
