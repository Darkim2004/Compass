use compass_windows::verbatim;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

// Holds nothing open, so that the root's file system can be unmounted.
pub(crate) struct Pin {
    root: PathBuf,
    identity: (u64, u64),
}

impl Pin {
    pub(crate) fn of(root: &Path) -> Option<Self> {
        Some(Self {
            root: root.to_path_buf(),
            identity: identity(root).ok()?,
        })
    }

    pub(crate) fn lost(&self) -> Option<&'static str> {
        match identity(&self.root) {
            Ok(now) if now == self.identity => None,
            Ok(_) => Some("its folder was renamed or moved"),
            Err(ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                Some("its folder was renamed or moved")
            }
            Err(_) => None,
        }
    }
}

fn identity(root: &Path) -> Result<(u64, u64), ErrorKind> {
    let found = std::fs::metadata(verbatim(root)).map_err(|error| error.kind())?;
    Ok((found.dev(), found.ino()))
}
