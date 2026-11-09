//! Windows file discovery and change notification support for Compass.
//! The scan path is portable; volume discovery and USN APIs are Windows-only.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvError, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use compass_core::Entry;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher as _};
use walkdir::WalkDir;

/// A recursive scan result. Per-entry failures are retained as warnings;
/// entries deliberately skipped (non-Unicode names) are reported as notices,
/// which describe a policy rather than a coverage failure.
#[derive(Debug, Default)]
pub struct ScanResult {
    pub entries: Vec<Entry>,
    pub warnings: Vec<String>,
    pub notices: Vec<String>,
    /// The walk stopped early because cancellation was requested.
    pub cancelled: bool,
}

/// Find mounted fixed disks on Windows; returns no roots on other platforms.
pub fn discover_roots() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        windows::discover_roots()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Recursively scan roots without following symlinks and prune excluded paths.
/// The walker reads directory entries and metadata only; it never opens file
/// contents, so indexing does not request hydration of placeholder file data.
pub fn scan(roots: &[PathBuf], exclusions: &[PathBuf]) -> Result<ScanResult> {
    scan_with_cancel(roots, exclusions, &AtomicBool::new(false))
}

/// [`scan`] that checks `cancel` between entries and returns early, with
/// `cancelled` set and a partial result, once it is raised.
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

