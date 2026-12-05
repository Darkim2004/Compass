//! Windows file discovery and USN change journal support for Compass.
//! The scan path is portable; volume discovery and USN APIs are Windows-only.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
#[cfg(not(windows))]
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use compass_core::condition::code;
use compass_core::{Condition, Entry};
#[cfg(not(windows))]
use walkdir::WalkDir;

/// A recursive scan result. Per-entry failures are retained as warnings;
/// entries deliberately skipped (non-Unicode names) are reported as notices,
/// which describe a policy rather than a coverage failure.
#[derive(Debug, Default)]
pub struct ScanResult {
    pub entries: Vec<Entry>,
    pub warnings: Vec<Condition>,
    pub notices: Vec<Condition>,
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
    scan_each_with_refs(roots, exclusions, cancel, |entry, _| sink(entry))
}

/// Where a walked entry lives on its volume: its file ID and the ID of
/// the directory listing it. On NTFS these are the file reference numbers
/// that MFT enumeration and the USN journal use, so a file found under a
/// second name (a hard link) is recognizable as the same file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileRef {
    pub id: u64,
    pub parent: u64,
}

/// [`scan_each`] that also reports each entry's [`FileRef`] when the file
/// system provides one: on Windows for everything below a root, wherever
/// directories can be listed with file IDs.
///
/// On Windows a directory is read in batches
/// (`GetFileInformationByHandleEx` with `FileIdBothDirectoryInfo`): one
/// call returns the names, sizes, timestamps, attributes and file IDs of
/// as many entries as fit a 64 KiB buffer, and no entry is opened. That
/// metadata is the directory's copy. NTFS refreshes it when a file is
/// closed, and for a file with several names only in the directory the
/// file was changed through, so a caller that needs the current values of
/// such files must read them from the file itself. A subdirectory's times
/// and attributes come from its own record instead, read on the handle
/// that opens it for listing: the copy lags whenever an entry was added to
/// or removed from it since it was last opened (issue #110).
///
/// Entries are reported directory by directory: the files and links in a
/// directory, then each of its subdirectories in turn, the subdirectory's
/// own entry first and then its contents. A directory's entry therefore
/// always arrives before anything in it, but a sibling's entry may arrive
/// after it.
pub fn scan_each_with_refs(
    roots: &[PathBuf],
    exclusions: &[PathBuf],
    cancel: &AtomicBool,
    sink: impl FnMut(Entry, Option<FileRef>),
) -> Result<ScanResult> {
    scan_starts(roots, true, exclusions, cancel, sink)
}

/// [`scan_with_cancel`] of a path below a root, as a walk of that root
/// reaches it (issue #126): a `start` that is a link (a junction or a
/// symbolic link) is reported as an entry and not followed, as the walk
/// lists every link below a root. Anything else is walked as a root is.
/// The caller checks that nothing between the root and `start` is a link.
pub fn scan_below_root(
    start: &Path,
    exclusions: &[PathBuf],
    cancel: &AtomicBool,
) -> Result<ScanResult> {
    let mut entries = Vec::new();
    let mut result = scan_starts(
        &[start.to_path_buf()],
        false,
        exclusions,
        cancel,
        |entry, _| entries.push(entry),
    )?;
    result.entries = entries;
    Ok(result)
}

/// Walk each of `starts`, following one that is a link to a directory
/// only when `follow_start_links` (a root's own link).
fn scan_starts(
    starts: &[PathBuf],
    follow_start_links: bool,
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
        let finished = windows::walk_root(
            &start,
            follow_start_links,
            &exclusions,
            cancel,
            &mut result,
            &mut sink,
        );
        #[cfg(not(windows))]
        let finished = walk_root(
            &start,
            follow_start_links,
            &exclusions,
            cancel,
            &mut result,
            &mut sink,
        );
        if !finished {
            result.cancelled = true;
            return Ok(result);
        }
    }
    Ok(result)
}

/// Walk one root with the portable directory iterator, one metadata read
/// per entry. Returns false when cancelled.
#[cfg(not(windows))]
fn walk_root(
    root: &Path,
    follow_link: bool,
    exclusions: &[PathBuf],
    cancel: &AtomicBool,
    result: &mut ScanResult,
    sink: &mut dyn FnMut(Entry, Option<FileRef>),
) -> bool {
    let mut walker = WalkDir::new(root)
        .follow_links(false)
        .follow_root_links(follow_link)
        .into_iter()
        .filter_entry(|entry| !is_excluded(&lexical_absolute(entry.path()), exclusions));
    while let Some(item) = walker.next() {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let entry = match item {
            Ok(entry) => entry,
            // A descendant removed during the walk is a normal race, not a
            // coverage gap: the path no longer exists to be indexed. A
            // missing root is still reported.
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
            // Every descendant shares the unrepresentable component.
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

/// A path that could not be read, as a warning. Access denied has a code
/// of its own: unlike most other failures it lasts until someone changes
/// the permissions, so the service saves it and retries just that path.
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

#[cfg(windows)]
pub use windows::{FileIdReader, FileStat};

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

/// Every name of each file that has more than one (hard links) on the NTFS
/// volume containing `path`, read from the volume's file layout
/// (`FSCTL_QUERY_FILE_LAYOUT`). `enumerate_volume` reports one name per
/// file, so without this a file whose other names lie where no directory
/// walk reaches is not known to have them. DOS 8.3 aliases are not names of
/// their own and are left out. Fails early with an error once `cancel` is
/// raised.
pub fn enumerate_linked_names(path: &Path, cancel: &AtomicBool) -> Result<Vec<NtfsRecord>> {
    #[cfg(windows)]
    {
        windows::enumerate_linked_names(path, cancel)
    }
    #[cfg(not(windows))]
    {
        let _ = (path, cancel);
        anyhow::bail!("NTFS file layout queries are available only on Windows")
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

/// What Windows reports a drive letter to be (`GetDriveTypeW`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveKind {
    /// A local disk that stays: `DRIVE_FIXED`.
    Fixed,
    /// A drive whose medium or whole device can be taken away:
    /// `DRIVE_REMOVABLE`, which includes USB disks.
    Removable,
    /// Anything else: network, optical, RAM disk.
    Other,
    /// Its type could not be told (`DRIVE_UNKNOWN`): no evidence of what
    /// it is. (A letter with no root directory, `DRIVE_NO_ROOT_DIR`, is
    /// `Other`: nothing is mounted there.)
    Unknown,
}

/// A drive letter that is assigned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drive {
    /// The drive's root, such as `E:\`.
    pub root: PathBuf,
    pub kind: DriveKind,
}

/// The drive letters assigned now, in letter order. An error, not an empty
/// list, when `GetLogicalDrives` fails (it returns 0 then): a failed probe
/// must never read as "every drive is gone".
pub fn logical_drives() -> Result<Vec<Drive>> {
    #[cfg(windows)]
    {
        windows::logical_drives()
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("drive letters are available only on Windows")
    }
}

/// Whether a volume has an active change journal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JournalState {
    /// The journal's ID.
    Active(u64),
    /// Known to have none: the journal is not active or is being deleted, or
    /// the file system has no journals (exFAT, FAT).
    Absent,
    /// The query failed for another reason (access denied when not elevated,
    /// the volume could not be opened, ...): no evidence either way.
    Unknown(String),
}

/// Who a mounted volume is, to tell a volume that stays from one that took
/// its letter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeIdentity {
    /// The volume's `\\?\Volume{...}\` name. `None` when it has none (a
    /// SUBST drive, say) or the call fails.
    pub guid: Option<String>,
    /// The volume's serial number, which a format writes anew (the 32 bits
    /// `GetFileInformationByHandle` reports). Read with `root_id`, so never
    /// one without the other.
    pub serial: u32,
    /// The file ID of the root directory, as `file_reference_number` gives
    /// it.
    pub root_id: u64,
    /// Only queried when asked for; otherwise
    /// `JournalState::Unknown("not queried")`.
    pub journal: JournalState,
}

/// The identity of the volume mounted at `root` (a drive root like `E:\`).
/// An error when its root cannot be opened (the drive is gone or not ready).
/// With `with_journal` the change journal is queried too, which opens the
/// volume itself and so needs administrator rights; without them the state is
/// `Unknown`, not `Absent`.
pub fn volume_identity(root: &Path, with_journal: bool) -> Result<VolumeIdentity> {
    match mount(root, with_journal) {
        Mount::Mounted(identity) => Ok(identity),
        Mount::Absent => anyhow::bail!("no volume is mounted at {}", root.display()),
        Mount::Unknown(why) => anyhow::bail!(why),
    }
}

/// What is mounted at a drive root, as far as a probe can tell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mount {
    Mounted(VolumeIdentity),
    /// Known to hold no usable volume: the root is not there, or not ready
    /// (no medium), or holds no file system Windows recognizes.
    Absent,
    /// The root could not be read for another reason (access denied, a
    /// volume locked for a check, ...): no evidence either way.
    Unknown(String),
}

