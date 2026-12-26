use super::{scan, scan_below_root};
use compass_core::native;
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

pub(super) struct TempTree(PathBuf);

impl TempTree {
    pub(super) fn new() -> Self {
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

    pub(super) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
fn directory_link(link: &Path, target: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[cfg(windows)]
fn directory_link(link: &Path, target: &Path) {
    let output = std::process::Command::new("cmd.exe")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .expect("run mklink to create a test junction");
    assert!(
        output.status.success(),
        "could not create test junction: {}",
        String::from_utf8_lossy(&output.stderr)
    );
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
    use super::{scan_each_with_refs, FileRef};
    use crate::file_reference_number;
    use std::sync::atomic::AtomicBool;

    let temp = TempTree::new();
    let target = temp.path().join("target");
    let junction = temp.path().join("junction");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("a.txt"), "a").unwrap();
    directory_link(&junction, &target);

    let mut seen: Vec<(String, Option<FileRef>)> = Vec::new();
    scan_each_with_refs(
        std::slice::from_ref(&junction),
        &[],
        &AtomicBool::new(false),
        |entry, file| seen.push((entry.name, file)),
    )
    .unwrap();
    assert_eq!(seen[0], ("junction".to_owned(), None));
    let target_id = file_reference_number(&target).unwrap();
    assert_eq!(seen[1].0, "a.txt");
    assert_eq!(seen[1].1.map(|file| file.parent), Some(target_id));
}

#[cfg(windows)]
#[test]
fn a_start_below_a_root_that_is_a_link_is_an_entry_not_walked() {
    use super::{scan_below_root, scan_with_cancel};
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
    directory_link(&junction, &target);
    let cancel = AtomicBool::new(false);

    let below = scan_below_root(temp.path(), &junction, &[], &cancel).unwrap();
    assert_eq!(below.entries.len(), 1, "{:?}", below.entries);
    let link = &below.entries[0];
    assert_eq!(Path::new(&link.path), junction);
    assert_eq!(link.name, "junction");
    assert!(!link.is_dir);
    assert_ne!(link.attributes & REPARSE_POINT, 0);
    assert!(below.warnings.is_empty(), "{:?}", below.warnings);
    assert!(!below.cancelled);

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
    let below = scan_below_root(temp.path(), &plain, &[], &cancel).unwrap();
    let root = scan_with_cancel(std::slice::from_ref(&plain), &[], &cancel).unwrap();
    assert!(below.entries.iter().any(|entry| entry.name == "b.txt"));
    assert_eq!(paths(&below), paths(&root));
}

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

    let below = scan_below_root(temp.path(), &alias, &[], &cancel).unwrap();
    assert_eq!(below.entries.len(), 1, "{:?}", below.entries);
    assert_eq!(Path::new(&below.entries[0].path), alias);
    assert!(!below.entries[0].is_dir);

    let root = scan_with_cancel(std::slice::from_ref(&alias), &[], &cancel).unwrap();
    assert!(root.entries.iter().any(|entry| entry.name == "a.txt"));
}

#[cfg(windows)]
#[test]
fn an_exclusion_matches_by_path_identity_whatever_sigma_it_is_written_with() {
    let temp = TempTree::new();
    let root = temp.path().join("root");
    let inside = root.join("\u{3BF}\u{3C3}").join("in");
    fs::create_dir_all(&inside).unwrap();
    fs::write(inside.join("hidden.txt"), "x").unwrap();
    fs::write(root.join("visible.txt"), "x").unwrap();
    for written in ["\u{3BF}\u{3C2}", "\u{39F}\u{3A3}", "\u{3BF}\u{3C3}"] {
        for (excluded, left) in [(root.join(written), 2), (root.join(written).join("in"), 3)] {
            let result =
                scan(std::slice::from_ref(&root), std::slice::from_ref(&excluded)).unwrap();
            let paths: Vec<&str> = result.entries.iter().map(|e| e.path.as_str()).collect();
            assert_eq!(paths.len(), left, "{}: {paths:?}", excluded.display());
        }
    }
}

#[cfg(windows)]
#[test]
fn scan_prunes_and_does_not_follow_excluded_junctions() {
    let temp = TempTree::new();
    let root = temp.path().join("root");
    let target = temp.path().join("target");
    let junction = root.join("junction");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("secret.txt"), "secret").unwrap();
    directory_link(&junction, &target);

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
    use super::{scan_each_with_refs, FileIdReader, FileRef};
    use crate::file_reference_number;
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
    assert_eq!(order[0], "root");
    let at = |name: &str| order.iter().position(|seen| seen == name).unwrap();
    assert!(at("sub") < at("b.txt") && at("sub") < at("a-again.txt"));

