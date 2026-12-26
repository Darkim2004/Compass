use compass_core::{Account, Reach, Way};
use compass_windows::{access_of, verbatim};
use std::path::{Path, PathBuf};

// Read for each request and not kept: the folders above a root may be in no index, and nothing watches them.
pub(super) fn ways_to(account: &Account, roots: &[PathBuf]) -> Vec<Way> {
    let way = |root: &PathBuf| Way {
        root: root.to_string_lossy().into_owned(),
        reach: reach_of(root, account),
    };
    roots.iter().map(way).collect()
}

fn reach_of(root: &Path, account: &Account) -> Reach {
    let mut above = root.ancestors().skip(1).map(|folder| into(folder, account));
    let Some(nearest) = above.next() else {
        return Reach::FULL;
    };
    let pass = nearest.pass && above.all(|folder| folder.pass);
    Reach {
        pass,
        list: pass && nearest.list,
    }
}

// Through a link nobody is let: what leads to its target is not asked.
fn into(folder: &Path, account: &Account) -> Reach {
    std::fs::symlink_metadata(verbatim(folder)).map_or_else(
        |_| Reach::default(),
        |metadata| access_of(folder, &metadata).reach(account),
    )
}

#[cfg(test)]
mod tests;
