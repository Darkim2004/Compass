use super::scan;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

struct TempTree(PathBuf);

impl TempTree {
    fn new() -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "compass-windows-test-{}-{unique}-{id}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn scan_prunes_exclusions_and_keeps_other_metadata() {
    let temp = TempTree::new();
    let root = temp.path().join("root");
    let included = root.join("included");
    let excluded = root.join("private");
    fs::create_dir_all(&included).unwrap();
    fs::create_dir_all(&excluded).unwrap();
    fs::write(included.join("visible.txt"), "content").unwrap();
    fs::write(excluded.join("hidden.txt"), "content").unwrap();

    let result = scan(std::slice::from_ref(&root), std::slice::from_ref(&excluded)).unwrap();
    let paths = result
        .entries
        .iter()
        .map(|entry| PathBuf::from(&entry.path))
        .collect::<Vec<_>>();
    assert!(paths.contains(&root));
    assert!(paths.contains(&included));
    assert!(paths.contains(&included.join("visible.txt")));
    assert!(!paths.iter().any(|path| path.starts_with(&excluded)));
    let file = result
        .entries
        .iter()
        .find(|entry| entry.name == "visible.txt")
        .unwrap();
    assert_eq!(file.size, Some(7));
    assert!(!file.is_dir);
    assert!(result.warnings.is_empty());
}

#[test]
fn missing_roots_are_reported_and_do_not_abort_scan() {
    let temp = TempTree::new();
    let missing = temp.path().join("missing");
    let existing = temp.path().join("existing");
    fs::create_dir_all(&existing).unwrap();
    fs::write(existing.join("ok.txt"), "ok").unwrap();

    let result = scan(&[missing.clone(), existing.clone()], &[]).unwrap();
    assert!(result.entries.iter().any(|entry| entry.name == "ok.txt"));
    assert!(result
        .warnings
        .iter()
        .any(|warning| warning.message.contains("missing")));
}

#[test]
fn cancelled_scan_stops_and_reports_it() {
    let temp = TempTree::new();
    fs::write(temp.path().join("a.txt"), "a").unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(true);
    let result = super::scan_with_cancel(&[temp.path().to_path_buf()], &[], &cancel).unwrap();
    assert!(result.cancelled);
    assert!(result.entries.is_empty());
}

#[cfg(unix)]
#[test]
fn scan_does_not_follow_symlinks_and_can_exclude_them() {
    use std::os::unix::fs::symlink;

    let temp = TempTree::new();
    let root = temp.path().join("root");
    let target = temp.path().join("target");
    let alias = root.join("alias");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("secret.txt"), "secret").unwrap();
    symlink(&target, &alias).unwrap();

    let result = scan(std::slice::from_ref(&root), &[]).unwrap();
    let paths = result
        .entries
        .iter()
        .map(|entry| PathBuf::from(&entry.path))
        .collect::<Vec<_>>();
    assert!(paths.contains(&alias));
    assert!(!paths.contains(&alias.join("secret.txt")));

    let excluded = scan(&[root], std::slice::from_ref(&alias)).unwrap();
    assert!(!excluded.entries.iter().any(|entry| {
        Path::new(&entry.path) == alias || Path::new(&entry.path).starts_with(&alias)
    }));
}

#[cfg(windows)]
#[test]
fn a_root_that_is_a_junction_is_walked_without_the_targets_file_reference() {
    use super::{file_reference_number, scan_each_with_refs, FileRef};
    use std::process::Command;
    use std::sync::atomic::AtomicBool;

    let temp = TempTree::new();
    let target = temp.path().join("target");
    let junction = temp.path().join("junction");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("a.txt"), "a").unwrap();
    let output = Command::new("cmd.exe")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&target)
        .output()
        .expect("run mklink to create a test junction");
    assert!(
        output.status.success(),
        "could not create test junction: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let mut seen: Vec<(String, Option<FileRef>)> = Vec::new();
    scan_each_with_refs(
        std::slice::from_ref(&junction),
        &[],
        &AtomicBool::new(false),
        |entry, file| seen.push((entry.name, file)),
    )
    .unwrap();
    // The root's name is the junction's, so the target directory's ID
    // would give that directory a second name; the entries in it are
    // still listed in the target.
    assert_eq!(seen[0], ("junction".to_owned(), None));
    let target_id = file_reference_number(&target).unwrap();
    assert_eq!(seen[1].0, "a.txt");
    assert_eq!(seen[1].1.map(|file| file.parent), Some(target_id));
}