/// What is mounted at the drive root `root` (`E:\`); see `volume_identity`.
pub fn mount(root: &Path, with_journal: bool) -> Mount {
    #[cfg(windows)]
    {
        windows::mount(root, with_journal)
    }
    #[cfg(not(windows))]
    {
        let _ = (root, with_journal);
        Mount::Unknown("volume identities are available only on Windows".into())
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
    query_usn_journal(root).map(|journal| UsnCursor {
        journal_id: journal.journal_id,
        next_usn: journal.next_usn,
    })
}

/// The records a volume's change journal currently holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UsnJournal {
    pub journal_id: u64,
    /// The oldest record still in the journal; older ones were discarded.
    pub first_usn: i64,
    /// Where the next record will be written.
    pub next_usn: i64,
}

impl UsnJournal {
    /// Whether reading can continue from `cursor` without missing a
    /// record: it is this journal, and nothing from the cursor on has been
    /// discarded (or written by a journal that started over).
    pub fn continues(&self, cursor: &UsnCursor) -> bool {
        cursor.journal_id == self.journal_id
            && cursor.next_usn >= self.first_usn
            && cursor.next_usn <= self.next_usn
    }
}

/// Query the state of the change journal on the root's volume.
pub fn query_usn_journal(root: &Path) -> Result<UsnJournal> {
    #[cfg(windows)]
    {
        windows::query_usn_journal(root)
    }
    #[cfg(not(windows))]
    {
        let _ = root;
        anyhow::bail!("USN journal access is available only on Windows")
    }
}

/// Why `FSCTL_QUERY_USN_JOURNAL` failed: the Win32 code it returned. The
/// error `query_usn_journal` and `query_usn_cursor` return carries it when
/// the query itself failed (not the opening of the volume).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsnQueryError {
    pub code: u32,
}

impl std::fmt::Display for UsnQueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "FSCTL_QUERY_USN_JOURNAL failed with Win32 error {}",
            self.code
        )
    }
}

impl std::error::Error for UsnQueryError {}

/// `ERROR_JOURNAL_NOT_ACTIVE`: the volume has no change journal, and none
/// is being deleted.
pub const ERROR_JOURNAL_NOT_ACTIVE: u32 = 1179;

/// Whether `error`, from `query_usn_journal` or `query_usn_cursor`, says
/// exactly that the volume has no active journal (`ERROR_JOURNAL_NOT_ACTIVE`).
/// A journal being deleted, access denied or a volume that could not be
/// opened is not that.
pub fn journal_not_active(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<UsnQueryError>()
        .is_some_and(|query| query.code == ERROR_JOURNAL_NOT_ACTIVE)
}

/// The sizes of a change journal, as `FSCTL_QUERY_USN_JOURNAL` reports them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalSizes {
    /// The size NTFS trims the journal back to.
    pub maximum: u64,
    /// How much it adds and trims at a time.
    pub allocation_delta: u64,
}

/// What `create_usn_journal` did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JournalCreation {
    /// The volume is not a fixed, writable NTFS volume with the expected
    /// serial: nothing was done. Says why.
    Refused(String),
    /// A journal was active when queried: it was left as it is.
    Existing,
    /// The query failed with another code than `ERROR_JOURNAL_NOT_ACTIVE`
    /// (a journal being deleted, say): nothing was done.
    NotAbsent(u32),
    /// The journal was created. The sizes read back after it, or why they
    /// could not be (another program may have started deleting it): the
    /// creation happened either way.
    Created(std::result::Result<JournalSizes, String>),
    /// The caller's `proceed` said no, asked after the last query and just
    /// before the creation: nothing was done.
    Withdrawn,
}

/// The device path (`\\?\Volume{GUID}`) and root (`\\?\Volume{GUID}\`) of
/// the volume named by `guid`, which must be a volume GUID path as
/// `GetVolumeNameForVolumeMountPointW` gives it (`\\?\Volume{GUID}\`, in
/// any case). Anything else, a drive letter or a folder above all, is
/// refused: a volume to be changed is named by its identity, never by a
/// letter that another volume may hold by now.
pub fn volume_device(guid: &str) -> Result<(String, String)> {
    let refused = || anyhow::anyhow!("{guid} is not a volume GUID path");
    let prefix = guid.get(..11).ok_or_else(refused)?;
    let rest = guid.get(11..).ok_or_else(refused)?;
    anyhow::ensure!(prefix.eq_ignore_ascii_case("\\\\?\\Volume{"), refused());
    let id = rest.strip_suffix("}\\").ok_or_else(refused)?;
    let groups: Vec<&str> = id.split('-').collect();
    let shaped = groups.iter().map(|group| group.len()).eq([8, 4, 4, 4, 12])
        && groups
            .iter()
            .all(|group| group.bytes().all(|byte| byte.is_ascii_hexdigit()));
    anyhow::ensure!(shaped, refused());
    let device = format!("\\\\?\\Volume{{{id}}}");
    let root = format!("{device}\\");
    Ok((device, root))
}

