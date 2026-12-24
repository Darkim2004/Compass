use crate::test_support::TempDir;
use compass_windows::{scan, scan_below_root};
use rustix::fs::{renameat_with, RenameFlags, CWD};
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

// What the scanner would know after reading again what a watch told.
pub(super) struct Index {
    pub(super) root: PathBuf,
    pub(super) known: BTreeSet<PathBuf>,
}

impl Index {
    pub(super) fn of(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            known: on_disk(root),
        }
    }

    pub(super) fn read_again(&mut self, changed: &HashSet<PathBuf>) {
        for path in changed {
            self.known.retain(|known| !known.starts_with(path));
            if path.symlink_metadata().is_ok() {
                let read = scan_below_root(&self.root, path, &[], &AtomicBool::new(false));
                let read = read.unwrap().entries.into_iter();
                self.known.extend(read.map(|entry| entry.path.into()));
            }
        }
    }
}

pub(super) fn on_disk(root: &Path) -> BTreeSet<PathBuf> {
    let found = scan(&[root.to_path_buf()], &[]).unwrap();
    found
        .entries
        .into_iter()
        .map(|entry| entry.path.into())
        .collect()
}

pub(super) fn root_in(temp: &TempDir) -> PathBuf {
    let root = temp.0.join("root");
    fs::create_dir_all(&root).unwrap();
    root
}

pub(super) fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

pub(super) struct Moves {
    pub(super) root: PathBuf,
    pub(super) outside: PathBuf,
}

impl Moves {
    pub(super) const KINDS: usize = 7;

    pub(super) fn in_a_new_tree(temp: &TempDir) -> Self {
        let (root, outside) = (root_in(temp), temp.0.join("outside"));
        fs::create_dir(&outside).unwrap();
        for top in 0..4 {
            fs::create_dir_all(root.join(format!("{top}/inner/deep-{top}"))).unwrap();
            fs::write(root.join(format!("{top}/inner/file")), "").unwrap();
        }
        Self { root, outside }
    }

    pub(super) fn make(&self, kind: usize, round: usize) {
        let at = |top: usize| self.root.join((top % 4).to_string());
        let (one, other) = (at(round), at(round + 1));
        match kind {
            0 => renameat_with(CWD, &one, CWD, &other, RenameFlags::EXCHANGE).unwrap(),
            1 => {
                fs::rename(&one, self.outside.join("away")).unwrap();
                fs::create_dir_all(one.join("inner/new")).unwrap();
                fs::rename(self.outside.join("away"), one.join("back")).unwrap();
            }
            2 => {
                fs::rename(one.join("inner"), self.root.join("twice")).unwrap();
                fs::rename(self.root.join("twice"), one.join("inner")).unwrap();
            }
            3 => {
                fs::remove_dir_all(&one).unwrap();
                fs::create_dir_all(one.join("inner/deep")).unwrap();
            }
            4 => {
                fs::rename(other.join("inner"), one.join("moved")).unwrap();
                fs::create_dir(other.join("inner")).unwrap();
                fs::remove_dir_all(one.join("moved")).unwrap();
            }
            5 => {
                let mode = [0o700, 0o755][round % 2];
                set_mode(&one, mode);
                set_mode(&other.join("inner"), mode);
            }
            _ => {
                let gone = self.outside.join(format!("gone-{round}"));
                fs::rename(one.join("inner"), gone).unwrap();
                fs::create_dir(one.join("inner")).unwrap();
            }
        }
    }
}