/// A walk started below a root (a watcher's change, a retry) reports a
/// link at its start as one entry and does not enter it, as the walk of
/// the root lists it; a configured root still follows its own link, and
/// a plain directory is walked the same either way (issue #126).
#[cfg(windows)]
#[test]
fn a_start_below_a_root_that_is_a_link_is_an_entry_not_walked() {
    use super::{scan_below_root, scan_with_cancel};
    use std::process::Command;
    use std::sync::atomic::AtomicBool;

    const REPARSE_POINT: u32 = 0x400;

    let temp = TempTree::new();
    let target = temp.path().join("target");
    let junction = temp.path().join("junction");
    let plain = temp.path().join("plain");
    fs::create_dir_all(&target).unwrap();
    fs::create_dir_all(&plain).unwrap();
    fs::write(target.join("a.txt"), "a").unwrap();
    fs::write(plain.join("b.txt"), "b").unwrap();
    let output = Command::new("cmd.exe")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&target)
        .output()
        .expect("run mklink to create a test junction");
    assert!(
        output.status.success(),
        "could not create test junction: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let cancel = AtomicBool::new(false);

    let below = scan_below_root(&junction, &[], &cancel).unwrap();
    assert_eq!(below.entries.len(), 1, "{:?}", below.entries);
    let link = &below.entries[0];
    assert_eq!(Path::new(&link.path), junction);
    assert_eq!(link.name, "junction");
    assert!(!link.is_dir);
    assert_ne!(link.attributes & REPARSE_POINT, 0);
    assert!(below.warnings.is_empty(), "{:?}", below.warnings);
    assert!(!below.cancelled);

    // A root that is a link is still followed.
    let root = scan_with_cancel(std::slice::from_ref(&junction), &[], &cancel).unwrap();
    assert!(root.entries.iter().any(|entry| entry.name == "a.txt"));

    let paths = |result: &super::ScanResult| {
        let mut paths = result
            .entries
            .iter()
            .map(|entry| (entry.path.clone(), entry.is_dir))
            .collect::<Vec<_>>();
        paths.sort();
        paths
    };
    let below = scan_below_root(&plain, &[], &cancel).unwrap();
    let root = scan_with_cancel(std::slice::from_ref(&plain), &[], &cancel).unwrap();
    assert!(below.entries.iter().any(|entry| entry.name == "b.txt"));
    assert_eq!(paths(&below), paths(&root));
}

/// The portable walk of `a_start_below_a_root_that_is_a_link_is_an_entry_not_walked`
/// (issue #126).
#[cfg(unix)]
#[test]
fn a_start_below_a_root_that_is_a_symlink_is_an_entry_not_walked() {
    use super::{scan_below_root, scan_with_cancel};
    use std::os::unix::fs::symlink;
    use std::sync::atomic::AtomicBool;

    let temp = TempTree::new();
    let target = temp.path().join("target");
    let alias = temp.path().join("alias");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("a.txt"), "a").unwrap();
    symlink(&target, &alias).unwrap();
    let cancel = AtomicBool::new(false);

    let below = scan_below_root(&alias, &[], &cancel).unwrap();
    assert_eq!(below.entries.len(), 1, "{:?}", below.entries);
    assert_eq!(Path::new(&below.entries[0].path), alias);
    assert!(!below.entries[0].is_dir);

    let root = scan_with_cancel(std::slice::from_ref(&alias), &[], &cancel).unwrap();
    assert!(root.entries.iter().any(|entry| entry.name == "a.txt"));
}

