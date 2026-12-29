use super::{subfolders, HeldRoot};
use crate::walk::tests::{set_mode, TempTree};
use crate::walk::{entry_from_metadata, scan, scan_below_root, scan_each, ScanResult};
use compass_core::condition::code;
use compass_core::{Access, Account, Reach};
use rustix::fs::{setxattr, XattrFlags};
use rustix::io::Errno;
use std::fs;
use std::mem::MaybeUninit;
use std::os::unix::fs::{symlink, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, UNIX_EPOCH};

fn below(root: &Path, start: &Path) -> ScanResult {
    scan_below_root(root, start, &[], &AtomicBool::new(false)).unwrap()
}

fn names(result: &ScanResult) -> Vec<&str> {
    let mut names: Vec<&str> = result.entries.iter().map(|e| e.name.as_str()).collect();
    names.sort_unstable();
    names
}

fn codes(result: &ScanResult) -> Vec<&str> {
    result.warnings.iter().map(|w| w.code.as_str()).collect()
}

#[test]
fn subfolders_listed_before_the_listing_fails_are_kept() {
    let temp = TempTree::new();
    let root = temp.path();
    let listed = || {
        fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
    };
    // Each file system lists in an order of its own, and something has to come before the failure.
    let is_not_first = |long: &PathBuf| {
        fs::create_dir(long).unwrap();
        fs::create_dir(long.with_extension("short")).unwrap();
        let is_first = listed().next().as_ref() == Some(long);
        if is_first {
            fs::remove_dir(long).unwrap();
        }
        !is_first
    };
    // The kernel refuses to list a name that the buffer cannot hold.
    let mut long = ('a'..='z').map(|letter| root.join(format!("{letter}.{}", "x".repeat(200))));
    let too_long = long.find(is_not_first).unwrap();
    let before: Vec<PathBuf> = listed().take_while(|path| *path != too_long).collect();
    assert!(!before.is_empty());
    let handle = HeldRoot::hold(root).unwrap().open_folder(root).unwrap();
    let mut found = Vec::new();
    let buffer = &mut [MaybeUninit::uninit(); 128];
    let failure = subfolders(root, &handle, &[], buffer, &mut found).unwrap_err();
    assert_eq!(Errno::from_io_error(&failure), Some(Errno::INVAL));
    assert_eq!(found, before);
}

#[test]
fn each_row_holds_what_the_standard_library_reads_of_its_path() {
    let temp = TempTree::new();
    let root = temp.path().join("root");
    fs::create_dir_all(root.join("folder")).unwrap();
    fs::write(root.join("file"), "12345").unwrap();
    fs::write(root.join(".hidden"), "").unwrap();
    fs::write(root.join("read-only"), "1").unwrap();
    set_mode(&root.join("read-only"), 0o444);
    symlink("folder", root.join("link")).unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(root.join("socket")).unwrap();
    fs::hard_link(root.join("file"), root.join("folder/other")).unwrap();
    let old = fs::File::create(root.join("old")).unwrap();
    old.set_modified(UNIX_EPOCH - Duration::from_millis(1_500))
        .unwrap();

    let result = scan(std::slice::from_ref(&root), &[]).unwrap();
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    assert_eq!(result.entries.len(), 9);
    for entry in &result.entries {
        let metadata = fs::symlink_metadata(&entry.path).unwrap();
        let expected = entry_from_metadata(entry.path.clone(), entry.name.clone(), &metadata);
        assert_eq!(entry, &expected);
    }
    let old = result.entries.iter().find(|e| e.name == "old").unwrap();
    assert_eq!(old.modified, Some(-1));
    for (name, linked) in [("file", true), ("other", true), ("old", false)] {
        let row = result.entries.iter().find(|e| e.name == name).unwrap();
        let inode = fs::metadata(&row.path).unwrap().ino();
        assert_eq!((row.inode, row.linked), (inode, linked), "{name}");
    }
    let mut folders = result.entries.iter().filter(|entry| entry.is_dir);
    assert!(folders.all(|folder| (folder.inode, folder.linked) == (0, false)));
}

fn access_in(result: &ScanResult, path: &Path) -> Access {
    let path = path.to_string_lossy();
    let entry = result.entries.iter().find(|entry| entry.path == path);
    entry.unwrap().access.clone()
}

fn stranger(user: u32) -> Account {
    Account {
        user,
        groups: vec![user],
    }
}

