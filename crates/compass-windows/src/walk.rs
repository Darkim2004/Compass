use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
#[cfg(not(windows))]
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{ensure, Result};
use compass_core::condition::code;
use compass_core::{path_identity_key, Condition, Entry};
#[cfg(not(windows))]
use walkdir::WalkDir;

const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const NAME_SURROGATE: u32 = 0x2000_0000;

#[derive(Debug, Default)]
pub struct ScanResult {
    pub entries: Vec<Entry>,
    pub warnings: Vec<Condition>,
    pub notices: Vec<Condition>,
    pub cancelled: bool,
    pub start_refused: bool,
}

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
        #[cfg(windows)]
        let finished =
            windows::walk_from(&start, below, &exclusions, cancel, &mut result, &mut sink);
        #[cfg(not(windows))]
        let finished = walk_from(&start, below, &exclusions, cancel, &mut result, &mut sink);
        if !finished {
            result.cancelled = true;
            return Ok(result);
        }
    }
    Ok(result)
}

#[cfg(not(windows))]
fn walk_from(
    start: &Path,
    below: Option<&Path>,
    exclusions: &[PathBuf],
    cancel: &AtomicBool,
    result: &mut ScanResult,
    sink: &mut dyn FnMut(Entry, Option<FileRef>),
) -> bool {
    let mut walker = WalkDir::new(start)
        .follow_links(false)
        .follow_root_links(below.is_none())
        .into_iter()
        .filter_entry(|entry| !is_excluded(&lexical_absolute(entry.path()), exclusions));
    while let Some(item) = walker.next() {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let entry = match item {
            Ok(entry) => entry,
            Err(error) if error.depth() > 0 && is_not_found(error.io_error()) => continue,
            Err(error) => {
                let message = match error.path() {
                    Some(path) => format!("cannot scan {}: {error}", path.display()),
                    None => format!("cannot scan path: {error}"),
                };
                result
                    .warnings
                    .push(unreadable(message, error.path(), error.io_error()));
                continue;
            }
        };
        let path = entry.path();
        let (Some(path_text), Some(name)) = (
            strict_os_string(path.as_os_str()),
            strict_os_string(entry.file_name()),
        ) else {
            if entry.file_type().is_dir() {
                walker.skip_current_dir();
            }
            result.notices.push(non_unicode_notice(
                entry.file_type().is_dir(),
                path.parent().unwrap_or(path),
            ));
            continue;
        };
        match fs::symlink_metadata(path) {
            Ok(metadata) => sink(entry_from_metadata(path_text, name, &metadata), None),
            Err(error) if entry.depth() > 0 && is_not_found(Some(&error)) => {}
            Err(error) => result.warnings.push(unreadable(
                format!("metadata unavailable for {}: {error}", path.display()),
                Some(path),
                Some(&error),
            )),
        }
    }
    true
}

fn non_unicode_notice(is_dir: bool, parent: &Path) -> Condition {
    let message = format!(
        "skipped {} with a non-Unicode name under {}",
        if is_dir {
            "a directory (and its contents)"
        } else {
            "an entry"
        },
        parent.display()
    );
    Condition::info(code::SCAN_NON_UNICODE, message).with_path(parent.display().to_string())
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

#[cfg(not(windows))]
fn is_not_found(error: Option<&std::io::Error>) -> bool {
    error.is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

fn lexical_absolute(path: &Path) -> PathBuf {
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

fn is_excluded(path: &Path, exclusions: &[PathBuf]) -> bool {
    #[cfg(windows)]
    {
        let folded = |path: &Path| {
            strict_os_string(path.as_os_str()).map(|value| compass_core::fold(&value))
        };
        let Some(path) = folded(path) else {
            return false;
        };
        exclusions.iter().any(|excluded| {
            let Some(excluded) = folded(excluded) else {
                return false;
            };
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

pub(crate) fn strict_os_string(value: &OsStr) -> Option<String> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        String::from_utf16(&value.encode_wide().collect::<Vec<_>>()).ok()
    }
    #[cfg(not(windows))]
    {
        value.to_str().map(str::to_owned)
    }
}

pub fn entry_from_metadata(path: String, name: String, metadata: &fs::Metadata) -> Entry {
    let is_dir = metadata.is_dir();
    #[cfg(not(windows))]
    let is_symlink = metadata.file_type().is_symlink();
    #[cfg(windows)]
    let attributes = {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes()
    };
    #[cfg(not(windows))]
    let attributes = {
        let mut attributes = 0;
        if metadata.permissions().readonly() {
            attributes |= 0x01;
        }
        if is_dir {
            attributes |= 0x10;
        } else if !is_symlink {
            attributes |= 0x20;
        }
        if name.starts_with('.') {
            attributes |= 0x02;
        }
        if is_symlink {
            attributes |= 0x400;
        }
        attributes
    };
    Entry {
        path,
        name,
        size: if is_dir { None } else { Some(metadata.len()) },
        created: metadata.created().ok().and_then(system_time_seconds),
        modified: metadata.modified().ok().and_then(system_time_seconds),
        is_dir,
        attributes,
    }
}

fn system_time_seconds(time: SystemTime) -> Option<i64> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(value) => i64::try_from(value.as_secs()).ok(),
        Err(error) => i64::try_from(error.duration().as_secs()).ok().map(|s| -s),
    }
}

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
