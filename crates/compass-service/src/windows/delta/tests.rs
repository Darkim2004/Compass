use super::*;
use crate::test_support::entry;

#[test]
fn rescanning_a_path_that_vanished_removes_it_without_an_issue() {
    use crate::windows::test_support::TempDir;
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

/// A link below a root is one entry of that root's walk, so rescanning
/// its path indexes the link and nothing of its target, and removes
/// whatever was indexed below that path before (issue #126). Removals
/// are applied before upserts, so the link stays.
#[test]
fn rescanning_a_junction_below_a_root_indexes_only_the_link() {
    use crate::windows::test_support::{junction, TempDir};
    use std::sync::atomic::AtomicBool;

    let temp = TempDir::new();
    let root = temp.0.join("root");
    let outside = temp.0.join("outside");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("inside.txt"), "x").unwrap();
    let link = root.join("link");
    junction(&link, &outside);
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

/// A configured root follows its own link, as a full scan does, and its
/// entries are named under the root's path (issue #126).
#[test]
fn rescanning_a_configured_root_that_is_a_junction_walks_its_target() {
    use crate::windows::test_support::{junction, TempDir};
    use std::sync::atomic::AtomicBool;

    let temp = TempDir::new();
    let outside = temp.0.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("inside.txt"), "x").unwrap();
    let link = temp.0.join("link");
    junction(&link, &outside);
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

/// A path reached through a folder that has since become a link is not
/// in what the root holds: it is removed with what the index and the
/// delta know under it, and nothing is read through the link (issue
/// #126).
#[test]
fn rescanning_a_path_below_a_folder_that_became_a_junction_removes_it() {
    use crate::windows::test_support::{junction, TempDir};
    use std::sync::atomic::AtomicBool;

    let temp = TempDir::new();
    let root = temp.0.join("root");
    let outside = temp.0.join("outside");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(outside.join("b")).unwrap();
    std::fs::write(outside.join("b").join("inside.txt"), "x").unwrap();
    junction(&root.join("a"), &outside);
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

/// `link_above` names the first link between the deepest root and the
/// path, and never the root's own path or the path itself (issue #126).
#[test]
fn the_link_above_a_path_stops_at_the_deepest_root() {
    use crate::windows::test_support::{junction, TempDir};
    use std::sync::atomic::AtomicBool;

    let temp = TempDir::new();
    let outside = temp.0.join("outside");
    std::fs::create_dir_all(outside.join("inner").join("deep")).unwrap();
    let root = temp.0.join("root");
    std::fs::create_dir_all(root.join("plain").join("sub")).unwrap();
    // A junction below the outer root, with a nested root below it.
    junction(&root.join("hop"), &outside);
    let nested = root.join("hop").join("inner");
    let roots = vec![root.clone(), nested.clone()];
    let cancel = AtomicBool::new(false);
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &cancel,
    };

    // A direct child of a root, and the root itself.
    assert_eq!(scope.link_above(&root.join("plain")).unwrap(), None);
    assert_eq!(scope.link_above(&root).unwrap(), None);
    // A folder below plain folders.
    assert_eq!(
        scope
            .link_above(&root.join("plain").join("sub").join("f.txt"))
            .unwrap(),
        None
    );
    // The link itself is not above itself.
    assert_eq!(scope.link_above(&root.join("hop")).unwrap(), None);
    // The deepest root is the boundary: its own way there is not checked.
    assert_eq!(scope.link_above(&nested).unwrap(), None);
    assert_eq!(scope.link_above(&nested.join("deep")).unwrap(), None);
    // Below a link of the outer root alone, the link is above.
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
    // A path under no root.
    assert_eq!(scope.link_above(&outside).unwrap(), None);
}

#[test]
fn only_reading_a_folders_contents_settles_its_conditions() {
    let denied =
        |path: &str| Condition::warning(code::SCAN_ACCESS_DENIED, "denied").with_path(path);
    let mut delta = Delta::default();
    delta.issue(Path::new("C:\\w\\private"), denied("C:\\w\\private"));
    delta.issue(Path::new("C:\\w\\a.txt"), denied("C:\\w\\a.txt"));
    delta.issue(Path::new("C:\\w\\b\\c"), denied("C:\\w\\b\\c"));
    // The folder's own metadata (a journal record): its condition stays.
    delta.upsert(Entry {
        is_dir: true,
        ..entry("C:\\w\\private")
    });
    // A file's metadata is all there is to read of it.
    delta.upsert(entry("C:\\w\\a.txt"));
    // A rescan settles everything under it.
    delta.rescanned(Path::new("C:\\w\\b"));
    let parts = delta.finish();
    assert_eq!(
        parts.path_issues.keys().collect::<Vec<_>>(),
        ["c:/w/private"]
    );
    assert_eq!(parts.rescanned, ["C:\\w\\b"]);
}

#[test]
fn delta_batches_match_sequential_application() {
    let mut delta = Delta::default();
    delta.upsert(entry("C:\\w\\a.txt"));
    delta.issue(
        Path::new("C:\\w\\b.txt"),
        Condition::warning(code::SCAN_ACCESS_DENIED, "denied"),
    );
    delta.remove(Path::new("C:\\W"));
    delta.upsert(entry("C:\\w\\c.txt"));
    delta.upsert(entry("C:\\w-old\\d.txt"));
    let parts = delta.finish();
    let paths: Vec<_> = parts
        .upserts
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    // a.txt was created then removed with its parent: it must not come back.
    assert_eq!(paths, vec!["C:\\w-old\\d.txt", "C:\\w\\c.txt"]);
    assert_eq!(parts.removals, vec!["C:\\W".to_string()]);
    assert!(parts.path_issues.is_empty());
}