#[test]
fn each_folder_is_read_with_who_may_open_it() {
    let temp = TempTree::new();
    let root = temp.path().join("root");
    for (name, mode) in [("open", 0o755), ("passed", 0o711), ("closed", 0o700)] {
        fs::create_dir_all(root.join(name)).unwrap();
        set_mode(&root.join(name), mode);
    }
    fs::write(root.join("file"), "").unwrap();
    let result = scan(std::slice::from_ref(&root), &[]).unwrap();
    let reach = |name: &str| access_in(&result, &root.join(name)).reach(&stranger(54_321));
    assert_eq!(access_in(&result, &root.join("open")), Access::Everyone);
    assert_eq!(reach("closed"), Reach::default());
    let passed = Reach {
        pass: true,
        list: false,
    };
    assert_eq!(reach("passed"), passed);
    assert_eq!(access_in(&result, &root.join("file")), Access::Unknown);
}

#[test]
fn an_acl_is_read_by_the_walk_and_on_its_own() {
    let temp = TempTree::new();
    let root = temp.path().join("root");
    let folder = root.join("folder");
    fs::create_dir_all(&folder).unwrap();
    set_mode(&folder, 0o700);
    let mut acl = 2u32.to_le_bytes().to_vec();
    for (tag, rights, id) in [
        (0x01u16, 7u16, u32::MAX),
        (0x02, 5, 54_321),
        (0x04, 0, u32::MAX),
        (0x10, 5, u32::MAX),
        (0x20, 0, u32::MAX),
    ] {
        acl.extend(tag.to_le_bytes());
        acl.extend(rights.to_le_bytes());
        acl.extend(id.to_le_bytes());
    }
    match setxattr(&folder, super::ACL, &acl, XattrFlags::empty()) {
        Err(Errno::OPNOTSUPP) => return eprintln!("this file system has no ACLs"),
        set => set.unwrap(),
    }
    let result = scan(std::slice::from_ref(&root), &[]).unwrap();
    let access = access_in(&result, &folder);
    assert_eq!(access.reach(&stranger(54_321)), Reach::FULL);
    assert_eq!(access.reach(&stranger(54_322)), Reach::default());
    let metadata = fs::symlink_metadata(&folder).unwrap();
    assert_eq!(super::access_of(&folder, &metadata), access);
}

struct Dice(u32);

impl Dice {
    fn roll(&mut self, sides: u32) -> u32 {
        self.0 = self.0.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (self.0 >> 16) % sides
    }
}

// The kernel takes the entries only in this order.
fn random_acl(dice: &mut Dice) -> Vec<u8> {
    let mut grants = vec![(0x01u16, u32::MAX)];
    grants.extend(
        (1001..=1002)
            .filter(|_| dice.roll(2) == 0)
            .map(|user| (0x02, user)),
    );
    grants.push((0x04, u32::MAX));
    grants.extend(
        [50, 60]
            .into_iter()
            .filter(|_| dice.roll(2) == 0)
            .map(|group| (0x08, group)),
    );
    grants.extend([(0x10, u32::MAX), (0x20, u32::MAX)]);
    let mut acl = 2u32.to_le_bytes().to_vec();
    for (tag, id) in grants {
        acl.extend(tag.to_le_bytes());
        acl.extend((dice.roll(8) as u16).to_le_bytes());
        acl.extend(id.to_le_bytes());
    }
    acl
}