/// Create a change journal on the volume `guid` (a volume GUID path, see
/// `volume_device`) if it has none, asking for `maximum` bytes and an
/// allocation delta of `delta`.
///
/// Everything is done on one handle to that volume, opened by its GUID,
/// never through a drive letter: it must be a fixed drive, NTFS, writable
/// and have the serial `serial`, or the call is `Refused`; the journal is
/// queried on the handle, and only when the answer is exactly
/// `ERROR_JOURNAL_NOT_ACTIVE` is it created and queried again. An active
/// journal is never changed (creating one over it would set its sizes).
/// Another program may still create one between the query and the
/// creation; nothing can rule that out. `proceed` is asked once that query
/// has said there is none, just before the creation: when it says no (the
/// caller is stopping, or the volume is being removed), nothing is done and
/// the call is `Withdrawn`. An error when the volume cannot be opened or
/// read, or the creation fails.
pub fn create_usn_journal(
    guid: &str,
    serial: u32,
    maximum: u64,
    delta: u64,
    proceed: &dyn Fn() -> bool,
) -> Result<JournalCreation> {
    #[cfg(windows)]
    {
        windows::create_usn_journal(guid, serial, maximum, delta, proceed)
    }
    #[cfg(not(windows))]
    {
        let _ = (guid, serial, maximum, delta, proceed);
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

#[cfg(windows)]
mod windows {
    use super::{
        Drive, DriveKind, FileRef, JournalState, Mount, NtfsEntry, ScanResult, UsnChange,
        UsnCursor, VolumeIdentity,
    };
    use anyhow::{anyhow, bail, ensure, Context, Result};
    use compass_core::Entry;
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::fs;
    use std::io;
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
    const DRIVE_UNKNOWN: u32 = 0;
    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    // Win32 error codes that say a volume has no change journal (with
    // `ERROR_INVALID_FUNCTION` and `ERROR_NOT_SUPPORTED`, defined below).
    const ERROR_JOURNAL_DELETE_IN_PROGRESS: i32 = 1178;
    const ERROR_JOURNAL_NOT_ACTIVE: i32 = 1179;
    /// Characters of a volume name (`\\?\Volume{GUID}\`) and its terminator.
    const VOLUME_NAME_CHARS: usize = 50;
    const FILE_DEVICE_FILE_SYSTEM: u32 = 9;
    const METHOD_BUFFERED: u32 = 0;
    const METHOD_NEITHER: u32 = 3;
    // The transfer method is part of each code and must match the SDK
    // (winioctl.h); NTFS rejects any other value with ERROR_INVALID_FUNCTION.
    const FSCTL_ENUM_USN_DATA: u32 = ctl_code(44, METHOD_NEITHER);
    const FSCTL_READ_USN_JOURNAL: u32 = ctl_code(46, METHOD_NEITHER);
    const FSCTL_QUERY_USN_JOURNAL: u32 = ctl_code(61, METHOD_BUFFERED);
    const FSCTL_CREATE_USN_JOURNAL: u32 = ctl_code(57, METHOD_NEITHER);
    const FSCTL_READ_FILE_USN_DATA: u32 = ctl_code(58, METHOD_NEITHER);
    const FSCTL_QUERY_FILE_LAYOUT: u32 = ctl_code(157, METHOD_NEITHER);
    const QUERY_FILE_LAYOUT_RESTART: u32 = 0x1;
    const QUERY_FILE_LAYOUT_INCLUDE_NAMES: u32 = 0x2;
    /// A name in the DOS namespace only: the 8.3 alias of another name of
    /// the same file in the same directory.
    const FILE_LAYOUT_NAME_ENTRY_DOS: u32 = 0x2;
    const V2_HEADER: usize = 60;
    const BUFFER_SIZE: usize = 1024 * 1024;

    const fn ctl_code(function: u32, method: u32) -> u32 {
        (FILE_DEVICE_FILE_SYSTEM << 16) | (function << 2) | method
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetLogicalDrives() -> u32;
        fn GetDriveTypeW(path: *const u16) -> u32;
        fn GetVolumeNameForVolumeMountPointW(
            mount_point: *const u16,
            volume_name: *mut u16,
            length: u32,
        ) -> i32;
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
        #[allow(clippy::too_many_arguments)] // The Win32 signature.
        fn GetVolumeInformationByHandleW(
            handle: Handle,
            label: *mut u16,
            label_len: u32,
            serial: *mut u32,
            max_component: *mut u32,
            flags: *mut u32,
            file_system: *mut u16,
            file_system_len: u32,
        ) -> i32;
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
        logical_drives()
            .unwrap_or_default()
            .into_iter()
            .filter(|drive| drive.kind == DriveKind::Fixed)
            .map(|drive| drive.root)
            .collect()
    }

    pub fn logical_drives() -> Result<Vec<Drive>> {
        // SAFETY: the call takes no arguments.
        let mask = unsafe { GetLogicalDrives() };
        if mask == 0 {
            return Err(last_error("GetLogicalDrives"));
        }
        Ok((0..26)
            .filter(|index| mask & (1 << index) != 0)
            .map(|index| {
                let root = format!("{}:\\", (b'A' + index as u8) as char);
                let wide = wide_null(&root);
                // SAFETY: `wide` is a null-terminated string that outlives the call.
                let kind = match unsafe { GetDriveTypeW(wide.as_ptr()) } {
                    DRIVE_FIXED => DriveKind::Fixed,
                    DRIVE_REMOVABLE => DriveKind::Removable,
                    DRIVE_UNKNOWN => DriveKind::Unknown,
                    _ => DriveKind::Other,
                };
                Drive {
                    root: PathBuf::from(root),
                    kind,
                }
            })
            .collect())
    }

    pub fn mount(root: &Path, with_journal: bool) -> Mount {
        let root = match volume_root(root) {
            Ok(root) => root,
            Err(error) => return Mount::Unknown(format!("{error:#}")),
        };
        let wide = wide_null(&root.to_string_lossy());
        // SAFETY: `wide` is null-terminated and outlives the call; no
        // security attributes or template are passed.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                0,
                SHARE_READ_WRITE,
                null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            // SAFETY: no arguments; read right after the failing call.
            let code = unsafe { GetLastError() };
            return mount_error_state(&root, code);
        }
        let handle = OwnedHandle(handle);
        let (root_id, serial) = match file_reference_and_serial(handle.0) {
            Ok(read) => read,
            Err(error) => return Mount::Unknown(format!("{error:#}")),
        };
        let journal = if with_journal {
            journal_state(&root)
        } else {
            JournalState::Unknown("not queried".to_string())
        };
        Mount::Mounted(VolumeIdentity {
            guid: volume_guid(&root),
            serial,
            root_id,
            journal,
        })
    }

    /// What a failure to open a drive root says: the codes of a root that is
    /// not there, not ready or without a recognized file system are
    /// `Absent`; any other is no evidence either way.
    fn mount_error_state(root: &Path, code: u32) -> Mount {
        const ERROR_FILE_NOT_FOUND: u32 = 2;
        const ERROR_PATH_NOT_FOUND: u32 = 3;
        const ERROR_INVALID_DRIVE: u32 = 15;
        const ERROR_NOT_READY: u32 = 21;
        const ERROR_UNRECOGNIZED_VOLUME: u32 = 1005;
        match code {
            ERROR_FILE_NOT_FOUND
            | ERROR_PATH_NOT_FOUND
            | ERROR_INVALID_DRIVE
            | ERROR_NOT_READY
            | ERROR_UNRECOGNIZED_VOLUME => Mount::Absent,
            _ => Mount::Unknown(format!(
                "open {} failed with Win32 error {code}",
                root.display()
            )),
        }
    }

    /// The `\\?\Volume{...}\` name of the volume mounted at the drive root
    /// `root`, if it has one.
    fn volume_guid(root: &Path) -> Option<String> {
        let wide = wide_null(root.to_str()?);
        let mut name = [0u16; VOLUME_NAME_CHARS];
        // SAFETY: `wide` is null-terminated and `name` holds the length passed.
        let ok = unsafe {
            GetVolumeNameForVolumeMountPointW(wide.as_ptr(), name.as_mut_ptr(), name.len() as u32)
        };
        if ok == 0 {
            return None;
        }
        let len = name.iter().position(|&unit| unit == 0)?;
        String::from_utf16(&name[..len]).ok()
    }

    /// Whether the volume at `root` has a change journal. Opening the volume
    /// needs administrator rights, and a failure to do so says nothing about
    /// journals.
    fn journal_state(root: &Path) -> JournalState {
        let volume = match open_volume(root) {
            Ok(volume) => volume,
            Err(error) => return JournalState::Unknown(format!("{error:#}")),
        };
        match query_journal_data(volume.0) {
            Ok(data) => match parse_journal(&data) {
                Ok(journal) => JournalState::Active(journal.journal_id),
                Err(error) => JournalState::Unknown(format!("{error:#}")),
            },
            Err(code) => journal_error_state(code),
        }
    }

    /// What a failed `FSCTL_QUERY_USN_JOURNAL` says: the codes of a journal
    /// that is not there are `Absent`; any other, such as access denied, is
    /// no evidence either way.
    fn journal_error_state(code: u32) -> JournalState {
        match code as i32 {
            ERROR_JOURNAL_NOT_ACTIVE
            | ERROR_JOURNAL_DELETE_IN_PROGRESS
            | ERROR_INVALID_FUNCTION
            | ERROR_NOT_SUPPORTED => JournalState::Absent,
            _ => JournalState::Unknown(format!(
                "FSCTL_QUERY_USN_JOURNAL failed with Win32 error {code}"
            )),
        }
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

    pub fn enumerate_linked_names(
        path: &Path,
        cancel: &AtomicBool,
    ) -> Result<Vec<super::NtfsRecord>> {
        let volume_path = volume_root(path)?;
        let volume = open_volume(&volume_path)?;
        let mut buffer = vec![0u8; BUFFER_SIZE];
        let mut names = Vec::new();
        let mut flags = QUERY_FILE_LAYOUT_RESTART | QUERY_FILE_LAYOUT_INCLUDE_NAMES;
        loop {
            ensure!(
                !cancel.load(Ordering::Relaxed),
                "NTFS file layout query of {} was cancelled",
                volume_path.display()
            );
            let mut input = QueryFileLayoutInput {
                filter_entry_count: 0,
                flags,
                filter_type: 0,
                reserved: 0,
                filter: [0; 2],
            };
            let mut returned = 0u32;
            // SAFETY: `volume` is an open volume handle, `input` and
            // `buffer` outlive the synchronous call, and the lengths passed
            // are theirs.
            let ok = unsafe {
                DeviceIoControl(
                    volume.0,
                    FSCTL_QUERY_FILE_LAYOUT,
                    (&mut input as *mut QueryFileLayoutInput).cast(),
                    size_of::<QueryFileLayoutInput>() as u32,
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
                    "FSCTL_QUERY_FILE_LAYOUT failed for {} (Win32 error {error})",
                    volume_path.display()
                );
            }
            // Later calls continue where the previous one stopped.
            flags &= !QUERY_FILE_LAYOUT_RESTART;
            let returned = buffer.get(..returned as usize).unwrap_or(&buffer);
            let files = parse_layout(returned, &mut names).with_context(|| {
                format!("invalid file layout returned for {}", volume_path.display())
            })?;
            if files == 0 {
                break;
            }
        }
        Ok(names)
    }

    /// Append to `names` every name of each file in one
    /// `FSCTL_QUERY_FILE_LAYOUT` output buffer that has more than one, DOS
    /// aliases left out. Returns how many files the buffer described.
    fn parse_layout(bytes: &[u8], names: &mut Vec<super::NtfsRecord>) -> Result<usize> {
        // QUERY_FILE_LAYOUT_OUTPUT: FileEntryCount, FirstFileOffset, ...
        let files = get_u32(bytes, 0)? as usize;
        let mut offset = get_u32(bytes, 4)? as usize;
        let mut own: Vec<(u64, &[u8])> = Vec::new();
        for _ in 0..files {
            // FILE_LAYOUT_ENTRY; its offsets are relative to itself.
            let entry = bytes
                .get(offset..)
                .ok_or_else(|| anyhow!("file layout entry outside the buffer"))?;
            let next = get_u32(entry, 4)? as usize;
            let attributes = get_u32(entry, 12)?;
            let id = get_u64(entry, 16)?;
            let mut at = get_u32(entry, 24)? as usize;
            own.clear();
            while at != 0 {
                // FILE_LAYOUT_NAME_ENTRY; the next one is relative to it.
                let name = entry
                    .get(at..)
                    .ok_or_else(|| anyhow!("file layout name outside the buffer"))?;
                let next_name = get_u32(name, 0)? as usize;
                let flags = get_u32(name, 4)?;
                let parent = get_u64(name, 8)?;
                let length = get_u32(name, 16)? as usize;
                ensure!(length % 2 == 0, "file layout name has odd byte length");
                let units = name
                    .get(24..24 + length)
                    .ok_or_else(|| anyhow!("file layout name exceeds the buffer"))?;
                if flags != FILE_LAYOUT_NAME_ENTRY_DOS {
                    own.push((parent, units));
                }
                at = if next_name == 0 { 0 } else { at + next_name };
            }
            if own.len() > 1 {
                names.extend(own.iter().map(|&(parent, units)| {
                    let (name, name_is_unicode) = record_name(units);
                    super::NtfsRecord {
                        file_reference_number: id,
                        parent_file_reference_number: parent,
                        name,
                        name_is_unicode,
                        attributes,
                    }
                }));
            }
            if next == 0 {
                break;
            }
            offset += next;
        }
        Ok(files)
    }

    /// A record's UTF-16 file name, and whether it is valid Unicode. One
    /// unrepresentable name must not fail a whole buffer: the record is kept
    /// (its ID and parent still matter for path resolution) with a lossy
    /// name, and callers skip indexing it.
    fn record_name(bytes: &[u8]) -> (String, bool) {
        let units = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect::<Vec<_>>();
        match String::from_utf16(&units) {
            Ok(name) => (name, true),
            Err(_) => (String::from_utf16_lossy(&units), false),
        }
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

    pub fn query_usn_journal(root: &Path) -> Result<super::UsnJournal> {
        let volume = open_volume(&volume_root(root)?)?;
        let data = query_journal_data(volume.0)
            .map_err(|code| anyhow::Error::new(super::UsnQueryError { code }))?;
        parse_journal(&data)
    }

    /// See `crate::create_usn_journal`.
    pub fn create_usn_journal(
        guid: &str,
        serial: u32,
        maximum: u64,
        delta: u64,
        proceed: &dyn Fn() -> bool,
    ) -> Result<super::JournalCreation> {
        use super::JournalCreation::{Created, Existing, NotAbsent, Refused, Withdrawn};
        let (device, root) = super::volume_device(guid)?;
        let wide_root = wide_null(&root);
        // SAFETY: `wide_root` is null-terminated.
        let kind = unsafe { GetDriveTypeW(wide_root.as_ptr()) };
        if kind != DRIVE_FIXED {
            return Ok(Refused(format!(
                "it is not a fixed drive (drive type {kind})"
            )));
        }
        let volume = open_handle(&device, GENERIC_READ, FILE_ATTRIBUTE_NORMAL)
            .with_context(|| format!("open volume {guid}"))?;
        let facts = volume_facts(volume.0).with_context(|| format!("read volume {guid}"))?;
        if facts.serial != serial {
            return Ok(Refused(format!(
                "its serial is {:08X}, not {serial:08X}: another volume",
                facts.serial
            )));
        }
        if !facts.file_system.eq_ignore_ascii_case("NTFS") {
            return Ok(Refused(format!("its file system is {}", facts.file_system)));
        }
        if facts.read_only {
            return Ok(Refused("it is read-only".to_string()));
        }
        match query_journal_data(volume.0) {
            Ok(_) => return Ok(Existing),
            Err(code) if code as i32 == ERROR_JOURNAL_NOT_ACTIVE => {}
            Err(code) => return Ok(NotAbsent(code)),
        }
        // Opening and reading the volume takes time: what the caller learnt
        // meanwhile (a stop, a removal) wins over the change.
        if !proceed() {
            return Ok(Withdrawn);
        }
        let mut input = CreateJournalData {
            maximum_size: maximum,
            allocation_delta: delta,
        };
        let mut returned = 0u32;
        // SAFETY: `volume` is open; `input` outlives the synchronous call and
        // its size is the one passed; the control code returns no output.
        let ok = unsafe {
            DeviceIoControl(
                volume.0,
                FSCTL_CREATE_USN_JOURNAL,
                (&mut input as *mut CreateJournalData).cast(),
                size_of::<CreateJournalData>() as u32,
                null_mut(),
                0,
                &mut returned,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(last_error("FSCTL_CREATE_USN_JOURNAL"));
        }
        let sizes = query_journal_data(volume.0)
            .map_err(|code| format!("FSCTL_QUERY_USN_JOURNAL failed with Win32 error {code}"))
            .and_then(|data| parse_sizes(&data).map_err(|error| format!("{error:#}")));
        Ok(Created(sizes))
    }

    /// CREATE_USN_JOURNAL_DATA.
    #[repr(C)]
    struct CreateJournalData {
        maximum_size: u64,
        allocation_delta: u64,
    }

    /// What `GetVolumeInformationByHandleW` says of the volume of `handle`.
    struct VolumeFacts {
        /// Read by the test that needs its disposable volume to say so.
        #[cfg_attr(not(test), allow(dead_code))]
        label: String,
        serial: u32,
        file_system: String,
        read_only: bool,
    }

    fn volume_facts(handle: Handle) -> Result<VolumeFacts> {
        const FILE_READ_ONLY_VOLUME: u32 = 0x0008_0000;
        const NAME_CHARS: usize = 261;
        let mut label = [0u16; NAME_CHARS];
        let mut file_system = [0u16; NAME_CHARS];
        let (mut serial, mut component, mut flags) = (0u32, 0u32, 0u32);
        // SAFETY: `handle` is open and each buffer is as long as the length
        // passed with it.
        let ok = unsafe {
            GetVolumeInformationByHandleW(
                handle,
                label.as_mut_ptr(),
                NAME_CHARS as u32,
                &mut serial,
                &mut component,
                &mut flags,
                file_system.as_mut_ptr(),
                NAME_CHARS as u32,
            )
        };
        if ok == 0 {
            return Err(last_error("GetVolumeInformationByHandleW"));
        }
        let text = |units: &[u16]| {
            let end = units
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(units.len());
            String::from_utf16_lossy(&units[..end])
        };
        Ok(VolumeFacts {
            label: text(&label),
            serial,
            file_system: text(&file_system),
            read_only: flags & FILE_READ_ONLY_VOLUME != 0,
        })
    }

    /// The sizes in a USN_JOURNAL_DATA (V0 and later): MaximumSize and
    /// AllocationDelta follow the ID and four USNs.
    fn parse_sizes(data: &[u8]) -> Result<super::JournalSizes> {
        ensure!(data.len() >= 56, "USN query returned a truncated buffer");
        Ok(super::JournalSizes {
            maximum: get_u64(data, 40)?,
            allocation_delta: get_u64(data, 48)?,
        })
    }

    /// The USN_JOURNAL_DATA of the volume behind `volume`, trimmed to what the
    /// call returned. The error is the raw Win32 code, read right after the
    /// failing call, so callers can tell "no journal" from other failures.
    fn query_journal_data(volume: Handle) -> std::result::Result<Vec<u8>, u32> {
        let mut output = [0u8; 80];
        let mut returned = 0u32;
        // SAFETY: `volume` is open, `output` outlives the synchronous call and
        // its length is the one passed; the control code takes no input.
        let ok = unsafe {
            DeviceIoControl(
                volume,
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
            // SAFETY: no call has run since the failing one.
            return Err(unsafe { GetLastError() });
        }
        Ok(output[..(returned as usize).min(output.len())].to_vec())
    }

    fn parse_journal(data: &[u8]) -> Result<super::UsnJournal> {
        ensure!(data.len() >= 24, "USN query returned a truncated buffer");
        // USN_JOURNAL_DATA: UsnJournalID, FirstUsn, NextUsn, ...
        Ok(super::UsnJournal {
            journal_id: get_u64(data, 0)?,
            first_usn: get_i64(data, 8)?,
            next_usn: get_i64(data, 16)?,
        })
    }

    pub fn replay_usn_journal(root: &Path, cursor: &mut UsnCursor) -> Result<Vec<UsnChange>> {
        let volume = open_volume(&volume_root(root)?)?;
        let current = query_usn_journal(root)?;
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
    /// QUERY_FILE_LAYOUT_INPUT without a filter (`FilterType` NONE). The
    /// filter union is 16 bytes (a CLUSTER_RANGE).
    #[repr(C)]
    struct QueryFileLayoutInput {
        filter_entry_count: u32,
        flags: u32,
        filter_type: u32,
        reserved: u32,
        filter: [u64; 2],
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
                let (name, name_is_unicode) =
                    record_name(&record[name_offset..name_offset + name_len]);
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
        file_reference_and_serial(handle).map(|(id, _)| id)
    }

    /// The file ID of the file behind `handle` and the serial number of the
    /// volume holding it, from one call.
    fn file_reference_and_serial(handle: Handle) -> Result<(u64, u32)> {
        let info = information(handle).context("GetFileInformationByHandle")?;
        Ok((info.index(), info.volume))
    }
    /// The file ID of the file behind `handle` and of the directory that
    /// holds the name it was opened by, from the file's USN record
    /// (`FSCTL_READ_FILE_USN_DATA`), without opening anything else. `None`
    /// where the file system keeps no such record in version 2 (anything
    /// but NTFS).
    fn own_file_ref(handle: Handle) -> Option<FileRef> {
        // A record's header and a name of the longest length fit.
        let mut buffer = vec![0u8; 1024];
        let mut returned = 0u32;
        // SAFETY: `handle` is open, `buffer` outlives the synchronous call
        // and its length is the one passed; the control code takes no input.
        let ok = unsafe {
            DeviceIoControl(
                handle,
                FSCTL_READ_FILE_USN_DATA,
                null_mut(),
                0,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut returned,
                null_mut(),
            )
        };
        if ok == 0 {
            return None;
        }
        let record = parse_records(buffer.get(..returned as usize)?)
            .ok()?
            .into_iter()
            .next()?;
        Some(FileRef {
            id: record.id,
            parent: record.parent,
        })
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

    const FILE_LIST_DIRECTORY: u32 = 0x0001;
    const SHARE_ALL: u32 = 7;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    /// Reparse tags with this bit stand in for another name (symbolic
    /// links and junctions); the standard library calls exactly these
    /// symlinks.
    const NAME_SURROGATE: u32 = 0x2000_0000;
    /// `FileAttributeTagInfo`, a `FILE_INFO_BY_HANDLE_CLASS`.
    const FILE_ATTRIBUTE_TAG_INFO: u32 = 9;
    /// `FileIdBothDirectoryInfo`, a `FILE_INFO_BY_HANDLE_CLASS`.
    const FILE_ID_BOTH_DIRECTORY_INFO: u32 = 10;
    /// Bytes before the name in a `FILE_ID_BOTH_DIR_INFO` record.
    const LISTED_HEADER: usize = 104;
    const LISTING_BUFFER: usize = 64 * 1024;
    const ERROR_INVALID_FUNCTION: i32 = 1;
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_NO_MORE_FILES: i32 = 18;
    const ERROR_NOT_SUPPORTED: i32 = 50;
    const ERROR_INVALID_PARAMETER: i32 = 87;
    /// 1970-01-01 in `FILETIME` units (100 ns since 1601-01-01).
    const UNIX_EPOCH_FILETIME: i64 = 116_444_736_000_000_000;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandleEx(
            handle: Handle,
            class: u32,
            buffer: *mut c_void,
            size: u32,
        ) -> i32;
    }

    /// Whole seconds since the Unix epoch, rounded toward it, as the
    /// standard library's `SystemTime` conversion gives.
    fn unix_seconds(filetime: i64) -> i64 {
        (filetime - UNIX_EPOCH_FILETIME) / 10_000_000
    }

    /// A directory waiting to be listed.
    struct Directory {
        path: String,
        /// Its file ID when the listing of its parent gave one.
        id: Option<u64>,
        depth: usize,
        /// Some exclusion lies below it, so its entries must be checked.
        guarded: bool,
        /// What the listing of its parent said about it, when that listing
        /// gave its file ID: it is reported once the directory is opened.
        listed: Option<ListedDirectory>,
    }

    /// A directory's entry as its parent's listing gave it. Its times there
    /// are the parent's copy, which NTFS refreshes only when the directory
    /// itself is opened and closed: an entry added to or removed from it
    /// changes its own times but not, until then, that copy (issue #110).
    struct ListedDirectory {
        name: String,
        created: i64,
        modified: i64,
        attributes: u32,
        /// The file ID of the directory listing it.
        parent: Option<u64>,
    }

    impl ListedDirectory {
        /// Its entry at `path`, with `own` the metadata of the directory
        /// behind the handle it was opened by, when that was read: its
        /// file ID and volume serial, and what its record holds. That is
        /// used only when it is the directory listed, the same file ID on
        /// the volume of the walk's root (`root_serial`); otherwise the
        /// listed copy stays.
        fn entry(
            self,
            path: &str,
            id: u64,
            own: Option<(u64, u32, FileStat)>,
            root_serial: Option<u32>,
        ) -> (Entry, Option<FileRef>) {
            let (created, modified, attributes) = match own {
                Some((own_id, serial, stat)) if own_id == id && Some(serial) == root_serial => {
                    (stat.created, stat.modified, stat.attributes)
                }
                _ => (
                    unix_seconds(self.created),
                    unix_seconds(self.modified),
                    self.attributes,
                ),
            };
            let entry = Entry {
                path: path.to_owned(),
                name: self.name,
                size: None,
                created: Some(created),
                modified: Some(modified),
                is_dir: true,
                attributes,
            };
            (entry, self.parent.map(|parent| FileRef { id, parent }))
        }
    }

    /// One record of a directory listing, borrowed from the buffer.
    struct Listed<'a> {
        /// UTF-16, little-endian.
        name: &'a [u8],
        attributes: u32,
        /// Only meaningful with `FILE_ATTRIBUTE_REPARSE_POINT`.
        reparse_tag: u32,
        size: u64,
        created: i64,
        modified: i64,
        id: u64,
    }

    enum ListError {
        /// The file system cannot list directories with file IDs.
        Unsupported,
        Io(io::Error),
    }

    fn open_directory(path: &str) -> io::Result<fs::File> {
        use std::os::windows::fs::OpenOptionsExt;
        // Through the standard library, which also takes care of paths
        // beyond MAX_PATH. Backup semantics is what lets CreateFile open a
        // directory at all.
        fs::OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY)
            .share_mode(SHARE_ALL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
    }

    /// Hand every record of the directory behind `handle` to `each` until
    /// it returns false. Returns whether the listing ran to its end.
    fn list_directory(
        handle: &fs::File,
        buffer: &mut [u64],
        each: &mut dyn FnMut(Listed<'_>) -> bool,
    ) -> std::result::Result<bool, ListError> {
        use std::os::windows::io::AsRawHandle;
        let size = std::mem::size_of_val(buffer);
        let mut first = true;
        loop {
            let ok = unsafe {
                GetFileInformationByHandleEx(
                    handle.as_raw_handle() as Handle,
                    FILE_ID_BOTH_DIRECTORY_INFO,
                    buffer.as_mut_ptr().cast(),
                    size as u32,
                )
            };
            if ok == 0 {
                let error = io::Error::last_os_error();
                return match error.raw_os_error() {
                    Some(ERROR_NO_MORE_FILES) => Ok(true),
                    // The root of an empty volume has not even `.` entries.
                    Some(ERROR_FILE_NOT_FOUND) if first => Ok(true),
                    Some(
                        ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED | ERROR_INVALID_PARAMETER,
                    ) if first => Err(ListError::Unsupported),
                    _ => Err(ListError::Io(error)),
                };
            }
            first = false;
            // The call filled the buffer with records, each giving the
            // offset of the next.
            let bytes: &[u8] =
                unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), size) };
            let mut offset = 0usize;
            loop {
                let truncated =
                    || ListError::Io(io::Error::other("truncated directory listing record"));
                let record = bytes
                    .get(offset..)
                    .filter(|record| record.len() >= LISTED_HEADER)
                    .ok_or_else(truncated)?;
                let u32_at = |at: usize| {
                    u32::from_le_bytes(record[at..at + 4].try_into().expect("four bytes"))
                };
                let i64_at = |at: usize| {
                    i64::from_le_bytes(record[at..at + 8].try_into().expect("eight bytes"))
                };
                let next = u32_at(0) as usize;
                let name = record
                    .get(LISTED_HEADER..LISTED_HEADER + u32_at(60) as usize)
                    .ok_or_else(truncated)?;
                let listed = Listed {
                    name,
                    attributes: u32_at(56),
                    reparse_tag: u32_at(64),
                    size: i64_at(40) as u64,
                    created: i64_at(8),
                    modified: i64_at(24),
                    id: i64_at(96) as u64,
                };
                if !each(listed) {
                    return Ok(false);
                }
                if next == 0 {
                    break;
                }
                offset += next;
            }
        }
    }

    /// The name, unless it is not valid UTF-16.
    fn utf16_name(bytes: &[u8]) -> Option<String> {
        let units = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]));
        let mut name = String::with_capacity(bytes.len() / 2);
        for character in char::decode_utf16(units) {
            name.push(character.ok()?);
        }
        Some(name)
    }

    fn join(directory: &str, name: &str) -> String {
        let mut path = String::with_capacity(directory.len() + 1 + name.len());
        path.push_str(directory);
        if !directory.ends_with(['\\', '/']) {
            path.push('\\');
        }
        path.push_str(name);
        path
    }

    /// Whether some exclusion (lowercase) lies below `directory`. Only
    /// then can one of its entries be excluded, so most directories skip
    /// the check altogether.
    fn guards(directory: &str, exclusions: &[String]) -> bool {
        if exclusions.is_empty() {
            return false;
        }
        let mut prefix = directory.to_lowercase();
        if !prefix.ends_with('\\') {
            prefix.push('\\');
        }
        exclusions
            .iter()
            .any(|excluded| excluded.starts_with(&prefix))
    }

    /// Walk one root, reading directories in batches, following the root
    /// when it is a link to a directory only if `follow_link`. Returns
    /// false when cancelled. See `scan_each_with_refs` for what is
    /// reported.
    pub(super) fn walk_root(
        root: &Path,
        follow_link: bool,
        exclusions: &[PathBuf],
        cancel: &AtomicBool,
        result: &mut ScanResult,
        sink: &mut dyn FnMut(Entry, Option<FileRef>),
    ) -> bool {
        use std::os::windows::io::AsRawHandle;
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let metadata = match fs::symlink_metadata(root) {
            Ok(metadata) => metadata,
            Err(error) => {
                result.warnings.push(super::unreadable(
                    format!("cannot scan {}: {error}", root.display()),
                    Some(root),
                    Some(&error),
                ));
                return true;
            }
        };
        let name = root.file_name().unwrap_or(root.as_os_str());
        let (Some(root_text), Some(name)) = (
            super::strict_os_string(root.as_os_str()),
            super::strict_os_string(name),
        ) else {
            result.notices.push(super::non_unicode_notice(
                metadata.is_dir(),
                root.parent().unwrap_or(root),
            ));
            return true;
        };
        // A root that is a link to a directory is followed; links found
        // below a root never are, even where a walk starts (issue #126).
        let listable = metadata.is_dir()
            || (follow_link
                && metadata.file_type().is_symlink()
                && fs::metadata(root).is_ok_and(|target| target.is_dir()));
        let entry = super::entry_from_metadata(root_text.clone(), name, &metadata);
        // A directory root is reported once it is open, with its file ID,
        // like every entry below it (issue #53). A root that is a link is
        // not: the handle is the target's, and the target's ID is not the
        // ID of the name the root has. Nor is a volume's root, which has no
        // parent and which callers know by its ID already.
        let mut unopened_root = if metadata.is_dir() && root.parent().is_some() {
            Some(entry)
        } else {
            sink(entry, None);
            None
        };
        if !listable {
            return true;
        }

        let lowered: Vec<String> = exclusions
            .iter()
            .filter_map(|excluded| super::strict_os_string(excluded.as_os_str()))
            .map(|excluded| excluded.to_lowercase())
            .collect();
        // Eight-byte units keep the records aligned.
        let mut buffer = vec![0u64; LISTING_BUFFER / 8];
        let mut pending = vec![Directory {
            guarded: guards(&root_text, &lowered),
            path: root_text,
            id: None,
            depth: 0,
            listed: None,
        }];
        // The serial number of the volume the root's handle is on.
        let mut root_serial = None;
        while let Some(mut directory) = pending.pop() {
            if cancel.load(Ordering::Relaxed) {
                return false;
            }
            let report = |error: io::Error, result: &mut ScanResult| {
                // A directory removed during the walk is a normal race,
                // not a coverage gap. A missing root is still reported.
                if directory.depth == 0 || error.kind() != io::ErrorKind::NotFound {
                    result.warnings.push(super::unreadable(
                        format!("cannot scan {}: {error}", directory.path),
                        Some(Path::new(&directory.path)),
                        Some(&error),
                    ));
                }
            };
            let deferred = directory.listed.take();
            let handle = match open_directory(&directory.path) {
                Ok(handle) => handle,
                Err(error) => {
                    if let Some(entry) = unopened_root.take() {
                        sink(entry, None);
                    }
                    if let (Some(listed), Some(id)) = (deferred, directory.id) {
                        let (entry, file) = listed.entry(&directory.path, id, None, None);
                        sink(entry, file);
                    }
                    report(error, result);
                    continue;
                }
            };
            let raw = handle.as_raw_handle() as Handle;
            if let Some(entry) = unopened_root.take() {
                sink(entry, own_file_ref(raw));
            }
            // What the directory's own record holds: unlike its parent's
            // copy, current (issue #110). A failed read is no evidence of
            // anything; the listed copy stays.
            let own = information(raw).ok();
            if directory.depth == 0 {
                root_serial = own.as_ref().map(|info| info.volume);
            }
            if let (Some(listed), Some(id)) = (deferred, directory.id) {
                let own = own
                    .as_ref()
                    .map(|info| (info.index(), info.volume, info.stat()));
                let (entry, file) = listed.entry(&directory.path, id, own, root_serial);
                sink(entry, file);
            }
            let own_id = directory
                .id
                .or_else(|| own.as_ref().map(FileInformation::index));
            let mut subdirectories = Vec::new();
            let listed = {
                let mut each = |listed: Listed<'_>| -> bool {
                    if cancel.load(Ordering::Relaxed) {
                        return false;
                    }
                    if listed.name == [b'.', 0] || listed.name == [b'.', 0, b'.', 0] {
                        return true;
                    }
                    let is_dir = is_walked_directory(listed.attributes, listed.reparse_tag);
                    let Some(name) = utf16_name(listed.name) else {
                        // Every descendant shares the unrepresentable
                        // component, so the directory is not entered.
                        result.notices.push(super::non_unicode_notice(
                            is_dir,
                            Path::new(&directory.path),
                        ));
                        return true;
                    };
                    let path = join(&directory.path, &name);
                    if directory.guarded && super::is_excluded(Path::new(&path), exclusions) {
                        return true;
                    }
                    if is_dir {
                        // Reported once it is opened, with its own times.
                        subdirectories.push(Directory {
                            guarded: directory.guarded && guards(&path, &lowered),
                            path,
                            id: Some(listed.id),
                            depth: directory.depth + 1,
                            listed: Some(ListedDirectory {
                                name,
                                created: listed.created,
                                modified: listed.modified,
                                attributes: listed.attributes,
                                parent: own_id,
                            }),
                        });
                        return true;
                    }
                    sink(
                        Entry {
                            path,
                            name,
                            size: Some(listed.size),
                            created: Some(unix_seconds(listed.created)),
                            modified: Some(unix_seconds(listed.modified)),
                            is_dir: false,
                            attributes: listed.attributes,
                        },
                        own_id.map(|parent| FileRef {
                            id: listed.id,
                            parent,
                        }),
                    );
                    true
                };
                list_directory(&handle, &mut buffer, &mut each)
            };
            drop(handle);
            match listed {
                Ok(true) => {}
                Ok(false) => return false,
                Err(ListError::Io(error)) => report(error, result),
                Err(ListError::Unsupported) => {
                    match list_with_metadata_reads(
                        &directory,
                        exclusions,
                        &lowered,
                        cancel,
                        result,
                        sink,
                        &mut subdirectories,
                    ) {
                        Ok(true) => {}
                        Ok(false) => return false,
                        Err(error) => report(error, result),
                    }
                }
            }
            // Popped from the end, so reversed to keep listing order.
            pending.extend(subdirectories.into_iter().rev());
        }
        true
    }

    /// List one directory on a file system without file-ID listings: the
    /// standard iterator and one metadata read per entry, as the portable
    /// walk does. Returns false when cancelled.
    fn list_with_metadata_reads(
        directory: &Directory,
        exclusions: &[PathBuf],
        lowered: &[String],
        cancel: &AtomicBool,
        result: &mut ScanResult,
        sink: &mut dyn FnMut(Entry, Option<FileRef>),
        subdirectories: &mut Vec<Directory>,
    ) -> io::Result<bool> {
        for item in fs::read_dir(&directory.path)? {
            if cancel.load(Ordering::Relaxed) {
                return Ok(false);
            }
            let item = match item {
                Ok(item) => item,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => {
                    result.warnings.push(super::unreadable(
                        format!("cannot scan {}: {error}", directory.path),
                        Some(Path::new(&directory.path)),
                        Some(&error),
                    ));
                    continue;
                }
            };
            let path = item.path();
            let is_dir = item.file_type().is_ok_and(|kind| kind.is_dir());
            let (Some(path_text), Some(name)) = (
                super::strict_os_string(path.as_os_str()),
                super::strict_os_string(&item.file_name()),
            ) else {
                result.notices.push(super::non_unicode_notice(
                    is_dir,
                    Path::new(&directory.path),
                ));
                continue;
            };
            if directory.guarded && super::is_excluded(&path, exclusions) {
                continue;
            }
            match fs::symlink_metadata(&path) {
                Ok(metadata) => {
                    if is_dir {
                        subdirectories.push(Directory {
                            guarded: directory.guarded && guards(&path_text, lowered),
                            path: path_text.clone(),
                            id: None,
                            depth: directory.depth + 1,
                            // Read from the directory itself just now.
                            listed: None,
                        });
                    }
                    sink(super::entry_from_metadata(path_text, name, &metadata), None);
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => result.warnings.push(super::unreadable(
                    format!("metadata unavailable for {}: {error}", path.display()),
                    Some(&path),
                    Some(&error),
                )),
            }
        }
        Ok(true)
    }

    /// Whether an entry with these attributes and reparse tag is a
    /// directory the walk enters: a directory that is not a link (a
    /// name-surrogate reparse point such as a junction or a symbolic link).
    fn is_walked_directory(attributes: u32, reparse_tag: u32) -> bool {
        let is_link =
            attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 && reparse_tag & NAME_SURROGATE != 0;
        attributes & FILE_ATTRIBUTE_DIRECTORY != 0 && !is_link
    }

    /// What a file's own record says about it, as opposed to the copy a
    /// directory listing gives.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct FileStat {
        pub attributes: u32,
        /// Only meaningful with the reparse-point attribute; 0 otherwise.
        pub reparse_tag: u32,
        pub size: u64,
        /// Unix seconds.
        pub created: i64,
        /// Unix seconds.
        pub modified: i64,
        /// Number of names (hard links) the file has.
        pub links: u32,
    }

    impl FileStat {
        /// Whether the file is a directory that a walk lists as one, not
        /// a link to one.
        pub fn is_directory(&self) -> bool {
            is_walked_directory(self.attributes, self.reparse_tag)
        }
    }

    impl FileInformation {
        fn index(&self) -> u64 {
            (u64::from(self.index_high) << 32) | u64::from(self.index_low)
        }

        /// The file's metadata, without its reparse tag.
        fn stat(&self) -> FileStat {
            let filetime = |time: &FileTime| (i64::from(time.high) << 32) | i64::from(time.low);
            FileStat {
                attributes: self.attributes,
                reparse_tag: 0,
                size: (u64::from(self.size_high) << 32) | u64::from(self.size_low),
                created: unix_seconds(filetime(&self.creation)),
                modified: unix_seconds(filetime(&self.write)),
                links: self.links,
            }
        }
    }

    /// `GetFileInformationByHandle` on `handle`.
    fn information(handle: Handle) -> io::Result<FileInformation> {
        let mut info = FileInformation::default();
        // SAFETY: `info` is a writable `BY_HANDLE_FILE_INFORMATION`.
        if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info)
    }

    /// The reparse tag of the reparse point behind `handle`.
    fn reparse_tag(handle: Handle) -> io::Result<u32> {
        // `FILE_ATTRIBUTE_TAG_INFO`: the attributes, then the tag.
        let mut info = [0u32; 2];
        // SAFETY: `info` is a writable `FILE_ATTRIBUTE_TAG_INFO` of the
        // size passed.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                handle,
                FILE_ATTRIBUTE_TAG_INFO,
                info.as_mut_ptr().cast(),
                size_of_val(&info) as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info[1])
    }

    /// Reads file metadata by file ID on one volume, without resolving a
    /// path for each file.
    pub struct FileIdReader {
        hint: OwnedHandle,
    }

    impl FileIdReader {
        /// A reader for the volume containing `volume_path`.
        pub fn open(volume_path: &Path) -> Result<Self> {
            Ok(Self {
                hint: open_path(&volume_root(volume_path)?)?,
            })
        }

        /// The current metadata of the file with this ID. A link is not
        /// followed, and no access to the file's contents is requested. A
        /// reparse point whose tag cannot be read is an error.
        pub fn metadata(&self, id: u64) -> io::Result<FileStat> {
            let descriptor = FileIdDescriptor {
                size: size_of::<FileIdDescriptor>() as u32,
                kind: 0, // FileIdType
                file_id: id,
                _union_tail: 0,
            };
            let handle = unsafe {
                OpenFileById(
                    self.hint.0,
                    &descriptor,
                    0,
                    SHARE_ALL,
                    null_mut(),
                    FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let handle = OwnedHandle(handle);
            let mut stat = information(handle.0)?.stat();
            if stat.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                stat.reparse_tag = reparse_tag(handle.0)?;
            }
            Ok(stat)
        }
    }

    #[cfg(test)]
    mod tests;
}

#[cfg(test)]
mod journal_tests;

#[cfg(test)]
mod scan_tests;
