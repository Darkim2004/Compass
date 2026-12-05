use super::*;

fn paths(paths: &[&str]) -> Vec<PathBuf> {
    paths.iter().map(PathBuf::from).collect()
}

/// The drive letter as the volume, as `volume_root` gives it.
fn drive(path: &Path) -> Option<PathBuf> {
    let text = path.to_string_lossy();
    (text.len() >= 2 && text.as_bytes()[1] == b':')
        .then(|| PathBuf::from(format!("{}\\", &text[..2])))
}

#[test]
fn roots_on_one_volume_share_a_unit() {
    let units = group(
        &paths(&["C:\\Users", "D:\\", "c:\\Work", "\\\\server\\share"]),
        drive,
    );
    assert_eq!(
        units,
        [
            Unit {
                key: identity(Path::new("C:\\")),
                volume: PathBuf::from("C:\\"),
                roots: paths(&["C:\\Users", "c:\\Work"]),
            },
            Unit {
                key: identity(Path::new("D:\\")),
                volume: PathBuf::from("D:\\"),
                roots: paths(&["D:\\"]),
            },
            Unit {
                key: identity(Path::new("\\\\server\\share")),
                volume: PathBuf::from("\\\\server\\share"),
                roots: paths(&["\\\\server\\share"]),
            },
        ]
    );
    assert_eq!(
        unit_of(&units, Path::new("c:\\work\\a.txt")).map(|unit| &unit.key),
        Some(&units[0].key)
    );
    // On the volume, but under none of its roots.
    assert_eq!(unit_of(&units, Path::new("C:\\Windows")), None);
}

#[test]
fn an_entry_is_the_innermost_units_that_holds_it() {
    let volume = |root: &Path| {
        let text = root.to_string_lossy().to_lowercase();
        Some(if text.starts_with("c:\\mnt\\vol") {
            PathBuf::from("C:\\mnt\\vol")
        } else {
            drive(root)?
        })
    };
    let units = group(&paths(&["C:\\", "C:\\mnt\\vol"]), volume);
    let owner = |path: &str| owner_of(&units, Path::new(path)).map(|unit| unit.key.as_str());
    assert_eq!(owner("c:\\mnt\\vol\\a.txt"), Some(units[1].key.as_str()));
    assert_eq!(owner("C:\\mnt\\other.txt"), Some(units[0].key.as_str()));
    assert_eq!(owner("D:\\x"), None);
}

#[test]
fn a_saved_unit_leaves_whole_only_when_no_unit_indexed_now_shares_its_paths() {
    let units = group(&paths(&["C:\\Users", "\\\\server\\share\\a"]), drive);
    assert!(leaves_whole("d:", &units));
    assert!(leaves_whole("//server/share/b", &units));
    // Indexed now, under another spelling.
    assert!(!leaves_whole("C:", &units));
    // Under a volume indexed now, though not under its roots: a volume
    // mounted in a folder.
    assert!(!leaves_whole("c:/mnt/vol", &units));
    // Holding one indexed now.
    assert!(!leaves_whole("//server/share", &units));
    assert!(leaves_whole("c:", &[]));
}

#[test]
fn a_unit_sees_the_exclusions_inside_its_roots_and_those_holding_them() {
    let unit = &group(&paths(&["C:\\Users", "D:\\Data"]), drive)[0];
    let exclusions = paths(&["c:\\users\\me\\cache", "C:\\", "C:\\Temp", "D:\\Data\\x"]);
    assert_eq!(
        exclusions_of(unit, &exclusions),
        [&exclusions[0], &exclusions[1]]
    );
}