#[test]
#[ignore = "requires root, setpriv and a temporary folder with ACLs"]
fn as_root_reach_is_what_the_kernel_answers() {
    const FOLDERS: u32 = 600;
    let temp = TempTree::new();
    let root = temp.path().join("root");
    fs::create_dir(&root).unwrap();
    set_mode(temp.path(), 0o755);
    let mut dice = Dice(7);
    for n in 0..FOLDERS {
        let folder = root.join(n.to_string());
        fs::create_dir(&folder).unwrap();
        set_mode(&folder, dice.roll(0o1000));
        let owner = [0, 1001, 1002][dice.roll(3) as usize];
        let group = [0, 50, 60, 1001][dice.roll(4) as usize];
        std::os::unix::fs::chown(&folder, Some(owner), Some(group)).unwrap();
        if n % 3 != 0 {
            let acl = random_acl(&mut dice);
            setxattr(&folder, super::ACL, &acl, XattrFlags::empty()).unwrap();
        }
    }
    let result = scan(std::slice::from_ref(&root), &[]).unwrap();
    for (user, groups) in [
        (1001, vec![1001]),
        (1001, vec![1001, 50]),
        (1002, vec![1002, 50, 60]),
        (1003, vec![1003, 60]),
        (1003, vec![1003]),
    ] {
        let list: Vec<String> = groups.iter().map(u32::to_string).collect();
        let asked = std::process::Command::new("setpriv")
            .arg(format!("--reuid={user}"))
            .arg(format!("--regid={}", groups[0]))
            .arg(format!("--groups={}", list.join(",")))
            .args(["sh", "-c"])
            .arg("for f in \"$0\"/*; do r=; x=; test -r \"$f\" && r=r; test -x \"$f\" && x=x; echo \"$f $r$x\"; done")
            .arg(&root)
            .output()
            .unwrap();
        let answers = String::from_utf8(asked.stdout).unwrap();
        assert_eq!(answers.lines().count(), FOLDERS as usize);
        let account = Account { user, groups };
        for line in answers.lines() {
            let (folder, rights) = line.split_once(' ').unwrap();
            let expected = Reach {
                pass: rights.contains('x'),
                list: rights == "rx",
            };
            let access = access_in(&result, Path::new(folder));
            assert_eq!(access.reach(&account), expected, "{account:?}, {access:?}");
        }
    }
}

#[test]
fn a_root_that_is_a_link_does_not_tell_who_may_open_its_target() {
    let temp = TempTree::new();
    let (target, link) = (temp.path().join("target"), temp.path().join("link"));
    fs::create_dir_all(target.join("inside")).unwrap();
    symlink(&target, &link).unwrap();
    let result = scan(std::slice::from_ref(&link), &[]).unwrap();
    assert_eq!(names(&result), ["inside", "link"]);
    assert_eq!(access_in(&result, &link), Access::Unknown);
    assert!(result.entries.iter().all(|e| e.name != "link" || !e.is_dir));
}

#[test]
fn a_folder_that_cannot_be_read_keeps_its_row_and_its_siblings() {
    let temp = TempTree::new();
    let root = temp.path().join("root");
    let closed = root.join("closed");
    fs::create_dir_all(closed.join("inside")).unwrap();
    fs::create_dir_all(root.join("open")).unwrap();
    fs::write(root.join("open").join("in.txt"), "").unwrap();
    set_mode(&closed, 0o000);
    let readable = fs::read_dir(&closed).is_ok();
    let result = scan(std::slice::from_ref(&root), &[]).unwrap();
    set_mode(&closed, 0o755);
    if readable {
        eprintln!("this account may read every folder");
        return;
    }
    assert_eq!(names(&result), ["closed", "in.txt", "open", "root"]);
    assert_eq!(access_in(&result, &closed), Access::Unknown);
    assert_eq!(codes(&result), [code::SCAN_ACCESS_DENIED]);
    assert_eq!(
        result.warnings[0].path.as_deref(),
        Some(closed.to_string_lossy().as_ref())
    );
}

#[test]
fn a_root_the_account_may_not_enter_is_access_denied() {
    let temp = TempTree::new();
    let root = temp.path().join("root");
    fs::create_dir(&root).unwrap();
    for mode in [0o000, 0o444] {
        set_mode(&root, mode);
        let enterable = fs::symlink_metadata(root.join(".")).is_ok();
        let result = scan(std::slice::from_ref(&root), &[]).unwrap();
        set_mode(&root, 0o755);
        if enterable {
            eprintln!("this account may enter every folder");
            return;
        }
        assert_eq!(names(&result), ["root"]);
        assert_eq!(codes(&result), [code::SCAN_ACCESS_DENIED], "mode {mode:o}");
    }
}

#[test]
fn a_root_that_leads_nowhere_is_reported() {
    let temp = TempTree::new();
    let (around, broken) = (temp.path().join("loop"), temp.path().join("broken"));
    symlink(&around, &around).unwrap();
    symlink(temp.path().join("missing"), &broken).unwrap();
    fs::write(temp.path().join("file"), "").unwrap();
    for (root, rows) in [
        (around, &["loop"] as &[&str]),
        (broken, &["broken"]),
        (temp.path().join("file").join("below"), &[]),
        (temp.path().join("missing"), &[]),
    ] {
        let result = scan(std::slice::from_ref(&root), &[]).unwrap();
        assert_eq!(names(&result), rows, "{}", root.display());
        assert_eq!(codes(&result), [code::SCAN_FAILED], "{}", root.display());
        assert!(!result.start_refused, "{}", root.display());
    }
}