    let root_id = file_reference_number(&root).unwrap();
    let sub_id = file_reference_number(&sub).unwrap();
    let reference = |name: &str| seen[name].1.expect("a file reference");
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
    assert_eq!(reference("a.txt").id, reference("a-again.txt").id);
    assert_eq!(
        reference("a.txt").id,
        file_reference_number(&root.join("a.txt")).unwrap()
    );
    assert_ne!(reference("a.txt").id, reference("b.txt").id);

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

#[test]
fn each_directory_entry_arrives_before_its_contents() {
    use super::scan_each_with_refs;
    use std::sync::atomic::AtomicBool;

    let temp = TempTree::new();
    let root = temp.path().join("root");
    for directory in ["a", "b", "a/deeper"] {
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

#[cfg(windows)]
#[test]
fn a_junction_read_by_id_is_not_a_directory() {
    use super::{scan_each_with_refs, FileIdReader};
    use std::sync::atomic::AtomicBool;

    let temp = TempTree::new();
    let root = temp.path().join("root");
    let target = root.join("target");
    fs::create_dir_all(&target).unwrap();
    directory_link(&root.join("junction"), &target);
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

#[test]
fn large_and_deep_directories_are_listed_completely() {
    let temp = TempTree::new();
    let root = temp.path().join("root");
    fs::create_dir_all(&root).unwrap();
    let long = "n".repeat(120);
    for file in 0..1_500 {
        fs::write(root.join(format!("{file:04}-{long}.txt")), "").unwrap();
    }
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
fn names_that_are_not_unicode() -> Vec<OsString> {
    use std::os::windows::ffi::OsStringExt;
    [&[0x61, 0xD800], &[0xDC00, 0x61]]
        .map(|units| OsString::from_wide(units))
        .to_vec()
}

#[cfg(unix)]
fn names_that_are_not_unicode() -> Vec<OsString> {
    use std::os::unix::ffi::OsStringExt;
    [vec![0x61, 0xE9], vec![0xFF, 0x61]]
        .map(OsString::from_vec)
        .to_vec()
}

#[test]
fn names_that_are_not_unicode_are_walked_and_lead_back_to_their_files() {
    let temp = TempTree::new();
    let mut names = names_that_are_not_unicode();
    names.push(OsString::from("a mark \u{10F0E9}"));
    for name in &names {
        fs::create_dir(temp.path().join(name)).unwrap();
        fs::write(temp.path().join(name).join(name), "inside").unwrap();
    }

    let result = scan(&[temp.path().to_path_buf()], &[]).unwrap();
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    let files: HashSet<PathBuf> = result
        .entries
        .iter()
        .filter(|entry| !entry.is_dir)
        .map(|entry| {
            assert!(entry.path.ends_with(&entry.name));
            let read = fs::read(crate::verbatim(Path::new(&entry.path))).unwrap();
            assert_eq!(read, b"inside");
            native::path(Path::new(&entry.path)).into_owned()
        })
        .collect();
    let expected = names.iter().map(|name| temp.path().join(name).join(name));
    assert_eq!(files, expected.collect());

    for name in &names {
        let start = native::text_path(&temp.path().join(name));
        let (all, below) = (
            scan(std::slice::from_ref(&start), &[]).unwrap(),
            scan_below_root(temp.path(), &start, &[], &AtomicBool::new(false)).unwrap(),
        );
        assert_eq!((all.entries.len(), below.entries.len()), (2, 2));
        let without = scan(&[temp.path().to_path_buf()], &[start]).unwrap();
        assert_eq!(without.entries.len(), result.entries.len() - 2);
    }
}

fn rename(from: &Path, to: &Path) {
    for _ in 0..100 {
        if fs::rename(from, to).is_ok() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    fs::rename(from, to).unwrap();
}

#[test]
fn a_directory_replaced_between_its_listing_and_its_open_never_leads_through_a_link() {
    type Case = (
        &'static str,
        (&'static str, usize),
        fn(&Path, &Path),
        &'static [&'static str],
    );
    // Linux reports a folder as it is opened: the last of many files comes after its listing, unless it is listed last.
    const FILES: usize = 40;
    let cases: [Case; 5] = [
        (
            "a link to a directory outside",
            ("a.txt", FILES),
            |queued, outside| directory_link(queued, &outside.join("other")),
            &["P", "a.txt", "root"],
        ),
        (
            "a link to the directory itself, moved outside",
            ("a.txt", FILES),
            |queued, outside| directory_link(queued, &outside.join("moved")),
            &["P", "a.txt", "root"],
        ),
        (
            "a link above the queued directory",
            ("b.txt", 2 * FILES),
            |queued, outside| directory_link(queued, &outside.join("other")),
            &["P", "Q", "a.txt", "b.txt", "root"],
        ),
        (
            "a file",
            ("a.txt", FILES),
            |queued, _| fs::write(queued, "").unwrap(),
            &["P", "a.txt", "root"],
        ),
        (
            "another ordinary directory, which is listed",
            ("a.txt", FILES),
            |queued, _| {
                fs::create_dir(queued).unwrap();
                fs::write(queued.join("new.txt"), "").unwrap();
            },
            &["P", "a.txt", "new.txt", "root"],
        ),
    ];
    let mut wrong = Vec::new();
    for (what, (last, files), replace, expected) in cases {
        let temp = TempTree::new();
        let root = temp.path().join("root");
        let outside = temp.path().join("outside");
        let queued = root.join("P");
        fs::create_dir_all(queued.join("Q")).unwrap();
        fs::create_dir_all(outside.join("other").join("Q")).unwrap();
        fs::write(root.join("a.txt"), "").unwrap();
        fs::write(queued.join("b.txt"), "").unwrap();
        fs::write(queued.join("Q").join("c.txt"), "").unwrap();
        fs::write(outside.join("other").join("secret.txt"), "").unwrap();
        fs::write(outside.join("other").join("Q").join("deep.txt"), "").unwrap();

        for file in 0..FILES {
            fs::write(root.join(format!("{file}.tmp")), "").unwrap();
            fs::write(queued.join(format!("{file}.tmp")), "").unwrap();
        }

        let (mut names, mut seen) = (Vec::new(), 0);
        let result = super::scan_each(
            std::slice::from_ref(&root),
            &[],
            &std::sync::atomic::AtomicBool::new(false),
            |entry| {
                let is_filler = entry.name.ends_with(".tmp");
                seen += usize::from(is_filler);
                let is_due = match cfg!(windows) {
                    true => entry.name == last,
                    false => is_filler && seen == files,
                };
                if is_due {
                    rename(&queued, &outside.join("moved"));
                    replace(&queued, &outside);
                }
                if !is_filler {
                    names.push(entry.name);
                }
            },
        )
        .unwrap();
        names.sort_unstable();
        if names != expected || !result.warnings.is_empty() {
            wrong.push((what, names, result.warnings));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[cfg(windows)]
#[test]
fn a_root_in_another_spelling_splits_the_path_below_it() {
    use super::{identity, split_at};

    let start = Path::new("/w/STRA\u{1E9E}E/Reports/2026");
    let (above, rest) = split_at(Path::new("/w/stra\u{DF}e"), start);
    assert_eq!(identity(&above), identity(Path::new("/w/stra\u{DF}e")));
    assert_eq!(rest, Path::new("Reports/2026"));
}

#[test]
fn a_start_is_found_below_its_root_however_the_root_is_spelled() {
    use super::scan_below_root;
    use std::sync::atomic::AtomicBool;

    let temp = TempTree::new();
    let root = temp.path().join("Data");
    let reports = root.join("Reports");
    fs::create_dir_all(&reports).unwrap();
    fs::write(reports.join("in.txt"), "").unwrap();
    let cancel = AtomicBool::new(false);
    #[cfg(windows)]
    let reports = temp.path().join("DATA").join("Reports");
    let result = scan_below_root(&root, &reports, &[], &cancel).unwrap();
    let paths: Vec<PathBuf> = result
        .entries
        .iter()
        .map(|entry| PathBuf::from(&entry.path))
        .collect();
    assert_eq!(paths, [reports.clone(), reports.join("in.txt")]);
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    for not_above in [&temp.path().join("Dat"), &reports] {
        assert!(scan_below_root(not_above, &reports, &[], &cancel).is_err());
    }
}

#[test]
fn a_start_behind_a_link_below_its_root_is_refused() {
    let temp = TempTree::new();
    let root = temp.path().join("root");
    let outside = temp.path().join("outside");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(outside.join("b")).unwrap();
    fs::write(outside.join("b").join("secret.txt"), "").unwrap();
    directory_link(&root.join("hop"), &outside);
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let result = super::scan_below_root(&root, &root.join("hop").join("b"), &[], &cancel).unwrap();
    assert!(result.start_refused);
    assert!(result.entries.is_empty(), "{:?}", result.entries);
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
}

struct ListingDenied(PathBuf);

#[cfg(unix)]
impl ListingDenied {
    fn on(directory: &Path) -> Self {
        set_mode(directory, 0o311);
        Self(directory.to_path_buf())
    }
}

#[cfg(unix)]
impl Drop for ListingDenied {
    fn drop(&mut self) {
        set_mode(&self.0, 0o755);
    }
}

#[cfg(unix)]
pub(super) fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(windows)]
impl ListingDenied {
    const EVERYONE: &'static str = "*S-1-1-0";

    fn on(directory: &Path) -> Self {
        let denied = Self(directory.to_path_buf());
        denied.icacls("/deny", &format!("{}:(RD)", Self::EVERYONE));
        denied
    }

    fn icacls(&self, change: &str, whom: &str) {
        let output = std::process::Command::new("icacls.exe")
            .arg(&self.0)
            .args([change, whom])
            .output();
        assert!(output.is_ok_and(|output| output.status.success()));
    }
}

#[cfg(windows)]
impl Drop for ListingDenied {
    fn drop(&mut self) {
        self.icacls("/remove:d", Self::EVERYONE);
    }
}

#[test]
fn a_start_is_walked_below_folders_that_deny_their_own_listing() {
    let temp = TempTree::new();
    let root = temp.path().join("root");
    let closed = root.join("closed");
    let child = closed.join("child");
    fs::create_dir_all(&child).unwrap();
    fs::write(child.join("in.txt"), "").unwrap();
    let _denied = (ListingDenied::on(&closed), ListingDenied::on(&root));
    if cfg!(unix) && fs::read_dir(&root).is_ok() {
        eprintln!("this account may list every folder");
        return;
    }
    assert!(fs::read_dir(&root).is_err());
    let cancel = std::sync::atomic::AtomicBool::new(false);
    for (start, expected) in [
        (&child, ["child", "in.txt"].as_slice()),
        (&closed, &["closed"]),
    ] {
        let result = super::scan_below_root(&root, start, &[], &cancel).unwrap();
        let names: Vec<&str> = result
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(names, expected);
        let codes: Vec<&str> = result.warnings.iter().map(|w| w.code.as_str()).collect();
        let listed = start == &child;
        assert_eq!(codes.is_empty(), listed, "{:?}", result.warnings);
        assert!(codes.iter().all(|code| *code == "scan.access_denied"));
    }
}

#[test]
fn a_directory_replaced_while_it_is_listed_keeps_the_metadata_of_its_own_files() {
    let temp = TempTree::new();
    let root = temp.path().join("root");
    let outside = temp.path().join("outside");
    let listed = root.join("listed");
    fs::create_dir_all(&listed).unwrap();
    fs::create_dir_all(outside.join("other")).unwrap();
    for file in ["a.txt", "b.txt", "c.txt"] {
        fs::write(listed.join(file), "own").unwrap();
        fs::write(outside.join("other").join(file), "of the namesake").unwrap();
    }
    let mut sizes = Vec::new();
    let mut replaced = false;
    let result = super::scan_each(
        std::slice::from_ref(&root),
        &[],
        &std::sync::atomic::AtomicBool::new(false),
        |entry| {
            if entry.name.ends_with(".txt") {
                if !std::mem::replace(&mut replaced, true) {
                    rename(&listed, &outside.join("moved"));
                    directory_link(&listed, &outside.join("other"));
                }
                sizes.push(entry.size);
            }
        },
    )
    .unwrap();
    assert_eq!(sizes, [Some(3); 3]);
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
}
