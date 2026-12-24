use crate::walk::tests::{set_mode, TempTree};
use crate::walk::{entry_from_metadata, scan, scan_below_root, scan_each, ScanResult};
use compass_core::condition::code;
use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::symlink;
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
    let old = fs::File::create(root.join("old")).unwrap();
    old.set_modified(UNIX_EPOCH - Duration::from_millis(1_500))
        .unwrap();

    let result = scan(std::slice::from_ref(&root), &[]).unwrap();
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    assert_eq!(result.entries.len(), 8);
    for entry in &result.entries {
        let metadata = fs::symlink_metadata(&entry.path).unwrap();
        let expected = entry_from_metadata(entry.path.clone(), entry.name.clone(), &metadata);
        assert_eq!(entry, &expected);
    }
    let old = result.entries.iter().find(|e| e.name == "old").unwrap();
    assert_eq!(old.modified, Some(-1));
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
fn an_excluded_name_that_is_not_unicode_is_left_out_silently() {
    let temp = TempTree::new();
    let root = temp.path().join("root");
    let excluded = root.join(OsString::from_vec(vec![b'a', 0xff]));
    fs::create_dir_all(excluded.join("inside")).unwrap();
    let result = scan(std::slice::from_ref(&root), &[excluded]).unwrap();
    assert_eq!(names(&result), ["root"]);
    assert!(result.notices.is_empty(), "{:?}", result.notices);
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