#[test]
fn a_root_that_is_a_file_or_a_link_to_one_is_a_row() {
    let temp = TempTree::new();
    let file = temp.path().join("file");
    fs::write(&file, "").unwrap();
    symlink(&file, temp.path().join("link")).unwrap();
    let result = scan(&[file, temp.path().join("link")], &[]).unwrap();
    assert_eq!(names(&result), ["file", "link"]);
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
}

#[test]
fn a_start_whose_folder_became_a_file_is_refused() {
    let temp = TempTree::new();
    fs::write(temp.path().join("file"), "").unwrap();
    let result = below(temp.path(), &temp.path().join("file").join("start"));
    assert!(result.start_refused);
    assert!(result.entries.is_empty() && result.warnings.is_empty());
}

#[test]
fn a_start_is_found_below_the_root_of_the_system() {
    let temp = TempTree::new();
    // Without the links that may lead to it, which the walk would refuse.
    let start = temp.path().canonicalize().unwrap();
    let sub = start.join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("in.txt"), "").unwrap();
    let result = below(Path::new("/"), &start);
    let mut paths: Vec<PathBuf> = result.entries.iter().map(|e| (&e.path).into()).collect();
    paths.sort();
    assert_eq!(paths, [start, sub.clone(), sub.join("in.txt")]);
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
}

#[test]
fn an_excluded_entry_is_not_even_asked_about() {
    let temp = TempTree::new();
    let root = temp.path().join("root");
    let closed = root.join("closed");
    let excluded = closed.join("mount");
    fs::create_dir_all(&excluded).unwrap();
    // Its names can be listed and nothing can be read of them.
    set_mode(&closed, 0o444);
    let readable = fs::symlink_metadata(&excluded).is_ok();
    let result = scan(std::slice::from_ref(&root), &[excluded]).unwrap();
    set_mode(&closed, 0o755);
    if readable {
        eprintln!("this account may read every folder");
        return;
    }
    assert_eq!(names(&result), ["closed", "root"]);
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
}

#[test]
fn what_vanishes_during_the_walk_is_no_warning() {
    type Vanish = fn(&Path);
    let cases: [(&str, Vanish, usize); 3] = [
        ("root", |root| fs::remove_dir_all(root).unwrap(), 1),
        ("P", |root| fs::remove_dir_all(root.join("P")).unwrap(), 2),
        (
            "file",
            |root| {
                for file in fs::read_dir(root.join("P")).unwrap() {
                    fs::remove_file(file.unwrap().path()).unwrap();
                }
            },
            3,
        ),
    ];
    for (at, vanish, rows) in cases {
        let temp = TempTree::new();
        let root = temp.path().join("root");
        fs::create_dir_all(root.join("P")).unwrap();
        for file in 0..3 {
            fs::write(root.join("P").join(format!("file-{file}")), "").unwrap();
        }
        let mut seen = Vec::new();
        let result = scan_each(
            std::slice::from_ref(&root),
            &[],
            &AtomicBool::new(false),
            |entry| {
                if entry.name.starts_with(at) && !seen.contains(&at.to_owned()) {
                    vanish(&root);
                    seen.push(at.to_owned());
                } else {
                    seen.push(entry.name);
                }
            },
        )
        .unwrap();
        assert_eq!(seen.len(), rows, "{at}: {seen:?}");
        assert!(result.warnings.is_empty(), "{at}: {:?}", result.warnings);
    }
}

#[test]
fn a_walk_cancelled_during_a_listing_stops_there() {
    let temp = TempTree::new();
    for file in 0..5 {
        fs::write(temp.path().join(format!("file-{file}")), "").unwrap();
    }
    let cancel = AtomicBool::new(false);
    let mut files = 0;
    let result = scan_each(&[temp.path().to_path_buf()], &[], &cancel, |entry| {
        if !entry.is_dir {
            files += 1;
            cancel.store(true, Ordering::Relaxed);
        }
    })
    .unwrap();
    assert!(result.cancelled);
    assert_eq!(files, 1);
}
