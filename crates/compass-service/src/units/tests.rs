use super::*;
#[cfg(windows)]
use crate::test_support::{directory_link, TempDir};

fn paths(paths: &[&str]) -> Vec<PathBuf> {
    paths.iter().map(PathBuf::from).collect()
}

fn mount(path: &Path) -> Option<PathBuf> {
    path.starts_with("/mnt")
        .then(|| path.components().take(3).collect())
}

#[cfg(windows)]
fn drive(path: &Path) -> Option<PathBuf> {
    let text = path.to_string_lossy();
    (text.len() >= 2 && text.as_bytes()[1] == b':')
        .then(|| PathBuf::from(format!("{}\\", &text[..2])))
}

#[test]
fn roots_on_one_volume_share_a_unit() {
    let units = group(
        &paths(&["/mnt/c/Users", "/mnt/d", "/mnt/c/Work", "/srv/share"]),
        mount,
    );
    assert_eq!(
        units,
        [
            Unit {
                key: identity(Path::new("/mnt/c")),
                volume: PathBuf::from("/mnt/c"),
                roots: paths(&["/mnt/c/Users", "/mnt/c/Work"]),
            },
            Unit {
                key: identity(Path::new("/mnt/d")),
                volume: PathBuf::from("/mnt/d"),
                roots: paths(&["/mnt/d"]),
            },
            Unit {
                key: identity(Path::new("/srv/share")),
                volume: PathBuf::from("/srv/share"),
                roots: paths(&["/srv/share"]),
            },
        ]
    );
    assert_eq!(
        unit_of(&units, Path::new("/mnt/c/Work/a.txt")).map(|unit| &unit.key),
        Some(&units[0].key)
    );
    assert_eq!(unit_of(&units, Path::new("/mnt/c/Windows")), None);
}

#[cfg(windows)]
#[test]
fn drives_and_shares_are_told_apart_whatever_their_spelling() {
    let units = group(
        &paths(&["C:\\Users", "c:\\Work", "\\\\server\\share\\a"]),
        drive,
    );
    assert_eq!(units.len(), 2);
    assert_eq!(
        unit_of(&units, Path::new("c:\\work\\a.txt")),
        Some(&units[0])
    );
    assert!(leaves_whole("d:", &units));
    assert!(leaves_whole("//server/share/b", &units));
    assert!(!leaves_whole("C:", &units));
    assert!(!leaves_whole("//server/share", &units));
    let exclusions = paths(&["c:\\users\\me\\cache", "C:\\", "D:\\Temp"]);
    assert_eq!(
        exclusions_of(&units[0], &exclusions),
        [&exclusions[0], &exclusions[1]]
    );
}

#[test]
fn an_entry_is_the_innermost_units_that_holds_it() {
    let volume = |root: &Path| {
        Some(if root.starts_with("/mnt/c/mnt/vol") {
            PathBuf::from("/mnt/c/mnt/vol")
        } else {
            mount(root)?
        })
    };
    let units = group(&paths(&["/mnt/c", "/mnt/c/mnt/vol"]), volume);
    let owner = |path: &str| unit_of(&units, Path::new(path)).map(|unit| unit.key.as_str());
    assert_eq!(owner("/mnt/c/mnt/vol/a.txt"), Some(units[1].key.as_str()));
    assert_eq!(owner("/mnt/c/mnt/other.txt"), Some(units[0].key.as_str()));
    assert_eq!(owner("/mnt/d/x"), None);

    let nested = |at: usize| -> Vec<&Unit> { nested_in(&units[at], &units).collect() };
    assert_eq!(nested(0), [&units[1]]);
    assert!(nested(1).is_empty());
    let excluded = paths(&["/mnt/c/mnt/vol/cache", "/mnt/c/Temp"]);
    assert_eq!(
        own_exclusions(&units[0], &units, &excluded),
        paths(&["/mnt/c/mnt/vol/cache", "/mnt/c/Temp", "/mnt/c/mnt/vol"])
    );
    assert_eq!(own_exclusions(&units[1], &units, &excluded), excluded[..1]);
}

