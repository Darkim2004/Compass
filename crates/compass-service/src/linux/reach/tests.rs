use super::*;
use crate::linux::test_trees::set_mode;
use crate::test_support::TempDir;
use std::fs;
use std::os::unix::fs::symlink;

const PASS: Reach = Reach {
    pass: true,
    list: false,
};

fn way(root: &Path) -> Reach {
    let account = Account {
        user: 54_321,
        groups: vec![54_321],
    };
    let ways = ways_to(&account, &[root.to_path_buf()]);
    assert_eq!(ways[0].root, root.to_string_lossy());
    ways[0].reach
}

#[test]
fn a_root_is_reached_through_every_folder_above_it() {
    let temp = TempDir::new();
    let (outer, inner) = (temp.0.join("outer"), temp.0.join("outer").join("inner"));
    fs::create_dir_all(&inner).unwrap();
    let root = inner.join("root");
    for (modes, expected) in [
        ((0o755, 0o755), Reach::FULL),
        ((0o711, 0o755), Reach::FULL),
        ((0o755, 0o711), PASS),
        ((0o755, 0o700), Reach::default()),
        ((0o700, 0o755), Reach::default()),
        ((0o744, 0o755), Reach::default()),
    ] {
        set_mode(&inner, modes.1);
        set_mode(&outer, modes.0);
        let found = way(&root);
        set_mode(&outer, 0o755);
        assert_eq!(found, expected, "{modes:?}");
    }
    set_mode(&inner, 0o755);
}

#[test]
fn nothing_is_above_the_root_of_the_system() {
    assert_eq!(way(Path::new("/")), Reach::FULL);
    assert_eq!(way(Path::new("/srv")), Reach::FULL);
}

#[test]
fn a_link_or_a_missing_folder_leads_nowhere() {
    let temp = TempDir::new();
    fs::create_dir(temp.0.join("target")).unwrap();
    symlink(temp.0.join("target"), temp.0.join("link")).unwrap();
    assert_eq!(way(&temp.0.join("target").join("root")), Reach::FULL);
    for above in ["link", "missing"] {
        let root = temp.0.join(above).join("root");
        assert_eq!(way(&root), Reach::default(), "{above}");
    }
}
