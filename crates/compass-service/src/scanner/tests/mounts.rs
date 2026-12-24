use super::*;
use crate::platform::Mounts;

fn mounts_with(point: &Path) -> Mounts {
    let table = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
    let more = format!("99999 1 0:999 / {} rw - tmpfs none rw\n", point.display());
    Mounts::parse((table + &more).as_bytes())
}

#[test]
fn a_folder_that_something_was_unmounted_from_is_read_and_no_other() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(root.join("point")).unwrap();
    // Not watched, so that only what was mounted there can have it read.
    let (mut scanner, shared) = watched_scanner(vec![root.clone()], temp.0.join("data"), |_| true);
    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
    std::fs::write(root.join("point/uncovered.txt"), "x").unwrap();
    std::fs::write(root.join("elsewhere.txt"), "x").unwrap();

    let mut scan = None;
    scanner.follow_mounts(&mut Vec::new(), &mut scan);
    assert_eq!(scan, None);
    assert_eq!(count(&shared, "uncovered.txt"), 0, "nothing has changed");

    let before = mounts_with(&root.join("point"));
    scanner.attached.last_mounts(before);
    scanner.follow_mounts(&mut Vec::new(), &mut scan);
    assert_eq!(scan, None);
    assert_eq!(count(&shared, "uncovered.txt"), 1);
    assert_eq!(count(&shared, "elsewhere.txt"), 0);
}

#[test]
fn a_root_that_something_is_mounted_on_or_above_is_scanned() {
    let temp = TempDir::new();
    let (inside, outside) = (temp.0.join("disk/photos"), temp.0.join("other"));
    for folder in [&inside, &outside] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let roots = vec![inside.clone(), outside];
    let (mut scanner, _shared) = watched_scanner(roots, temp.0.join("data"), |_| true);
    for point in [&inside, &temp.0.join("disk")] {
        let mut scan = None;
        scanner.attached.last_mounts(mounts_with(point));
        scanner.follow_mounts(&mut Vec::new(), &mut scan);
        let expected = BTreeSet::from([identity(&inside)]);
        assert_eq!(scan, Some(Plan::Units(expected)), "{}", point.display());
    }
}

#[test]
fn a_default_disk_arrives_and_leaves_in_silence() {
    let temp = TempDir::new();
    let (first, second) = (temp.0.join("first"), temp.0.join("second"));
    for (disk, file) in [(&first, "first.txt"), (&second, "second.txt")] {
        std::fs::create_dir_all(disk).unwrap();
        std::fs::write(disk.join(file), "x").unwrap();
    }
    let (mut scanner, shared) =
        watched_scanner(vec![first.clone()], temp.0.join("data"), |_| false);
    scanner.attached.found_automatically();
    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();

    let mut scan = None;
    let both = [first.clone(), second.clone()];
    scanner.follow_disks(&both, &mut Vec::new(), &mut scan);
    let arrived = Plan::Units(BTreeSet::from([identity(&second)]));
    assert_eq!(scan, Some(arrived.clone()));
    assert!(!shared.read().unwrap().status().complete);
    scanner.rebuild(arrived, Vec::new(), None).unwrap();
    assert_eq!(
        found_complete(&shared, &["first.txt", "second.txt"]),
        [1, 1]
    );
    assert!(scanner.watches.is_watched(&second));

    let mut scan = None;
    scanner.follow_disks(&both[1..], &mut Vec::new(), &mut scan);
    assert_eq!(scan, None);
    assert_eq!(
        found_complete(&shared, &["first.txt", "second.txt"]),
        [0, 1]
    );
    assert!(!scanner.watches.is_watched(&first));
}

fn count(shared: &SharedState, name: &str) -> usize {
    let request = SearchRequest {
        query: Some(name.into()),
        ..SearchRequest::default()
    };
    let response = shared.read().unwrap().query(&request);
    response.unwrap().entries.len()
}
