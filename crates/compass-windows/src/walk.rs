use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{ensure, Result};
use compass_core::condition::code;
use compass_core::{path_identity_key, Condition, Entry};

#[cfg(not(windows))]
use linux::walk_from;
#[cfg(not(windows))]
pub use linux::{
    access_of, is_encrypted, is_locked, is_unlocked, subfolders, HeldRoot, ENCRYPTION_REQUESTS,
};
#[cfg(windows)]
use windows::walk_from;

const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const NAME_SURROGATE: u32 = 0x2000_0000;

#[derive(Debug, Default)]
pub struct ScanResult {
    pub entries: Vec<Entry>,
    pub warnings: Vec<Condition>,
    pub cancelled: bool,
    pub start_refused: bool,
    pub encrypted: Vec<EncryptedFolder>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncryptedFolder {
    pub path: PathBuf,
    pub key: FolderKey,
    pub unlocked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FolderKey(pub [u8; 16]);

pub fn scan(roots: &[PathBuf], exclusions: &[PathBuf]) -> Result<ScanResult> {
    scan_with_cancel(roots, exclusions, &AtomicBool::new(false))
}

pub fn scan_with_cancel(
    roots: &[PathBuf],
    exclusions: &[PathBuf],
    cancel: &AtomicBool,
) -> Result<ScanResult> {
    let mut entries = Vec::new();
    let mut result = scan_each(roots, exclusions, cancel, |entry| entries.push(entry))?;
    result.entries = entries;
    Ok(result)
}

pub fn scan_each(
    roots: &[PathBuf],
    exclusions: &[PathBuf],
    cancel: &AtomicBool,
    mut sink: impl FnMut(Entry),
) -> Result<ScanResult> {
    scan_each_with_refs(roots, exclusions, cancel, |entry, _| sink(entry))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileRef {
    pub id: u64,
    pub parent: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileStat {
    pub attributes: u32,
    pub reparse_tag: u32,
    pub size: u64,
    pub created: i64,
    pub modified: i64,
    pub links: u32,
}

impl FileStat {
    pub fn is_directory(&self) -> bool {
        is_walked_directory(self.attributes, self.reparse_tag)
    }
}

fn is_walked_directory(attributes: u32, reparse_tag: u32) -> bool {
    let is_link =
        attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 && reparse_tag & NAME_SURROGATE != 0;
    attributes & FILE_ATTRIBUTE_DIRECTORY != 0 && !is_link
}

pub fn scan_each_with_refs(
    roots: &[PathBuf],
    exclusions: &[PathBuf],
    cancel: &AtomicBool,
    sink: impl FnMut(Entry, Option<FileRef>),
) -> Result<ScanResult> {
    scan_starts(roots, None, exclusions, cancel, sink)
}

pub fn scan_below_root(
    root: &Path,
    start: &Path,
    exclusions: &[PathBuf],
    cancel: &AtomicBool,
) -> Result<ScanResult> {
    let (root, start) = (lexical_absolute(root), lexical_absolute(start));
    let (above, rest) = split_at(&root, &start);
    ensure!(
        identity(&above) == identity(&root) && !rest.as_os_str().is_empty(),
        "{} is not below {}",
        start.display(),
        root.display()
    );
    let mut entries = Vec::new();
    let mut result = scan_starts(&[start], Some(&root), exclusions, cancel, |entry, _| {
        entries.push(entry)
    })?;
    result.entries = entries;
    Ok(result)
}

fn identity(path: &Path) -> String {
    debug_assert!(
        path.to_str().is_some(),
        "{path:?} is not the text of a path"
    );
    path_identity_key(&path.to_string_lossy())
}

fn split_at<'a>(root: &Path, start: &'a Path) -> (PathBuf, &'a Path) {
    let mut components = start.components();
    let above = components
        .by_ref()
        .take(root.components().count())
        .collect();
    (above, components.as_path())
}

fn scan_starts(
    starts: &[PathBuf],
    below: Option<&Path>,
    exclusions: &[PathBuf],
    cancel: &AtomicBool,
    mut sink: impl FnMut(Entry, Option<FileRef>),
) -> Result<ScanResult> {
    let exclusions = exclusions
        .iter()
        .map(|p| lexical_absolute(p))
        .collect::<Vec<_>>();
    let mut result = ScanResult::default();
    for start in starts {
        let start = lexical_absolute(start);
        if is_excluded(&start, &exclusions) {
            continue;
        }
        if !walk_from(&start, below, &exclusions, cancel, &mut result, &mut sink) {
            result.cancelled = true;
            return Ok(result);
        }
    }
    Ok(result)
}

pub fn unreadable(
    message: String,
    path: Option<&Path>,
    error: Option<&std::io::Error>,
) -> Condition {
    let denied = error.is_some_and(|error| error.kind() == std::io::ErrorKind::PermissionDenied);
    let code = if denied {
        code::SCAN_ACCESS_DENIED
    } else {
        code::SCAN_FAILED
    };
    let condition = Condition::warning(code, message);
    match path {
        Some(path) => condition.with_path(path.display().to_string()),
        None => condition,
    }
}

pub fn lexical_absolute(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        use std::path::Component;
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

pub fn is_excluded(path: &Path, exclusions: &[PathBuf]) -> bool {
    debug_assert!(
        path.to_str().is_some(),
        "{path:?} is not the text of a path"
    );
    #[cfg(windows)]
    {
        let folded = |path: &Path| compass_core::fold(&path.to_string_lossy());
        let path = folded(path);
        exclusions.iter().any(|excluded| {
            let excluded = folded(excluded);
            let prefix = if excluded.ends_with('\\') {
                excluded
            } else {
                format!("{excluded}\\")
            };
            path == prefix.trim_end_matches('\\') || path.starts_with(&prefix)
        })
    }
    #[cfg(not(windows))]
    {
        exclusions.iter().any(|excluded| path.starts_with(excluded))
    }
}

pub fn entry_from_metadata(path: String, name: String, metadata: &fs::Metadata) -> Entry {
    let is_dir = metadata.is_dir();
    #[cfg(windows)]
    let (attributes, access, inode, linked) = {
        use std::os::windows::fs::MetadataExt;
        let access = compass_core::Access::Unknown;
        (metadata.file_attributes(), access, 0, false)
    };
    #[cfg(not(windows))]
    let (attributes, access, inode, linked) = {
        use std::os::unix::fs::MetadataExt;
        let attributes = linux::attributes(metadata.mode(), &name);
        let access = linux::access_of(Path::new(&path), metadata);
        let inode = if is_dir { 0 } else { metadata.ino() };
        (attributes, access, inode, !is_dir && metadata.nlink() > 1)
    };
    Entry {
        path,
        name,
        size: if is_dir { None } else { Some(metadata.len()) },
        created: metadata.created().ok().and_then(system_time_seconds),
        modified: metadata.modified().ok().and_then(system_time_seconds),
        is_dir,
        attributes,
        access,
        inode,
        linked,
    }
}

fn system_time_seconds(time: SystemTime) -> Option<i64> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(value) => i64::try_from(value.as_secs()).ok(),
        Err(error) => i64::try_from(error.duration().as_secs()).ok().map(|s| -s),
    }
}

#[cfg(not(windows))]
mod linux;
#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub use windows::FileIdReader;

#[cfg(not(windows))]
pub struct FileIdReader;

#[cfg(not(windows))]
impl FileIdReader {
    pub fn open(volume_path: &Path) -> Result<Self> {
        let _ = volume_path;
        anyhow::bail!("file-ID lookup is available only on Windows")
    }

    pub fn metadata(&self, id: u64) -> std::io::Result<FileStat> {
        let _ = id;
        Err(std::io::ErrorKind::Unsupported.into())
    }
}

#[cfg(test)]
mod tests;