#[cfg(windows)]
#[test]
fn scan_prunes_and_does_not_follow_excluded_junctions() {
    use std::process::Command;

    let temp = TempTree::new();
    let root = temp.path().join("root");
    let target = temp.path().join("target");
    let junction = root.join("junction");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("secret.txt"), "secret").unwrap();
    let output = Command::new("cmd.exe")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&target)
        .output()
        .expect("run mklink to create a test junction");
    assert!(
        output.status.success(),
        "could not create test junction: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let result = scan(std::slice::from_ref(&root), &[]).unwrap();
    let paths = result
        .entries
        .iter()
        .map(|entry| PathBuf::from(&entry.path))
        .collect::<Vec<_>>();
    assert!(paths.contains(&junction));
    assert!(!paths.contains(&junction.join("secret.txt")));

    let excluded = scan(&[root], std::slice::from_ref(&junction)).unwrap();
    assert!(!excluded.entries.iter().any(|entry| {
        Path::new(&entry.path) == junction || Path::new(&entry.path).starts_with(&junction)
    }));
}

#[cfg(windows)]
#[test]
fn listed_entries_carry_file_references_and_the_metadata_of_the_files() {
    use super::{file_reference_number, scan_each_with_refs, FileIdReader, FileRef};
    use std::collections::HashMap;
    use std::sync::atomic::AtomicBool;

    let temp = TempTree::new();
    let root = temp.path().join("root");
    let sub = root.join("sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(root.join("a.txt"), "12345").unwrap();
    fs::write(sub.join("b.txt"), "x").unwrap();
    fs::hard_link(root.join("a.txt"), sub.join("a-again.txt")).unwrap();

    let mut seen: HashMap<String, (compass_core::Entry, Option<FileRef>)> = HashMap::new();
    let mut order = Vec::new();
    let result = scan_each_with_refs(
        std::slice::from_ref(&root),
        &[],
        &AtomicBool::new(false),
        |entry, file| {
            order.push(entry.name.clone());
            seen.insert(entry.name.clone(), (entry, file));
        },
    )
    .unwrap();
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    assert_eq!(seen.len(), 5);
    // A directory's entry comes before its contents.
    assert_eq!(order[0], "root");
    let at = |name: &str| order.iter().position(|seen| seen == name).unwrap();
    assert!(at("sub") < at("b.txt") && at("sub") < at("a-again.txt"));

    let root_id = file_reference_number(&root).unwrap();
    let sub_id = file_reference_number(&sub).unwrap();
    let reference = |name: &str| seen[name].1.expect("a file reference");
    // The root too, so that the names directly in it are recognized as
    // the ones the walk indexed (issue #53).
    assert_eq!(
        reference("root"),
        FileRef {
            id: root_id,
            parent: file_reference_number(temp.path()).unwrap()
        }
    );
    assert_eq!(
        reference("sub"),
        FileRef {
            id: sub_id,
            parent: root_id
        }
    );
    assert_eq!(reference("a.txt").parent, root_id);
    assert_eq!(reference("b.txt").parent, sub_id);
    // Both names of the hard link are one file.
    assert_eq!(reference("a.txt").id, reference("a-again.txt").id);
    assert_eq!(
        reference("a.txt").id,
        file_reference_number(&root.join("a.txt")).unwrap()
    );
    assert_ne!(reference("a.txt").id, reference("b.txt").id);

    // The listing agrees with a metadata read of each entry.
    for (name, path) in [
        ("a.txt", root.join("a.txt")),
        ("b.txt", sub.join("b.txt")),
        ("sub", sub.clone()),
    ] {
        let metadata = fs::symlink_metadata(&path).unwrap();
        let expected = super::entry_from_metadata(
            path.to_string_lossy().into_owned(),
            name.to_owned(),
            &metadata,
        );
        assert_eq!(seen[name].0, expected, "{name}");
    }

    // The file's own record, read by ID.
    let stat = FileIdReader::open(&root)
        .unwrap()
        .metadata(reference("a.txt").id)
        .unwrap();
    assert_eq!((stat.size, stat.links), (5, 2));
    assert_eq!(Some(stat.modified), seen["a.txt"].0.modified);
    assert_eq!(Some(stat.created), seen["a.txt"].0.created);
    assert_eq!(stat.attributes, seen["a.txt"].0.attributes);
    assert!(FileIdReader::open(&root)
        .unwrap()
        .metadata(0x0000_ffff_ffff_fff0)
        .is_err());
}

/// Sibling directories: each one's entry comes before anything in it,
/// though now after what is in an earlier sibling (issue #110).
#[cfg(windows)]
#[test]
fn each_directory_entry_arrives_before_its_contents() {
    use super::scan_each_with_refs;
    use std::sync::atomic::AtomicBool;

    let temp = TempTree::new();
    let root = temp.path().join("root");
    for directory in ["a", "b", "a\\deeper"] {
        fs::create_dir_all(root.join(directory)).unwrap();
        fs::write(root.join(directory).join("in.txt"), "x").unwrap();
    }
    fs::write(root.join("top.txt"), "x").unwrap();
    let mut order: Vec<PathBuf> = Vec::new();
    scan_each_with_refs(
        std::slice::from_ref(&root),
        &[],
        &AtomicBool::new(false),
        |entry, _| order.push(PathBuf::from(entry.path)),
    )
    .unwrap();
    assert_eq!(order.len(), 1 + 1 + 3 + 3);
    for (at, path) in order.iter().enumerate().skip(1) {
        let parent = path.parent().unwrap();
        let parent_at = order.iter().position(|seen| seen == parent);
        assert!(
            parent_at.is_some_and(|parent_at| parent_at < at),
            "{} before its directory: {order:?}",
            path.display()
        );
    }
}

/// Read by ID, a junction is a link, not a directory: its reparse tag
/// says so.
#[cfg(windows)]
#[test]
fn a_junction_read_by_id_is_not_a_directory() {
    use super::{scan_each_with_refs, FileIdReader};
    use std::process::Command;
    use std::sync::atomic::AtomicBool;

    let temp = TempTree::new();
    let root = temp.path().join("root");
    let target = root.join("target");
    fs::create_dir_all(&target).unwrap();
    let output = Command::new("cmd.exe")
        .args(["/C", "mklink", "/J"])
        .arg(root.join("junction"))
        .arg(&target)
        .output()
        .expect("run mklink to create a test junction");
    assert!(output.status.success(), "could not create test junction");
    let mut ids = std::collections::HashMap::new();
    scan_each_with_refs(
        std::slice::from_ref(&root),
        &[],
        &AtomicBool::new(false),
        |entry, file| {
            ids.insert(entry.name, file.expect("a file reference").id);
        },
    )
    .unwrap();
    let reader = FileIdReader::open(&root).unwrap();
    let junction = reader.metadata(ids["junction"]).unwrap();
    assert!(!junction.is_directory(), "{junction:?}");
    assert_eq!(
        junction.reparse_tag, 0xA000_0003,
        "IO_REPARSE_TAG_MOUNT_POINT"
    );
    let target = reader.metadata(ids["target"]).unwrap();
    assert!(target.is_directory());
    assert_eq!(target.reparse_tag, 0);
}

#[cfg(windows)]
#[test]
fn large_and_deep_directories_are_listed_completely() {
    let temp = TempTree::new();
    let root = temp.path().join("root");
    fs::create_dir_all(&root).unwrap();
    // More names than one 64 KiB listing buffer holds.
    let long = "n".repeat(120);
    for file in 0..1_500 {
        fs::write(root.join(format!("{file:04}-{long}.txt")), "").unwrap();
    }
    // Deeper than MAX_PATH.
    let mut deep = root.clone();
    for level in 0..12 {
        deep.push(format!("level-{level:02}-{}", "d".repeat(30)));
    }
    fs::create_dir_all(&deep).unwrap();
    fs::write(deep.join("bottom.txt"), "deep").unwrap();
    fs::create_dir(root.join("empty")).unwrap();

    let result = scan(std::slice::from_ref(&root), &[]).unwrap();
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    assert_eq!(result.entries.len(), 1 + 1_500 + 12 + 1 + 1);
    let bottom = result
        .entries
        .iter()
        .find(|entry| entry.name == "bottom.txt")
        .unwrap();
    assert!(bottom.path.len() > 260, "{} characters", bottom.path.len());
    assert_eq!(bottom.size, Some(4));
    assert_eq!(PathBuf::from(&bottom.path), deep.join("bottom.txt"));
    let mut names: Vec<&str> = result
        .entries
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(
        names.len(),
        result.entries.len(),
        "an entry was listed twice"
    );
}

#[cfg(windows)]
#[test]
fn exclusions_below_a_directory_are_matched_without_regard_to_case() {
    let temp = TempTree::new();
    let root = temp.path().join("Root");
    let kept = root.join("Kept").join("Deeper");
    let dropped = root.join("Kept").join("Private");
    fs::create_dir_all(&kept).unwrap();
    fs::create_dir_all(&dropped).unwrap();
    fs::write(kept.join("in.txt"), "").unwrap();
    fs::write(dropped.join("out.txt"), "").unwrap();
    fs::write(root.join("Kept").join("skip.me"), "").unwrap();
    let exclusions = [
        PathBuf::from(dropped.to_string_lossy().to_uppercase()),
        root.join("kept").join("SKIP.ME"),
    ];
    let result = scan(std::slice::from_ref(&root), &exclusions).unwrap();
    let mut names: Vec<&str> = result
        .entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(names, vec!["Deeper", "Kept", "Root", "in.txt"]);
}

#[cfg(windows)]
#[test]
fn scan_skips_unpaired_utf16_names_with_a_notice() {
    use std::os::windows::ffi::OsStringExt;

    let temp = TempTree::new();
    let root = temp.path().join("root");
    fs::create_dir_all(&root).unwrap();
    let invalid_name = std::ffi::OsString::from_wide(&[0xD800]);
    if fs::write(root.join(invalid_name), "file").is_err() {
        eprintln!("filesystem does not permit this unpaired UTF-16 fixture");
        return;
    }

    let result = scan(&[root], &[]).unwrap();
    // A lossy conversion would have produced U+FFFD REPLACEMENT CHARACTER.
    assert!(result
        .entries
        .iter()
        .all(|entry| !entry.name.contains('\u{FFFD}')));
    assert!(result
        .notices
        .iter()
        .any(|notice| notice.message.contains("non-Unicode")));
    assert!(result.warnings.is_empty());
}

#[cfg(unix)]
#[test]
fn scan_skips_non_unicode_native_names_with_a_notice() {
    use std::os::unix::ffi::OsStringExt;

    let temp = TempTree::new();
    let root = temp.path().join("root");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join(std::ffi::OsString::from_vec(vec![0xff])), "file").unwrap();

    let result = scan(&[root], &[]).unwrap();
    // A lossy conversion would have produced U+FFFD REPLACEMENT CHARACTER.
    assert!(result
        .entries
        .iter()
        .all(|entry| !entry.name.contains('\u{FFFD}')));
    assert!(result
        .notices
        .iter()
        .any(|notice| notice.message.contains("non-Unicode")));
    assert!(result.warnings.is_empty());
}
