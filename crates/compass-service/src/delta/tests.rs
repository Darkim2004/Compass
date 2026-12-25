use super::*;
use crate::test_support::entry;

#[test]
fn rescanning_a_path_that_vanished_removes_it_without_an_issue() {
    use crate::test_support::TempDir;
    use std::sync::atomic::AtomicBool;

    let temp = TempDir::new();
    let roots = vec![temp.0.clone()];
    let cancel = AtomicBool::new(false);
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &cancel,
    };
    let vanished = temp.0.join("short-lived");
    let mut delta = Delta::default();
    delta.upsert(entry(&vanished.join("inside.txt").to_string_lossy()));
    rescan_into(&vanished, &scope, &mut delta);
    let parts = delta.finish();
    assert!(parts.path_issues.is_empty(), "{:?}", parts.path_issues);
    assert!(parts.upserts.is_empty());
    assert_eq!(
        parts.removals,
        vec![vanished.to_string_lossy().into_owned()]
    );
}

#[test]
fn rescanning_a_path_left_out_since_removes_it_unread() {
    use crate::test_support::TempDir;
    use std::sync::atomic::AtomicBool;

    let temp = TempDir::new();
    let roots = vec![temp.0.clone()];
    let mounted = temp.0.join("mounted");
    std::fs::create_dir_all(mounted.join("denied")).unwrap();
    let cancel = AtomicBool::new(false);
    let scope = Scope {
        roots: &roots,
        exclusions: std::slice::from_ref(&mounted),
        cancel: &cancel,
    };
    let denied = mounted.join("denied");
    let mut delta = Delta::default();
    rescan_into(&denied, &scope, &mut delta);
    let parts = delta.finish();
    assert!(parts.path_issues.is_empty(), "{:?}", parts.path_issues);
    assert!(parts.upserts.is_empty());
    assert_eq!(parts.removals, vec![denied.to_string_lossy().into_owned()]);
}

#[test]
fn rescanning_a_junction_below_a_root_indexes_only_the_link() {
    use crate::test_support::{directory_link, TempDir};
    use std::sync::atomic::AtomicBool;

    let temp = TempDir::new();
    let root = temp.0.join("root");
    let outside = temp.0.join("outside");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("inside.txt"), "x").unwrap();
    let link = root.join("link");
    directory_link(&link, &outside);
    let roots = vec![root];
    let cancel = AtomicBool::new(false);
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &cancel,
    };
    let mut delta = Delta::default();
    rescan_into(&link, &scope, &mut delta);
    let parts = delta.finish();
    assert!(parts.path_issues.is_empty(), "{:?}", parts.path_issues);
    assert_eq!(parts.removals, vec![link.to_string_lossy().into_owned()]);
    let paths = parts
        .upserts
        .iter()
        .map(|entry| entry.path.clone())
        .collect::<Vec<_>>();
    assert_eq!(paths, vec![link.to_string_lossy().into_owned()]);
    assert!(!parts.upserts[0].is_dir);
}

#[test]
fn rescanning_a_configured_root_that_is_a_junction_walks_its_target() {
    use crate::test_support::{directory_link, TempDir};
    use std::sync::atomic::AtomicBool;

    let temp = TempDir::new();
    let outside = temp.0.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("inside.txt"), "x").unwrap();
    let link = temp.0.join("link");
    directory_link(&link, &outside);
    let roots = vec![link.clone()];
    let cancel = AtomicBool::new(false);
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &cancel,
    };
    let mut delta = Delta::default();
    rescan_into(&link, &scope, &mut delta);
    let parts = delta.finish();
    assert!(parts.path_issues.is_empty(), "{:?}", parts.path_issues);
    assert!(parts.removals.is_empty(), "{:?}", parts.removals);
    let paths = parts
        .upserts
        .iter()
        .map(|entry| entry.path.clone())
        .collect::<Vec<_>>();
    assert!(
        paths.contains(&link.join("inside.txt").to_string_lossy().into_owned()),
        "{paths:?}"
    );
}

#[test]
fn rescanning_a_path_below_a_folder_that_became_a_junction_removes_it() {
    use crate::test_support::{directory_link, TempDir};
    use std::sync::atomic::AtomicBool;

    let temp = TempDir::new();
    let root = temp.0.join("root");
    let outside = temp.0.join("outside");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(outside.join("b")).unwrap();
    std::fs::write(outside.join("b").join("inside.txt"), "x").unwrap();
    directory_link(&root.join("a"), &outside);
    let reported = root.join("a").join("b");
    let roots = vec![root];
    let cancel = AtomicBool::new(false);
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &cancel,
    };
    let mut delta = Delta::default();
    delta.upsert(entry(&reported.join("x.txt").to_string_lossy()));
    delta.issue(
        &reported,
        Condition::warning(code::SCAN_ACCESS_DENIED, "denied")
            .with_path(reported.to_string_lossy().into_owned()),
    );
    rescan_into(&reported, &scope, &mut delta);
    let parts = delta.finish();
    assert_eq!(
        parts.removals,
        vec![reported.to_string_lossy().into_owned()]
    );
    assert!(parts.upserts.is_empty(), "{:?}", parts.upserts);
    assert!(parts.path_issues.is_empty(), "{:?}", parts.path_issues);
}