/// [`scan_with_cancel`] that hands each entry to `sink` as soon as it is
/// read instead of collecting them, so a caller building an index never
/// holds the whole walk at once. The returned `entries` is empty.
pub fn scan_each(
    roots: &[PathBuf],
    exclusions: &[PathBuf],
    cancel: &AtomicBool,
    mut sink: impl FnMut(Entry),
) -> Result<ScanResult> {
    let exclusions = exclusions
        .iter()
        .map(|p| lexical_absolute(p))
        .collect::<Vec<_>>();
    let mut result = ScanResult::default();
    for root in roots {
        let root = lexical_absolute(root);
        if is_excluded(&root, &exclusions) {
            continue;
        }
        let mut walker = WalkDir::new(&root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| !is_excluded(&lexical_absolute(entry.path()), &exclusions));
        while let Some(item) = walker.next() {
            if cancel.load(Ordering::Relaxed) {
                result.cancelled = true;
                return Ok(result);
            }
            let entry = match item {
                Ok(entry) => entry,
                // A descendant removed during the walk is a normal race, not a
                // coverage gap: the path no longer exists to be indexed. A
                // missing root is still reported.
                Err(error) if error.depth() > 0 && is_not_found(error.io_error()) => continue,
                Err(error) => {
                    result.warnings.push(match error.path() {
                        Some(path) => format!("cannot scan {}: {error}", path.display()),
                        None => format!("cannot scan path: {error}"),
                    });
                    continue;
                }
            };
            let path = entry.path();
            let (Some(path_text), Some(name)) = (
                strict_os_string(path.as_os_str()),
                strict_os_string(entry.file_name()),
            ) else {
                // Every descendant shares the unrepresentable component.
                if entry.file_type().is_dir() {
                    walker.skip_current_dir();
                }
                result.notices.push(format!(
                    "skipped {} with a non-Unicode name under {}",
                    if entry.file_type().is_dir() {
                        "a directory (and its contents)"
                    } else {
                        "an entry"
                    },
                    path.parent().unwrap_or(path).display()
                ));
                continue;
            };
            match fs::symlink_metadata(path) {
                Ok(metadata) => sink(entry_from_metadata(path_text, name, &metadata)),
                Err(error) if entry.depth() > 0 && is_not_found(Some(&error)) => {}
                Err(error) => result.warnings.push(format!(
                    "metadata unavailable for {}: {error}",
                    path.display()
                )),
            }
        }
    }
    Ok(result)
}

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
        let Some(path) = strict_os_string(path.as_os_str()).map(|value| value.to_lowercase())
        else {
            return false;
        };
        exclusions.iter().any(|excluded| {
            let Some(excluded) =
                strict_os_string(excluded.as_os_str()).map(|value| value.to_lowercase())
            else {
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

fn strict_os_string(value: &OsStr) -> Option<String> {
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

fn entry_from_metadata(path: String, name: String, metadata: &fs::Metadata) -> Entry {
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

/// USN journal position; a changed journal ID requires a fresh enumeration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UsnCursor {
    pub journal_id: u64,
    pub next_usn: i64,
}

/// A file-system change returned by USN journal replay.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsnChange {
    pub file_reference_number: u64,
    pub parent_file_reference_number: u64,
    pub usn: i64,
    pub reason: u32,
    pub file_attributes: u32,
    /// The file name, with unpaired UTF-16 surrogates replaced by U+FFFD.
    pub name: String,
    /// False when `name` was lossily converted and cannot name the file.
    pub name_is_unicode: bool,
}

/// An NTFS seed entry paired with its stable file reference numbers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NtfsEntry {
    pub entry: Entry,
    pub file_reference_number: u64,
    pub parent_file_reference_number: u64,
}

/// One MFT record from a whole-volume enumeration: a name and its parent.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NtfsRecord {
    pub file_reference_number: u64,
    pub parent_file_reference_number: u64,
    /// The file name, with unpaired UTF-16 surrogates replaced by U+FFFD.
    pub name: String,
    /// False when `name` was lossily converted and cannot name the file.
    pub name_is_unicode: bool,
    pub attributes: u32,
}

/// Every named record on an NTFS volume plus the file reference number of
/// the volume's root directory, from which all reachable paths descend.
#[derive(Clone, Debug, Default)]
pub struct VolumeSnapshot {
    pub volume_root: PathBuf,
    pub root_file_reference_number: u64,
    pub records: Vec<NtfsRecord>,
}

/// The drive-letter root (`C:\`) of a local path.
pub fn volume_root(path: &Path) -> Result<PathBuf> {
    #[cfg(windows)]
    {
        windows::volume_root(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        anyhow::bail!("drive-letter volumes are available only on Windows")
    }
}

/// Enumerate every named record of the NTFS volume containing `path`.
/// Fails early with an error once `cancel` is raised.
pub fn enumerate_volume(path: &Path, cancel: &AtomicBool) -> Result<VolumeSnapshot> {
    #[cfg(windows)]
    {
        windows::enumerate_volume(path, cancel)
    }
    #[cfg(not(windows))]
    {
        let _ = (path, cancel);
        anyhow::bail!("NTFS enumeration is available only on Windows")
    }
}

/// Resolve the current DOS path of a file reference on the volume containing
/// `volume_path` by opening it by ID (no content access is requested).
pub fn path_from_file_reference(volume_path: &Path, file_reference_number: u64) -> Result<PathBuf> {
    #[cfg(windows)]
    {
        windows::path_from_file_reference(volume_path, file_reference_number)
    }
    #[cfg(not(windows))]
    {
        let _ = (volume_path, file_reference_number);
        anyhow::bail!("file-ID lookup is available only on Windows")
    }
}

/// The file reference number (NTFS file ID) of an existing file or directory.
/// Opens it without requesting any access to its contents.
pub fn file_reference_number(path: &Path) -> Result<u64> {
    #[cfg(windows)]
    {
        windows::file_reference_number(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        anyhow::bail!("file references are available only on Windows")
    }
}

/// USN reason bits carried by UsnChange::reason.
pub mod usn_reason {
    pub const DATA_OVERWRITE: u32 = 0x0000_0001;
    pub const DATA_EXTEND: u32 = 0x0000_0002;
    pub const DATA_TRUNCATION: u32 = 0x0000_0004;
    pub const NAMED_DATA_OVERWRITE: u32 = 0x0000_0010;
    pub const NAMED_DATA_EXTEND: u32 = 0x0000_0020;
    pub const NAMED_DATA_TRUNCATION: u32 = 0x0000_0040;
    pub const FILE_CREATE: u32 = 0x0000_0100;
    pub const FILE_DELETE: u32 = 0x0000_0200;
    pub const EA_CHANGE: u32 = 0x0000_0400;
    pub const SECURITY_CHANGE: u32 = 0x0000_0800;
    pub const RENAME_OLD_NAME: u32 = 0x0000_1000;
    pub const RENAME_NEW_NAME: u32 = 0x0000_2000;
    pub const INDEXABLE_CHANGE: u32 = 0x0000_4000;
    pub const BASIC_INFO_CHANGE: u32 = 0x0000_8000;
    pub const HARD_LINK_CHANGE: u32 = 0x0001_0000;
    pub const COMPRESSION_CHANGE: u32 = 0x0002_0000;
    pub const ENCRYPTION_CHANGE: u32 = 0x0004_0000;
    pub const OBJECT_ID_CHANGE: u32 = 0x0008_0000;
    pub const REPARSE_POINT_CHANGE: u32 = 0x0010_0000;
    pub const STREAM_CHANGE: u32 = 0x0020_0000;
    pub const TRANSACTED_CHANGE: u32 = 0x0040_0000;
    pub const INTEGRITY_CHANGE: u32 = 0x0080_0000;
    pub const CLOSE: u32 = 0x8000_0000;
}

/// Enumerate an NTFS subtree using the NTFS change journal.
pub fn enumerate_ntfs(root: &Path) -> Result<Vec<Entry>> {
    #[cfg(windows)]
    {
        windows::enumerate_ntfs_with_ids(root)
            .map(|items| items.into_iter().map(|item| item.entry).collect())
    }
    #[cfg(not(windows))]
    {
        let _ = root;
        anyhow::bail!("NTFS enumeration is available only on Windows")
    }
}

/// Enumerate an NTFS subtree and return each entry's file reference numbers.
/// The IDs let callers resolve journal replay records back to seeded paths.
pub fn enumerate_ntfs_with_ids(root: &Path) -> Result<Vec<NtfsEntry>> {
    #[cfg(windows)]
    {
        windows::enumerate_ntfs_with_ids(root)
    }
    #[cfg(not(windows))]
    {
        let _ = root;
        anyhow::bail!("NTFS enumeration is available only on Windows")
    }
}

/// Query the active journal ID and next USN for the root's volume.
pub fn query_usn_cursor(root: &Path) -> Result<UsnCursor> {
    #[cfg(windows)]
    {
        windows::query_usn_cursor(root)
    }
    #[cfg(not(windows))]
    {
        let _ = root;
        anyhow::bail!("USN journal access is available only on Windows")
    }
}

/// Return the next buffer of journal records after `cursor` and advance it.
/// One call returns at most one buffer (1 MiB); call again while the cursor
/// keeps advancing to drain the journal.
pub fn replay_usn_journal(root: &Path, cursor: &mut UsnCursor) -> Result<Vec<UsnChange>> {
    #[cfg(windows)]
    {
        windows::replay_usn_journal(root, cursor)
    }
    #[cfg(not(windows))]
    {
        let _ = (root, cursor);
        anyhow::bail!("USN journal access is available only on Windows")
    }
}

/// Recursive notification wrapper. The flag signals that a full scan is needed.
pub struct ChangeWatcher {
    watcher: RecommendedWatcher,
    receiver: Receiver<notify::Result<Event>>,
    rescan_required: Arc<AtomicBool>,
}

impl ChangeWatcher {
    /// Start recursive watches for each path.
    pub fn new(paths: &[PathBuf]) -> Result<Self> {
        let (sender, receiver) = mpsc::channel();
        let rescan_required = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&rescan_required);
        let watcher = notify::recommended_watcher(move |event: notify::Result<Event>| {
            match &event {
                Ok(event) if matches!(event.kind, notify::EventKind::Other) => {
                    flag.store(true, Ordering::Release)
                }
                Err(_) => flag.store(true, Ordering::Release),
                _ => {}
            }
            let _ = sender.send(event);
        })
        .context("create filesystem watcher")?;
        let mut this = Self {
            watcher,
            receiver,
            rescan_required,
        };
        for path in paths {
            this.watch(path)?;
        }
        Ok(this)
    }

    /// Add a recursive watch root.
    pub fn watch(&mut self, path: &Path) -> Result<()> {
        self.watcher
            .watch(path, RecursiveMode::Recursive)
            .with_context(|| format!("watch {}", path.display()))
    }

    /// Block until an event or watcher error is received.
    pub fn recv(&self) -> std::result::Result<notify::Result<Event>, RecvError> {
        self.receiver.recv()
    }

    /// Wait for an event up to timeout.
    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> std::result::Result<notify::Result<Event>, RecvTimeoutError> {
        self.receiver.recv_timeout(timeout)
    }

    /// Check whether the backend may have dropped events.
    pub fn needs_rescan(&self) -> bool {
        self.rescan_required.load(Ordering::Acquire)
    }

    /// Read and clear the rescan flag.
    pub fn take_rescan_required(&self) -> bool {
        self.rescan_required.swap(false, Ordering::AcqRel)
    }
}

#[cfg(windows)]
mod windows {
    use super::{NtfsEntry, UsnChange, UsnCursor};
    use anyhow::{anyhow, bail, ensure, Context, Result};
    use compass_core::Entry;
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::fs;
    use std::mem::size_of;
    use std::path::{Path, PathBuf};
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicBool, Ordering};

    type Handle = *mut c_void;
    const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;
    const GENERIC_READ: u32 = 0x8000_0000;
    const SHARE_READ_WRITE: u32 = 3;
    const OPEN_EXISTING: u32 = 3;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const DRIVE_FIXED: u32 = 3;
    const FILE_DEVICE_FILE_SYSTEM: u32 = 9;
    const METHOD_BUFFERED: u32 = 0;
    const METHOD_NEITHER: u32 = 3;
    // The transfer method is part of each code and must match the SDK
    // (winioctl.h); NTFS rejects any other value with ERROR_INVALID_FUNCTION.
    const FSCTL_ENUM_USN_DATA: u32 = ctl_code(44, METHOD_NEITHER);
    const FSCTL_READ_USN_JOURNAL: u32 = ctl_code(46, METHOD_NEITHER);
    const FSCTL_QUERY_USN_JOURNAL: u32 = ctl_code(61, METHOD_BUFFERED);
    const V2_HEADER: usize = 60;
    const BUFFER_SIZE: usize = 1024 * 1024;

    const fn ctl_code(function: u32, method: u32) -> u32 {
        (FILE_DEVICE_FILE_SYSTEM << 16) | (function << 2) | method
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetLogicalDrives() -> u32;
        fn GetDriveTypeW(path: *const u16) -> u32;
        fn CreateFileW(
            path: *const u16,
            access: u32,
            share: u32,
            security: *mut c_void,
            disposition: u32,
            flags: u32,
            template: Handle,
        ) -> Handle;
        fn DeviceIoControl(
            device: Handle,
            code: u32,
            input: *mut c_void,
            input_len: u32,
            output: *mut c_void,
            output_len: u32,
            returned: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
        fn GetLastError() -> u32;
        fn GetFileInformationByHandle(handle: Handle, info: *mut FileInformation) -> i32;
        fn OpenFileById(
            volume_hint: Handle,
            file_id: *const FileIdDescriptor,
            access: u32,
            share: u32,
            security: *mut c_void,
            flags: u32,
        ) -> Handle;
        fn GetFinalPathNameByHandleW(
            handle: Handle,
            path: *mut u16,
            length: u32,
            flags: u32,
        ) -> u32;
    }

    /// FILE_ID_DESCRIPTOR with the 64-bit `FileIdType` member of its union.
    /// The union is 16 bytes (FILE_ID_128), hence the trailing padding.
    #[repr(C)]
    struct FileIdDescriptor {
        size: u32,
        kind: u32,
        file_id: u64,
        _union_tail: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct FileInformation {
        attributes: u32,
        creation: FileTime,
        access: FileTime,
        write: FileTime,
        volume: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        index_high: u32,
        index_low: u32,
    }

    struct OwnedHandle(Handle);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            unsafe {
                if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                    CloseHandle(self.0);
                }
            }
        }
    }

    #[derive(Clone, Debug)]
    struct Record {
        id: u64,
        parent: u64,
        usn: i64,
        reason: u32,
        attributes: u32,
        name: String,
        name_is_unicode: bool,
    }

    pub fn discover_roots() -> Vec<PathBuf> {
        let drives = unsafe { GetLogicalDrives() };
        (0..26)
            .filter_map(|index| {
                if drives & (1 << index) == 0 {
                    return None;
                }
                let root = format!("{}:\\", (b'A' + index as u8) as char);
                let wide = wide_null(&root);
                (unsafe { GetDriveTypeW(wide.as_ptr()) } == DRIVE_FIXED)
                    .then(|| PathBuf::from(root))
            })
            .collect()
    }

    pub fn enumerate_volume(path: &Path, cancel: &AtomicBool) -> Result<super::VolumeSnapshot> {
        let volume_path = volume_root(path)?;
        let root_id = file_reference(open_path(&volume_path)?.0)?;
        let records = enumerate_records(&volume_path, cancel)?
            .into_iter()
            .map(|record| super::NtfsRecord {
                file_reference_number: record.id,
                parent_file_reference_number: record.parent,
                name: record.name,
                name_is_unicode: record.name_is_unicode,
                attributes: record.attributes,
            })
            .collect();
        Ok(super::VolumeSnapshot {
            volume_root: volume_path,
            root_file_reference_number: root_id,
            records,
        })
    }

    pub fn enumerate_ntfs_with_ids(root: &Path) -> Result<Vec<NtfsEntry>> {
        let volume_path = volume_root(root)?;
        let root_handle = open_path(root)?;
        let root_id = file_reference(root_handle.0)?;
        let records = enumerate_records(&volume_path, &AtomicBool::new(false))?;
        build_subtree_entries(root, root_id, records)
    }

    fn enumerate_records(volume_path: &Path, cancel: &AtomicBool) -> Result<Vec<Record>> {
        let volume = open_volume(volume_path)?;
        let mut start = 0u64;
        let mut buffer = vec![0u8; BUFFER_SIZE];
        let mut records = Vec::new();
        loop {
            ensure!(
                !cancel.load(Ordering::Relaxed),
                "NTFS enumeration of {} was cancelled",
                volume_path.display()
            );
            let mut input = MftEnumData {
                start,
                low: 0,
                high: i64::MAX,
            };
            let mut returned = 0u32;
            let ok = unsafe {
                DeviceIoControl(
                    volume.0,
                    FSCTL_ENUM_USN_DATA,
                    (&mut input as *mut MftEnumData).cast(),
                    size_of::<MftEnumData>() as u32,
                    buffer.as_mut_ptr().cast(),
                    buffer.len() as u32,
                    &mut returned,
                    null_mut(),
                )
            };
            if ok == 0 {
                let error = unsafe { GetLastError() };
                if error == 38 {
                    break;
                } // ERROR_HANDLE_EOF
                bail!(
                    "FSCTL_ENUM_USN_DATA failed for {} (Win32 error {error})",
                    volume_path.display()
                );
            }
            ensure!(returned >= 8, "USN enumeration returned a truncated buffer");
            let next = get_u64(&buffer, 0)?;
            let page = parse_records(&buffer[8..returned as usize])?;
            if page.is_empty() || next <= start {
                break;
            }
            records.extend(page);
            start = next;
        }
        Ok(records)
    }

    fn build_subtree_entries(
        root: &Path,
        root_id: u64,
        records: Vec<Record>,
    ) -> Result<Vec<NtfsEntry>> {
        let map = records
            .into_iter()
            .map(|record| (record.id, record))
            .collect::<HashMap<_, _>>();
        let mut cache = HashMap::<u64, Option<PathBuf>>::new();
        let mut entries = Vec::new();
        if let Ok(metadata) = fs::symlink_metadata(root) {
            let root_text = super::strict_os_string(root.as_os_str())
                .ok_or_else(|| anyhow!("root contains non-Unicode native text"))?;
            let name = root
                .file_name()
                .and_then(super::strict_os_string)
                .unwrap_or_else(|| root_text.clone());
            entries.push(NtfsEntry {
                entry: super::entry_from_metadata(root_text, name, &metadata),
                file_reference_number: root_id,
                parent_file_reference_number: 0,
            });
        }
        for (&id, record) in &map {
            if id == root_id {
                continue;
            }
            if let Some(path) = record_path(id, root_id, root, &map, &mut cache, 0) {
                let is_dir = record.attributes & 0x10 != 0;
                entries.push(NtfsEntry {
                    entry: Entry {
                        path: super::strict_os_string(path.as_os_str())
                            .ok_or_else(|| anyhow!("NTFS path contains non-Unicode native text"))?,
                        name: record.name.clone(),
                        // USN timestamps describe journal events, not file
                        // modification times. Enrich these fields separately.
                        size: None,
                        created: None,
                        modified: None,
                        is_dir,
                        attributes: record.attributes,
                    },
                    file_reference_number: record.id,
                    parent_file_reference_number: record.parent,
                });
            }
        }
        Ok(entries)
    }

    fn record_path(
        id: u64,
        root_id: u64,
        root: &Path,
        records: &HashMap<u64, Record>,
        cache: &mut HashMap<u64, Option<PathBuf>>,
        depth: usize,
    ) -> Option<PathBuf> {
        if id == root_id {
            return Some(root.to_path_buf());
        }
        if let Some(path) = cache.get(&id) {
            return path.clone();
        }
        if depth > 512 {
            cache.insert(id, None);
            return None;
        }
        let record = records.get(&id)?;
        if !record.name_is_unicode {
            // Neither this record nor its descendants have a Unicode path.
            cache.insert(id, None);
            return None;
        }
        let parent = record_path(record.parent, root_id, root, records, cache, depth + 1);
        let path = parent.map(|parent| parent.join(&record.name));
        cache.insert(id, path.clone());
        path
    }

    pub fn query_usn_cursor(root: &Path) -> Result<UsnCursor> {
        let volume = open_volume(&volume_root(root)?)?;
        let mut output = [0u8; 80];
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                volume.0,
                FSCTL_QUERY_USN_JOURNAL,
                null_mut(),
                0,
                output.as_mut_ptr().cast(),
                output.len() as u32,
                &mut returned,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(last_error("FSCTL_QUERY_USN_JOURNAL"));
        }
        ensure!(returned >= 24, "USN query returned a truncated buffer");
        Ok(UsnCursor {
            journal_id: get_u64(&output, 0)?,
            next_usn: get_i64(&output, 16)?,
        })
    }

    pub fn replay_usn_journal(root: &Path, cursor: &mut UsnCursor) -> Result<Vec<UsnChange>> {
        let volume = open_volume(&volume_root(root)?)?;
        let current = query_usn_cursor(root)?;
        ensure!(
            current.journal_id == cursor.journal_id,
            "USN journal changed; a fresh enumeration is required"
        );
        let mut input = ReadJournalData {
            start: cursor.next_usn,
            reason_mask: u32::MAX,
            return_only_on_close: 0,
            timeout: 0,
            bytes_to_wait: 0,
            journal_id: cursor.journal_id,
        };
        let mut output = vec![0u8; BUFFER_SIZE];
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                volume.0,
                FSCTL_READ_USN_JOURNAL,
                (&mut input as *mut ReadJournalData).cast(),
                size_of::<ReadJournalData>() as u32,
                output.as_mut_ptr().cast(),
                output.len() as u32,
                &mut returned,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(last_error("FSCTL_READ_USN_JOURNAL"));
        }
        ensure!(returned >= 8, "USN read returned a truncated buffer");
        let next = get_i64(&output, 0)?;
        let changes = parse_records(&output[8..returned as usize])?
            .into_iter()
            .map(|record| UsnChange {
                file_reference_number: record.id,
                parent_file_reference_number: record.parent,
                usn: record.usn,
                reason: record.reason,
                file_attributes: record.attributes,
                name: record.name,
                name_is_unicode: record.name_is_unicode,
            })
            .collect();
        cursor.next_usn = next;
        Ok(changes)
    }

    #[repr(C)]
    struct MftEnumData {
        start: u64,
        low: i64,
        high: i64,
    }
    #[repr(C)]
    struct ReadJournalData {
        start: i64,
        reason_mask: u32,
        return_only_on_close: u32,
        timeout: u64,
        bytes_to_wait: u64,
        journal_id: u64,
    }

    fn parse_records(bytes: &[u8]) -> Result<Vec<Record>> {
        let mut output = Vec::new();
        let mut offset = 0usize;
        while offset < bytes.len() {
            ensure!(bytes.len() - offset >= 8, "truncated USN record header");
            let len = get_u32(bytes, offset)? as usize;
            ensure!(len >= V2_HEADER, "invalid USN record length {len}");
            ensure!(
                len <= bytes.len() - offset,
                "USN record exceeds returned buffer"
            );
            let record = &bytes[offset..offset + len];
            if get_u16(record, 4)? == 2 {
                let name_len = get_u16(record, 56)? as usize;
                let name_offset = get_u16(record, 58)? as usize;
                ensure!(name_offset >= V2_HEADER, "invalid USN filename offset");
                ensure!(name_len % 2 == 0, "USN filename has odd byte length");
                ensure!(
                    name_offset <= len && name_len <= len - name_offset,
                    "USN filename exceeds record"
                );
                let units = record[name_offset..name_offset + name_len]
                    .chunks_exact(2)
                    .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]))
                    .collect::<Vec<_>>();
                // One unrepresentable name must not fail the whole buffer:
                // keep the record (its ID and parent still matter for path
                // resolution) and let callers skip indexing it.
                let (name, name_is_unicode) = match String::from_utf16(&units) {
                    Ok(name) => (name, true),
                    Err(_) => (String::from_utf16_lossy(&units), false),
                };
                output.push(Record {
                    id: get_u64(record, 8)?,
                    parent: get_u64(record, 16)?,
                    usn: get_i64(record, 24)?,
                    reason: get_u32(record, 40)?,
                    attributes: get_u32(record, 52)?,
                    name,
                    name_is_unicode,
                });
            }
            offset += len;
        }
        Ok(output)
    }

    fn open_volume(root: &Path) -> Result<OwnedHandle> {
        let letter = drive_letter(root)?;
        open_handle(
            &format!(r"\\.\{letter}:"),
            GENERIC_READ,
            FILE_ATTRIBUTE_NORMAL,
        )
        .with_context(|| format!("open volume for {}", root.display()))
    }
    fn open_path(path: &Path) -> Result<OwnedHandle> {
        let path_text = super::strict_os_string(path.as_os_str())
            .ok_or_else(|| anyhow!("path contains non-Unicode native text"))?;
        open_handle(&path_text, 0, FILE_FLAG_BACKUP_SEMANTICS)
            .with_context(|| format!("open {} to obtain its file reference", path.display()))
    }
    fn open_handle(path: &str, access: u32, flags: u32) -> Result<OwnedHandle> {
        let wide = wide_null(path);
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                SHARE_READ_WRITE,
                null_mut(),
                OPEN_EXISTING,
                flags,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            Err(last_error("CreateFileW"))
        } else {
            Ok(OwnedHandle(handle))
        }
    }
    pub fn path_from_file_reference(volume_path: &Path, id: u64) -> Result<PathBuf> {
        let hint = open_path(&volume_root(volume_path)?)?;
        let descriptor = FileIdDescriptor {
            size: size_of::<FileIdDescriptor>() as u32,
            kind: 0, // FileIdType
            file_id: id,
            _union_tail: 0,
        };
        let handle = unsafe {
            OpenFileById(
                hint.0,
                &descriptor,
                0,
                SHARE_READ_WRITE | 4, // read, write and delete sharing
                null_mut(),
                FILE_FLAG_BACKUP_SEMANTICS,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(last_error("OpenFileById"));
        }
        let handle = OwnedHandle(handle);
        let mut buffer = vec![0u16; 512];
        loop {
            let length = unsafe {
                GetFinalPathNameByHandleW(handle.0, buffer.as_mut_ptr(), buffer.len() as u32, 0)
            } as usize;
            if length == 0 {
                return Err(last_error("GetFinalPathNameByHandleW"));
            }
            if length < buffer.len() {
                buffer.truncate(length);
                break;
            }
            // On truncation the return value is the required size, including NUL.
            buffer.resize(length, 0);
        }
        let text = String::from_utf16(&buffer)
            .map_err(|_| anyhow!("file ID {id} resolves to a non-Unicode path"))?;
        let path = text
            .strip_prefix(r"\\?\")
            .filter(|path| !path.starts_with(r"UNC\"))
            .ok_or_else(|| anyhow!("file ID {id} resolved to an unexpected path form {text}"))?;
        Ok(PathBuf::from(path))
    }

    fn file_reference(handle: Handle) -> Result<u64> {
        let mut info = FileInformation::default();
        if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
            return Err(last_error("GetFileInformationByHandle"));
        }
        Ok(((info.index_high as u64) << 32) | info.index_low as u64)
    }
    pub fn file_reference_number(path: &Path) -> Result<u64> {
        file_reference(open_path(path)?.0)
    }
    pub fn volume_root(root: &Path) -> Result<PathBuf> {
        Ok(PathBuf::from(format!("{}:\\", drive_letter(root)?)))
    }
    fn drive_letter(root: &Path) -> Result<char> {
        use std::os::windows::ffi::OsStrExt;
        let prefix = root.as_os_str().encode_wide().take(2).collect::<Vec<_>>();
        ensure!(
            prefix.len() == 2 && prefix[1] == b':' as u16,
            "{} is not on a local drive",
            root.display()
        );
        ensure!(
            prefix[0] <= 0x7f,
            "{} has an invalid drive letter",
            root.display()
        );
        Ok((prefix[0] as u8 as char).to_ascii_uppercase())
    }
    fn wide_null(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }
    fn last_error(operation: &str) -> anyhow::Error {
        anyhow!("{operation} failed with Win32 error {}", unsafe {
            GetLastError()
        })
    }
    fn get_u16(bytes: &[u8], offset: usize) -> Result<u16> {
        let value = bytes
            .get(offset..offset + 2)
            .ok_or_else(|| anyhow!("truncated USN field"))?;
        Ok(u16::from_le_bytes([value[0], value[1]]))
    }
    fn get_u32(bytes: &[u8], offset: usize) -> Result<u32> {
        let value = bytes
            .get(offset..offset + 4)
            .ok_or_else(|| anyhow!("truncated USN field"))?;
        Ok(u32::from_le_bytes(value.try_into().unwrap()))
    }
    fn get_u64(bytes: &[u8], offset: usize) -> Result<u64> {
        let value = bytes
            .get(offset..offset + 8)
            .ok_or_else(|| anyhow!("truncated USN field"))?;
        Ok(u64::from_le_bytes(value.try_into().unwrap()))
    }
    fn get_i64(bytes: &[u8], offset: usize) -> Result<i64> {
        Ok(get_u64(bytes, offset)? as i64)
    }

    #[cfg(test)]
    mod tests {
        use super::{parse_records, V2_HEADER};
        fn sample() -> Vec<u8> {
            let name = "a.txt"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect::<Vec<_>>();
            let len = V2_HEADER + name.len();
            let mut record = vec![0u8; len];
            record[0..4].copy_from_slice(&(len as u32).to_le_bytes());
            record[4..6].copy_from_slice(&2u16.to_le_bytes());
            record[8..16].copy_from_slice(&22u64.to_le_bytes());
            record[16..24].copy_from_slice(&11u64.to_le_bytes());
            record[24..32].copy_from_slice(&123i64.to_le_bytes());
            record[32..40].copy_from_slice(&456i64.to_le_bytes());
            record[56..58].copy_from_slice(&(name.len() as u16).to_le_bytes());
            record[58..60].copy_from_slice(&(V2_HEADER as u16).to_le_bytes());
            record[V2_HEADER..].copy_from_slice(&name);
            record
        }
        #[test]
        fn parses_a_checked_v2_record() {
            let records = parse_records(&sample()).unwrap();
            assert_eq!(records.len(), 1);
            assert_eq!(records[0].name, "a.txt");
            assert_eq!(records[0].id, 22);
        }
        #[test]
        fn rejects_a_record_past_the_buffer() {
            let mut bytes = sample();
            bytes[0..4].copy_from_slice(&4096u32.to_le_bytes());
            assert!(parse_records(&bytes).is_err());
        }
        #[test]
        fn rejects_a_filename_past_the_record() {
            let mut bytes = sample();
            bytes[56..58].copy_from_slice(&512u16.to_le_bytes());
            assert!(parse_records(&bytes).is_err());
        }

        #[test]
        fn keeps_a_record_with_an_unpaired_surrogate_name() {
            let mut bytes = sample();
            // Replace the first UTF-16 unit of "a.txt" with a lone surrogate.
            bytes[V2_HEADER..V2_HEADER + 2].copy_from_slice(&0xD800u16.to_le_bytes());
            let records = parse_records(&bytes).unwrap();
            assert_eq!(records.len(), 1);
            assert!(!records[0].name_is_unicode);
            assert_eq!(records[0].name, "\u{FFFD}.txt");
            assert_eq!(records[0].id, 22);
        }

        #[test]
        fn resolves_a_directory_path_from_its_file_reference() {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!("compass-frn-{nonce}"));
            std::fs::create_dir(&dir).unwrap();
            let result = (|| -> anyhow::Result<std::path::PathBuf> {
                let id = super::file_reference(super::open_path(&dir)?.0)?;
                super::path_from_file_reference(&dir, id)
            })();
            let expected = std::fs::canonicalize(&dir).unwrap();
            std::fs::remove_dir(&dir).unwrap();
            let expected = expected.to_string_lossy();
            let expected = expected.strip_prefix(r"\\?\").unwrap_or(&expected);
            assert_eq!(
                compass_core::path_identity_key(&result.unwrap().to_string_lossy()),
                compass_core::path_identity_key(expected)
            );
        }

        #[test]
        fn fsctl_codes_match_the_windows_sdk() {
            assert_eq!(super::FSCTL_ENUM_USN_DATA, 0x0009_00B3);
            assert_eq!(super::FSCTL_READ_USN_JOURNAL, 0x0009_00BB);
            assert_eq!(super::FSCTL_QUERY_USN_JOURNAL, 0x0009_00F4);
        }

        #[test]
        fn unknown_file_reference_is_an_error() {
            assert!(
                super::path_from_file_reference(&std::env::temp_dir(), 0x0000_ffff_ffff_fff0)
                    .is_err()
            );
        }

        #[test]
        #[ignore = "requires an administrator and a local NTFS temporary directory"]
        fn live_ntfs_enumeration_and_journal() {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir().join(format!("compass-usn-{nonce}"));
            std::fs::create_dir(&root).unwrap();
            let first_name = format!("probe-{nonce}.txt");
            let second_name = format!("renamed-{nonce}.txt");
            let first = root.join(&first_name);
            let second = root.join(&second_name);
            let result = (|| -> anyhow::Result<()> {
                let mut cursor = super::query_usn_cursor(&root)?;
                std::fs::write(&first, b"probe")?;
                let entries = super::enumerate_ntfs_with_ids(&root)?;
                anyhow::ensure!(
                    entries
                        .iter()
                        .any(|item| item.entry.name == first_name && item.entry.size.is_none()),
                    "file missing from name-only seed"
                );
                std::fs::rename(&first, &second)?;
                std::fs::remove_file(&second)?;
                let target = super::query_usn_cursor(&root)?.next_usn;
                let mut reasons = 0u32;
                for _ in 0..1024 {
                    for event in super::replay_usn_journal(&root, &mut cursor)? {
                        if event.name == first_name || event.name == second_name {
                            reasons |= event.reason;
                        }
                    }
                    if cursor.next_usn >= target {
                        break;
                    }
                }
                let expected = crate::usn_reason::FILE_CREATE
                    | crate::usn_reason::FILE_DELETE
                    | crate::usn_reason::RENAME_NEW_NAME;
                anyhow::ensure!(
                    reasons & expected == expected,
                    "journal missed expected create/rename/delete events: {reasons:x}"
                );
                Ok(())
            })();
            let _ = std::fs::remove_file(first);
            let _ = std::fs::remove_file(second);
            std::fs::remove_dir(root).unwrap();
            result.unwrap();
        }
    }
}

#[cfg(test)]
mod scan_tests {
    use super::scan;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempTree(PathBuf);

    impl TempTree {
        fn new() -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "compass-windows-test-{}-{unique}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn scan_prunes_exclusions_and_keeps_other_metadata() {
        let temp = TempTree::new();
        let root = temp.path().join("root");
        let included = root.join("included");
        let excluded = root.join("private");
        fs::create_dir_all(&included).unwrap();
        fs::create_dir_all(&excluded).unwrap();
        fs::write(included.join("visible.txt"), "content").unwrap();
        fs::write(excluded.join("hidden.txt"), "content").unwrap();

        let result = scan(std::slice::from_ref(&root), std::slice::from_ref(&excluded)).unwrap();
        let paths = result
            .entries
            .iter()
            .map(|entry| PathBuf::from(&entry.path))
            .collect::<Vec<_>>();
        assert!(paths.contains(&root));
        assert!(paths.contains(&included));
        assert!(paths.contains(&included.join("visible.txt")));
        assert!(!paths.iter().any(|path| path.starts_with(&excluded)));
        let file = result
            .entries
            .iter()
            .find(|entry| entry.name == "visible.txt")
            .unwrap();
        assert_eq!(file.size, Some(7));
        assert!(!file.is_dir);
        assert!(result.warnings.is_empty());
    }

    #[test]
    fn missing_roots_are_reported_and_do_not_abort_scan() {
        let temp = TempTree::new();
        let missing = temp.path().join("missing");
        let existing = temp.path().join("existing");
        fs::create_dir_all(&existing).unwrap();
        fs::write(existing.join("ok.txt"), "ok").unwrap();

        let result = scan(&[missing.clone(), existing.clone()], &[]).unwrap();
        assert!(result.entries.iter().any(|entry| entry.name == "ok.txt"));
        assert!(result
            .warnings
            .iter()
            .any(|warning| warning.contains("missing")));
    }

    #[test]
    fn cancelled_scan_stops_and_reports_it() {
        let temp = TempTree::new();
        fs::write(temp.path().join("a.txt"), "a").unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(true);
        let result = super::scan_with_cancel(&[temp.path().to_path_buf()], &[], &cancel).unwrap();
        assert!(result.cancelled);
        assert!(result.entries.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn scan_does_not_follow_symlinks_and_can_exclude_them() {
        use std::os::unix::fs::symlink;

        let temp = TempTree::new();
        let root = temp.path().join("root");
        let target = temp.path().join("target");
        let alias = root.join("alias");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("secret.txt"), "secret").unwrap();
        symlink(&target, &alias).unwrap();

        let result = scan(std::slice::from_ref(&root), &[]).unwrap();
        let paths = result
            .entries
            .iter()
            .map(|entry| PathBuf::from(&entry.path))
            .collect::<Vec<_>>();
        assert!(paths.contains(&alias));
        assert!(!paths.contains(&alias.join("secret.txt")));

        let excluded = scan(&[root], std::slice::from_ref(&alias)).unwrap();
        assert!(!excluded.entries.iter().any(|entry| {
            Path::new(&entry.path) == alias || Path::new(&entry.path).starts_with(&alias)
        }));
    }

    #[cfg(windows)]
    #[test]
    fn scan_prunes_and_does_not_follow_excluded_junctions() {
        use std::process::Command;

        let temp = TempTree::new();
        let root = temp.path().join("root");
        let target = temp.path().join("target");
        let junction = root.join("junction");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("secret.txt"), "secret").unwrap();
        let output = Command::new("cmd.exe")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&target)
            .output()
            .expect("run mklink to create a test junction");
        assert!(
            output.status.success(),
            "could not create test junction: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let result = scan(std::slice::from_ref(&root), &[]).unwrap();
        let paths = result
            .entries
            .iter()
            .map(|entry| PathBuf::from(&entry.path))
            .collect::<Vec<_>>();
        assert!(paths.contains(&junction));
        assert!(!paths.contains(&junction.join("secret.txt")));

        let excluded = scan(&[root], std::slice::from_ref(&junction)).unwrap();
        assert!(!excluded.entries.iter().any(|entry| {
            Path::new(&entry.path) == junction || Path::new(&entry.path).starts_with(&junction)
        }));
    }

    #[cfg(windows)]
    #[test]
    fn scan_skips_unpaired_utf16_names_with_a_notice() {
        use std::os::windows::ffi::OsStringExt;

        let temp = TempTree::new();
        let root = temp.path().join("root");
        fs::create_dir_all(&root).unwrap();
        let invalid_name = std::ffi::OsString::from_wide(&[0xD800]);
        if fs::write(root.join(invalid_name), "file").is_err() {
            eprintln!("filesystem does not permit this unpaired UTF-16 fixture");
            return;
        }

        let result = scan(&[root], &[]).unwrap();
        // A lossy conversion would have produced U+FFFD REPLACEMENT CHARACTER.
        assert!(result
            .entries
            .iter()
            .all(|entry| !entry.name.contains('\u{FFFD}')));
        assert!(result
            .notices
            .iter()
            .any(|notice| notice.contains("non-Unicode")));
        assert!(result.warnings.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn scan_skips_non_unicode_native_names_with_a_notice() {
        use std::os::unix::ffi::OsStringExt;

        let temp = TempTree::new();
        let root = temp.path().join("root");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(std::ffi::OsString::from_vec(vec![0xff])), "file").unwrap();

        let result = scan(&[root], &[]).unwrap();
        // A lossy conversion would have produced U+FFFD REPLACEMENT CHARACTER.
        assert!(result
            .entries
            .iter()
            .all(|entry| !entry.name.contains('\u{FFFD}')));
        assert!(result
            .notices
            .iter()
            .any(|notice| notice.contains("non-Unicode")));
        assert!(result.warnings.is_empty());
    }
}
