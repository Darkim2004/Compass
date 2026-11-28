//! What is scanned, resumed and settled on its own: one unit per volume.
//!
//! A unit is a volume and the roots on it (or a root on no local volume,
//! on its own). Each unit is followed through its change journal or, when
//! it has none, watched; it resumes from the saved index on its own, and a
//! failure or a gap on it has only it scanned again (issue #93). A unit is
//! known by its key, the identity of its volume's root, which is also the
//! name the store knows a journaled volume by (`VolumeJournal::volume_key`).

use super::scope::{identity, path_eq, path_is_under};
use compass_windows::volume_root;
use std::path::{Path, PathBuf};

/// One volume's share of what is indexed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Unit {
    /// `identity(volume)`.
    pub(super) key: String,
    /// The volume's root (`C:\`), or the root itself when it is on no local
    /// volume.
    pub(super) volume: PathBuf,
    /// The roots on the volume, as configured.
    pub(super) roots: Vec<PathBuf>,
}

impl Unit {
    /// Whether `path` is at or under one of the unit's roots.
    pub(super) fn contains(&self, path: &Path) -> bool {
        self.roots.iter().any(|root| path_is_under(path, root))
    }
}

/// The units of `roots`, in the order their first root is listed: roots on
/// one volume share a unit.
pub(super) fn units_of(roots: &[PathBuf]) -> Vec<Unit> {
    group(roots, |root| volume_root(root).ok())
}

/// `units_of`, with `volume_of` saying which volume a root is on (`None`
/// when it is on no local volume).
fn group(roots: &[PathBuf], volume_of: impl Fn(&Path) -> Option<PathBuf>) -> Vec<Unit> {
    let mut units: Vec<Unit> = Vec::new();
    for root in roots {
        let volume = volume_of(root).unwrap_or_else(|| root.clone());
        match units.iter_mut().find(|unit| path_eq(&unit.volume, &volume)) {
            Some(unit) => unit.roots.push(root.clone()),
            None => units.push(Unit {
                key: identity(&volume),
                volume,
                roots: vec![root.clone()],
            }),
        }
    }
    units
}

/// The unit holding `path`, if any.
pub(super) fn unit_of<'a>(units: &'a [Unit], path: &Path) -> Option<&'a Unit> {
    units.iter().find(|unit| unit.contains(path))
}

/// The unit whose entry `path` is: the innermost unit holding it, since
/// the scan of a volume does not read a volume mounted in one of its
/// folders, which is a unit of its own.
pub(super) fn owner_of<'a>(units: &'a [Unit], path: &Path) -> Option<&'a Unit> {
    units
        .iter()
        .filter(|unit| unit.contains(path))
        .max_by_key(|unit| unit.key.len())
}

/// Whether the saved unit `key` can leave the index whole, now that `units`
/// are what is indexed (issue #97): it is none of them, and no volume of
/// theirs lies under it or holds it (a volume mounted in a folder of
/// another, a share under another), so nothing of theirs is under its key.
pub(super) fn leaves_whole(key: &str, units: &[Unit]) -> bool {
    let key = Path::new(key);
    units.iter().all(|unit| {
        let volume = Path::new(&unit.key);
        !path_is_under(key, volume) && !path_is_under(volume, key)
    })
}

/// The exclusions that matter to `unit`: those under one of its roots, and
/// those holding one (which leave it out altogether).
pub(super) fn exclusions_of<'a>(unit: &Unit, exclusions: &'a [PathBuf]) -> Vec<&'a PathBuf> {
    exclusions
        .iter()
        .filter(|excluded| {
            unit.roots
                .iter()
                .any(|root| path_is_under(excluded, root) || path_is_under(root, excluded))
        })
        .collect()
}

#[cfg(test)]
mod tests {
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
}