#[cfg(windows)] // Elsewhere every root is a unit of its own.
#[test]
fn a_root_that_is_a_link_or_inside_one_is_a_unit_of_its_own() {
    let temp = TempDir::new();
    let (plain, link) = (temp.0.join("plain"), temp.0.join("link"));
    std::fs::create_dir_all(plain.join("deep")).unwrap();
    directory_link(&link, &plain);
    let trailing = PathBuf::from(format!("{}\\", link.display()));
    let below = link.join("deep");
    let missing = temp.0.join("missing");
    let roots = [
        plain.clone(),
        link.clone(),
        missing.clone(),
        below.clone(),
        plain.join("deep"),
    ];
    let units = units_of(&roots);
    let grouped: Vec<&[PathBuf]> = units.iter().map(|unit| unit.roots.as_slice()).collect();
    let on_the_drive = [plain.clone(), missing, plain.join("deep")];
    assert_eq!(
        grouped,
        [
            &on_the_drive[..],
            std::slice::from_ref(&link),
            std::slice::from_ref(&below)
        ]
    );
    let drive = volume_root(&plain).unwrap();
    assert!(units[0].is_drive() && units[0].volume == drive);
    for unit in &units[1..] {
        assert!(!unit.is_drive() && unit.is_on(&drive), "{unit:?}");
        assert_eq!(unit.volume, unit.roots[0]);
    }
    assert_eq!(units_of(&[trailing])[0].key, units[1].key);
}

#[cfg(windows)]
#[test]
fn a_root_whose_name_ends_in_a_space_is_classified_and_walked_as_one_folder() {
    use compass_windows::verbatim;

    let temp = TempDir::new();
    let (target, twin) = (temp.0.join("target"), temp.0.join("root"));
    for (folder, file) in [(&target, "linked.txt"), (&twin, "twin.txt")] {
        std::fs::create_dir(folder).unwrap();
        std::fs::write(folder.join(file), "x").unwrap();
    }
    let (staged, spaced) = (temp.0.join("staged"), temp.0.join("root "));
    directory_link(&staged, &target);
    std::fs::rename(&staged, verbatim(&spaced)).unwrap();

    let configured = PathBuf::from(format!("{}\\", spaced.display()));
    let units = units_of(std::slice::from_ref(&configured));
    assert!(!units[0].is_drive(), "{units:?}");
    let scope = Scope {
        roots: &units[0].roots,
        exclusions: &[],
        cancel: &AtomicBool::new(false),
    };
    let walked = scope.walk(scope.roots).unwrap();
    let paths: Vec<&Path> = walked
        .entries
        .iter()
        .map(|entry| Path::new(&entry.path))
        .collect();
    assert_eq!(paths, [spaced.as_path(), &spaced.join("linked.txt")]);
}

#[test]
fn a_saved_unit_leaves_whole_only_when_no_unit_indexed_now_shares_its_paths() {
    let units = group(&paths(&["/mnt/c/Users", "/srv/share/a"]), mount);
    assert!(leaves_whole("/mnt/d", &units));
    assert!(leaves_whole("/srv/share/b", &units));
    assert!(!leaves_whole("/mnt/c", &units));
    assert!(!leaves_whole("/mnt/c/mnt/vol", &units));
    assert!(!leaves_whole("/srv/share", &units));
    assert!(leaves_whole("/mnt/c", &[]));
}

#[test]
fn a_unit_sees_the_exclusions_inside_its_roots_and_those_holding_them() {
    let unit = &group(&paths(&["/mnt/c/Users", "/mnt/d/Data"]), mount)[0];
    let exclusions = paths(&[
        "/mnt/c/Users/me/cache",
        "/mnt/c",
        "/mnt/c/Temp",
        "/mnt/d/Data/x",
    ]);
    assert_eq!(
        exclusions_of(unit, &exclusions),
        [&exclusions[0], &exclusions[1]]
    );
}

#[cfg(not(windows))]
#[test]
fn what_is_mounted_below_a_root_is_left_out_unless_it_is_a_root_itself() {
    let mounted = left_out_below(Path::new("/dev")).unwrap();
    let mount = mounted.first().expect("a file system mounted below /dev");
    let units = units_of(&["/dev".into(), mount.clone()]);
    let cancel = AtomicBool::new(false);
    let whole = Scope {
        roots: &[],
        exclusions: &[],
        cancel: &cancel,
    };
    let inside = mount.join("x");
    let admits = |unit: &Unit, units: &[Unit], path: &Path| {
        let own = UnitScope::as_mounted(unit, units, &whole).unwrap();
        own.scope().contains(path)
    };

    assert!(admits(&units[0], &units[..1], Path::new("/dev/null")));
    assert!(!admits(&units[0], &units[..1], &inside));
    assert!(admits(&units[1], &units, &inside), "listed on its own");
    let own = UnitScope::as_mounted(&units[0], &units[..1], &whole).unwrap();
    let rows = own.scope().walk(&units[0].roots).unwrap().entries;
    assert!(rows.iter().any(|row| row.path == "/dev/null"));
    assert!(!rows
        .iter()
        .any(|row| path_is_under(Path::new(&row.path), mount)));
}
