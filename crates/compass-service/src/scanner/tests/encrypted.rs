use super::*;
use crate::delta::Delta;
use compass_windows::{EncryptedFolder, FolderKey};

const KEY: FolderKey = FolderKey([7; 16]);

fn unit(root: &str) -> Unit {
    units_of(&[PathBuf::from(root)]).remove(0)
}

fn found<P: AsRef<Path>>(folders: &[(P, bool)]) -> Delta {
    let mut delta = Delta::default();
    let folders = folders.iter().map(|(path, unlocked)| EncryptedFolder {
        path: path.as_ref().to_path_buf(),
        key: KEY,
        unlocked: *unlocked,
    });
    delta.encrypted.extend(folders);
    delta
}

fn count(shared: &SharedState, name: &str) -> usize {
    let request = SearchRequest {
        query: Some(name.into()),
        ..SearchRequest::default()
    };
    let response = shared.read().unwrap().query(&request);
    response.unwrap().entries.len()
}

fn with_a_folder(refuse_watch: bool) -> (TempDir, Scanner, SharedState, PathBuf) {
    let temp = TempDir::new();
    let folder = temp.0.join("root/home");
    std::fs::create_dir_all(&folder).unwrap();
    let roots = vec![temp.0.join("root")];
    let (mut scanner, shared) = watched_scanner(roots, temp.0.join("data"), move |_| refuse_watch);
    scanner.rebuild(Plan::All, Vec::new(), None).unwrap();
    (temp, scanner, shared, folder)
}

#[test]
fn what_a_locked_folder_holds_is_hidden_and_the_folder_is_not() {
    let (disk, other) = (unit("/disk"), unit("/disk/home/other"));
    let mut folders = EncryptedFolders::default();
    let found_here = &mut found(&[("/disk/home", false), ("/disk/open", true)]);
    folders.read(&disk, found_here);
    let hides = |unit: &Unit, path: &str| folders.hides(&unit.key, Path::new(path));
    assert!(hides(&disk, "/disk/home/name") && hides(&disk, "/disk/home/a/b"));
    assert!(!hides(&disk, "/disk/home") && !hides(&disk, "/disk/homes/name"));
    assert!(!hides(&disk, "/disk/open/name"));
    assert!(!hides(&other, "/disk/home/other/name"), "a disk of its own");
}

#[test]
fn a_folder_is_known_as_it_was_when_it_was_last_read() {
    let disk = unit("/disk");
    let mut folders = EncryptedFolders::default();
    folders.read(&disk, &mut found(&[("/disk/a", true), ("/disk/b", true)]));
    folders.read(&disk, &mut found(&[("/disk/a/inside", false)]));
    assert!(!folders.hides(&disk.key, Path::new("/disk/a/inside/name")));

    let mut again = found(&[("/disk/a", false)]);
    again.rescanned(Path::new("/disk/a"));
    folders.read(&disk, &mut again);
    assert!(folders.hides(&disk.key, Path::new("/disk/a/name")));
    assert!(folders.knows(&disk.key, Path::new("/disk/b/name")));

    let mut removed = Delta::default();
    removed.remove(Path::new("/disk/b"));
    folders.read(&disk, &mut removed);
    assert!(!folders.knows(&disk.key, Path::new("/disk/b/name")));
}

#[test]
fn a_disk_whose_folder_was_unlocked_is_scanned_once_and_watched_again() {
    for refuse_watch in [true, false] {
        let (_temp, mut scanner, shared, home) = with_a_folder(refuse_watch);
        let unit = scanner.units[0].clone();
        scanner.encrypted.read(&unit, &mut found(&[(&home, false)]));
        std::fs::write(home.join("letter.txt"), "x").unwrap();
        let mut scan = None;
        scanner.follow_locks_as(&mut scan, |_, _| None);
        scanner.follow_locks_as(&mut scan, |_, _| Some(false));
        assert_eq!(scan, None, "nothing was unlocked");

        scanner.follow_locks_as(&mut scan, |_, key| Some(*key == KEY));
        let root = &unit.roots[0];
        assert_eq!(
            scanner.watches.is_watched(root),
            scanner.watches.follows_the_disk(root),
            "a watch on its folders is given up"
        );
        scanner.hold_back(&mut scan);
        if let Some(plan) = scan.take() {
            scanner.rebuild(plan, Vec::new(), None).unwrap();
        }
        assert_eq!(count(&shared, "letter.txt"), 1);
        assert_eq!(scanner.watches.is_watched(&unit.roots[0]), !refuse_watch);
        scanner.follow_locks_as(&mut scan, |_, _| Some(true));
        assert_eq!(scan, None, "it is not scanned at every round");
        assert!(scanner.held.is_empty());
    }
}

#[test]
fn a_path_in_a_locked_folder_is_not_read_again() {
    let (_temp, mut scanner, shared, home) = with_a_folder(true);
    let unit = scanner.units[0].clone();
    let encoded = home.join("2jX36LhPnkn-T6uV");
    std::fs::write(&encoded, "x").unwrap();
    for (unlocked, rows) in [(false, 0), (true, 1)] {
        scanner.encrypted = EncryptedFolders::default();
        scanner
            .encrypted
            .read(&unit, &mut found(&[(&home, unlocked)]));
        scanner.read_again(&unit, std::iter::once(encoded.as_path()));
        assert_eq!(count(&shared, "2jX36LhPnkn-T6uV"), rows);
    }
}