#[test]
fn a_walk_whose_start_was_refused_settles_only_what_a_link_above_settles() {
    use crate::test_support::{directory_link, TempDir};
    use std::sync::atomic::AtomicBool;

    let temp = TempDir::new();
    let root = temp.0.join("root");
    let outside = temp.0.join("outside");
    std::fs::create_dir_all(root.join("plain").join("denied")).unwrap();
    std::fs::create_dir_all(outside.join("denied")).unwrap();
    directory_link(&root.join("hop"), &outside);
    let roots = vec![root.clone()];
    let cancel = AtomicBool::new(false);
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &cancel,
    };
    for (above, replace, removed) in [
        ("plain", false, false),
        ("plain", true, false),
        ("hop", false, true),
        ("hop", true, true),
    ] {
        let path = root.join(above).join("denied");
        let refused = ScanResult {
            start_refused: true,
            ..ScanResult::default()
        };
        let mut delta = Delta::default();
        take_walk(&path, refused, replace, &scope, &mut delta);
        let parts = delta.finish();
        let path = path.to_string_lossy().into_owned();
        assert!(parts.rescanned.is_empty(), "{above}: {:?}", parts.rescanned);
        assert!(parts.upserts.is_empty() && parts.path_issues.is_empty());
        assert_eq!(parts.removals.contains(&path), removed, "{above} {replace}");
    }
}

#[test]
fn the_link_above_a_path_stops_at_the_deepest_root() {
    use crate::test_support::{directory_link, TempDir};
    use std::sync::atomic::AtomicBool;

    let temp = TempDir::new();
    let outside = temp.0.join("outside");
    std::fs::create_dir_all(outside.join("inner").join("deep")).unwrap();
    let root = temp.0.join("root");
    std::fs::create_dir_all(root.join("plain").join("sub")).unwrap();
    directory_link(&root.join("hop"), &outside);
    let nested = root.join("hop").join("inner");
    let roots = vec![root.clone(), nested.clone()];
    let cancel = AtomicBool::new(false);
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &cancel,
    };

    assert_eq!(scope.link_above(&root.join("plain")).unwrap(), None);
    assert_eq!(scope.link_above(&root).unwrap(), None);
    assert_eq!(
        scope
            .link_above(&root.join("plain").join("sub").join("f.txt"))
            .unwrap(),
        None
    );
    assert_eq!(scope.link_above(&root.join("hop")).unwrap(), None);
    assert_eq!(scope.link_above(&nested).unwrap(), None);
    assert_eq!(scope.link_above(&nested.join("deep")).unwrap(), None);
    let only_outer = vec![root.clone()];
    let scope = Scope {
        roots: &only_outer,
        exclusions: &[],
        cancel: &cancel,
    };
    assert_eq!(
        scope.link_above(&nested.join("deep")).unwrap(),
        Some(root.join("hop"))
    );
    assert_eq!(scope.link_above(&outside).unwrap(), None);
}

#[test]
fn only_reading_a_folders_contents_settles_its_conditions() {
    let denied =
        |path: &str| Condition::warning(code::SCAN_ACCESS_DENIED, "denied").with_path(path);
    let mut delta = Delta::default();
    delta.issue(Path::new("/w/private"), denied("/w/private"));
    delta.issue(Path::new("/w/a.txt"), denied("/w/a.txt"));
    delta.issue(Path::new("/w/b/c"), denied("/w/b/c"));
    delta.upsert(Entry {
        is_dir: true,
        ..entry("/w/private")
    });
    delta.upsert(entry("/w/a.txt"));
    delta.rescanned(Path::new("/w/b"));
    let parts = delta.finish();
    assert_eq!(parts.path_issues.keys().collect::<Vec<_>>(), ["/w/private"]);
    assert_eq!(parts.rescanned, ["/w/b"]);
}

#[test]
fn delta_batches_match_sequential_application() {
    let mut delta = Delta::default();
    delta.upsert(entry("/w/a.txt"));
    delta.issue(
        Path::new("/w/b.txt"),
        Condition::warning(code::SCAN_ACCESS_DENIED, "denied"),
    );
    delta.remove(Path::new("/w"));
    delta.upsert(entry("/w/c.txt"));
    delta.upsert(entry("/w-old/d.txt"));
    let parts = delta.finish();
    let paths: Vec<_> = parts
        .upserts
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    assert_eq!(paths, vec!["/w-old/d.txt", "/w/c.txt"]);
    assert_eq!(parts.removals, vec!["/w".to_string()]);
    assert!(parts.path_issues.is_empty());
}

#[cfg(windows)]
#[test]
fn a_removal_spelled_another_way_takes_the_entries_below_it() {
    let mut delta = Delta::default();
    delta.upsert(entry("C:\\w\\a.txt"));
    delta.remove(Path::new("C:\\W"));
    let parts = delta.finish();
    assert!(parts.upserts.is_empty());
    assert_eq!(parts.removals, vec!["C:\\W".to_string()]);
}

#[test]
fn a_folder_found_locked_keeps_its_row_and_nothing_below_it() {
    use std::sync::atomic::AtomicBool;

    let roots = ["/disk".into()];
    let cancel = AtomicBool::new(false);
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &cancel,
    };
    let folder = |path: &str| Entry {
        is_dir: true,
        ..entry(path)
    };
    let mut delta = Delta::default();
    delta.upsert(entry("/disk/home/letter.txt"));
    let home = EncryptedFolder {
        path: "/disk/home".into(),
        key: compass_windows::FolderKey([7; 16]),
        unlocked: false,
    };
    let walked = ScanResult {
        entries: vec![folder("/disk"), folder("/disk/home")],
        encrypted: vec![home.clone()],
        ..ScanResult::default()
    };
    take_walk(Path::new("/disk"), walked, false, &scope, &mut delta);
    assert_eq!(delta.encrypted, [home]);
    let parts = delta.finish();
    assert_eq!(parts.removals, ["/disk/home"]);
    let rows: Vec<String> = parts.upserts.into_iter().map(|entry| entry.path).collect();
    assert_eq!(rows, ["/disk", "/disk/home"]);
}
