use super::{FileRef, ScanResult};
use crate::ffi::{
    final_path, information, open_directory_below, open_path, verbatim, volume_guid, volume_root,
    DeviceIoControl, FileIdDescriptor, FileInformation, FileTime, Handle, OpenFileById,
    OwnedHandle, ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_ID_TYPE, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FSCTL_READ_FILE_USN_DATA,
    INVALID_HANDLE_VALUE, SHARE_ALL, VOLUME_NAME_GUID,
};
use crate::usn::parse_records;
use anyhow::Result;
use compass_core::{fold, Entry};
use std::cell::Cell;
use std::ffi::c_void;
use std::fs;
use std::io;
use std::mem::size_of;
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};

const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const NAME_SURROGATE: u32 = 0x2000_0000;
const FILE_ATTRIBUTE_TAG_INFO: u32 = 9;
const FILE_ID_BOTH_DIRECTORY_INFO: u32 = 10;
const FILE_FULL_DIRECTORY_INFO: u32 = 14;
const FILE_FULL_DIRECTORY_RESTART_INFO: u32 = 15;
const LISTING_BUFFER: usize = 64 * 1024;
const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_NO_MORE_FILES: i32 = 18;
const ERROR_INVALID_PARAMETER: i32 = 87;
const ERROR_DIRECTORY: i32 = 267;
const ERROR_REPARSE_POINT_ENCOUNTERED: i32 = 4395;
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

fn unix_seconds(filetime: i64) -> i64 {
    (filetime - UNIX_EPOCH_FILETIME) / 10_000_000
}

struct Listing {
    first: u32,
    next: u32,
    id_at: Option<usize>,
    header: usize,
}

const WITH_IDS: Listing = Listing {
    first: FILE_ID_BOTH_DIRECTORY_INFO,
    next: FILE_ID_BOTH_DIRECTORY_INFO,
    id_at: Some(96),
    header: 104,
};

const WITHOUT_IDS: Listing = Listing {
    first: FILE_FULL_DIRECTORY_RESTART_INFO,
    next: FILE_FULL_DIRECTORY_INFO,
    id_at: None,
    header: 68,
};

struct Anchor {
    handle: fs::File,
    base: usize,
}

impl Anchor {
    fn open(&self, path: &str) -> io::Result<fs::File> {
        open_directory_below(&self.handle, &path[self.base..])
    }
}

struct Directory {
    path: String,
    id: Option<u64>,
    depth: usize,
    guarded: bool,
    listed: Option<ListedDirectory>,
}

struct ListedDirectory {
    name: String,
    created: i64,
    modified: i64,
    attributes: u32,
    parent: Option<u64>,
}

impl ListedDirectory {
    fn entry(
        self,
        path: &str,
        id: Option<u64>,
        own: Option<(u64, u32, FileStat)>,
        root_serial: Option<u32>,
    ) -> (Entry, Option<FileRef>) {
        let (created, modified, attributes) = match own {
            Some((own_id, serial, stat))
                if id.map_or(true, |id| own_id == id) && Some(serial) == root_serial =>
            {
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
        let file = id
            .zip(self.parent)
            .map(|(id, parent)| FileRef { id, parent });
        (entry, file)
    }
}

struct Listed<'a> {
    name: &'a [u8],
    attributes: u32,
    reparse_tag: u32,
    size: u64,
    created: i64,
    modified: i64,
    id: Option<u64>,
}

enum ListError {
    Unsupported(io::Error),
    Io(io::Error),
}

fn open_directory(path: impl AsRef<Path>, access: u32) -> io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .access_mode(access)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(verbatim(path.as_ref()))
}

fn is_link_refusal(error: &io::Error) -> bool {
    error.raw_os_error() == Some(ERROR_REPARSE_POINT_ENCOUNTERED)
}

fn is_replaced(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound
        || error.raw_os_error() == Some(ERROR_DIRECTORY)
        || is_link_refusal(error)
}

fn is_share(root: &Path) -> bool {
    matches!(
        root.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
    )
}

fn list_directory(
    handle: &fs::File,
    listing: &Listing,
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
                if first { listing.first } else { listing.next },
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
                Some(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED | ERROR_INVALID_PARAMETER)
                    if first =>
                {
                    Err(ListError::Unsupported(error))
                }
                _ => Err(ListError::Io(error)),
            };
        }
        first = false;
        let bytes: &[u8] =
            unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), size) };
        let mut offset = 0usize;
        loop {
            let truncated =
                || ListError::Io(io::Error::other("truncated directory listing record"));
            let record = bytes
                .get(offset..)
                .filter(|record| record.len() >= listing.header)
                .ok_or_else(truncated)?;
            let u32_at =
                |at: usize| u32::from_le_bytes(record[at..at + 4].try_into().expect("four bytes"));
            let i64_at =
                |at: usize| i64::from_le_bytes(record[at..at + 8].try_into().expect("eight bytes"));
            let next = u32_at(0) as usize;
            let name = record
                .get(listing.header..listing.header + u32_at(60) as usize)
                .ok_or_else(truncated)?;
            let listed = Listed {
                name,
                attributes: u32_at(56),
                reparse_tag: u32_at(64),
                size: i64_at(40) as u64,
                created: i64_at(8),
                modified: i64_at(24),
                id: listing.id_at.map(|at| i64_at(at) as u64),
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

fn guards(directory: &str, exclusions: &[String]) -> bool {
    if exclusions.is_empty() {
        return false;
    }
    let mut prefix = fold(directory);
    if !prefix.ends_with('\\') {
        prefix.push('\\');
    }
    exclusions
        .iter()
        .any(|excluded| excluded.starts_with(&prefix))
}

fn is_on_drive(opened: Handle, named: &Path) -> bool {
    let drive = volume_root(named).ok().and_then(|root| volume_guid(&root));
    drive.is_some_and(|guid| {
        final_path(opened, VOLUME_NAME_GUID).is_ok_and(|path| is_on_volume(&path, &guid))
    })
}

fn is_on_volume(path: &str, guid: &str) -> bool {
    path.to_lowercase().starts_with(&guid.to_lowercase())
}

pub(super) fn walk_from(
    start: &Path,
    below: Option<&Path>,
    exclusions: &[PathBuf],
    cancel: &AtomicBool,
    result: &mut ScanResult,
    sink: &mut dyn FnMut(Entry, Option<FileRef>),
) -> bool {
    use std::os::windows::io::AsRawHandle;
    if cancel.load(Ordering::Relaxed) {
        return false;
    }
    let metadata = match fs::symlink_metadata(verbatim(start)) {
        Ok(metadata) => metadata,
        Err(error) => {
            result.warnings.push(super::unreadable(
                format!("cannot scan {}: {error}", start.display()),
                Some(start),
                Some(&error),
            ));
            return true;
        }
    };
    let name = start.file_name().unwrap_or(start.as_os_str());
    let (Some(start_text), Some(name)) = (
        super::strict_os_string(start.as_os_str()),
        super::strict_os_string(name),
    ) else {
        result.notices.push(super::non_unicode_notice(
            metadata.is_dir(),
            start.parent().unwrap_or(start),
        ));
        return true;
    };
    let listable = metadata.is_dir()
        || (below.is_none()
            && metadata.file_type().is_symlink()
            && fs::metadata(verbatim(start)).is_ok_and(|target| target.is_dir()));
    let entry = super::entry_from_metadata(start_text.clone(), name, &metadata);
    let mut unopened_start = if metadata.is_dir() && start.parent().is_some() {
        Some(entry)
    } else {
        sink(entry, None);
        None
    };
    if !listable {
        return true;
    }
    let on_its_drive = Cell::new(false);
    let mut sink = |entry, file: Option<FileRef>| sink(entry, file.filter(|_| on_its_drive.get()));

    let base = match below {
        Some(root) => start_text.len() - super::split_at(root, start).1.as_os_str().len(),
        None => join(&start_text, "").len(),
    };
    let anchorable = !is_share(below.unwrap_or(start));
    let root = below
        .filter(|_| anchorable)
        .map(|root| open_directory(root, FILE_READ_ATTRIBUTES));
    let mut anchor = match root.transpose() {
        Ok(handle) => handle.map(|handle| Anchor { handle, base }),
        Err(error) => {
            if let Some(entry) = unopened_start {
                sink(entry, None);
            }
            result.warnings.push(super::unreadable(
                format!("cannot scan {}: {error}", start.display()),
                Some(start),
                Some(&error),
            ));
            return true;
        }
    };

    let folded: Vec<String> = exclusions
        .iter()
        .filter_map(|excluded| super::strict_os_string(excluded.as_os_str()))
        .map(|excluded| fold(&excluded))
        .collect();
    // Eight-byte units keep the records aligned.
    let mut buffer = vec![0u64; LISTING_BUFFER / 8];
    let mut pending = vec![Directory {
        guarded: guards(&start_text, &folded),
        path: start_text,
        id: None,
        depth: 0,
        listed: None,
    }];
    let mut root_serial = None;
    while let Some(mut directory) = pending.pop() {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let report = |error: io::Error, result: &mut ScanResult| {
            if directory.depth == 0 || !is_replaced(&error) {
                result.warnings.push(super::unreadable(
                    format!("cannot scan {}: {error}", directory.path),
                    Some(Path::new(&directory.path)),
                    Some(&error),
                ));
            }
        };
        let deferred = directory.listed.take();
        let opened = match &anchor {
            Some(anchor) => anchor.open(&directory.path),
            None => open_directory(&directory.path, FILE_LIST_DIRECTORY),
        };
        let handle = match opened {
            Ok(handle) => handle,
            Err(error) if directory.depth == 0 && anchor.is_some() && is_link_refusal(&error) => {
                result.start_refused = true;
                return true;
            }
            Err(error) => {
                if let Some(entry) = unopened_start.take() {
                    sink(entry, None);
                }
                if let Some(listed) = deferred {
                    let (entry, file) = listed.entry(&directory.path, directory.id, None, None);
                    sink(entry, file);
                }
                report(error, result);
                continue;
            }
        };
        let raw = handle.as_raw_handle() as Handle;
        if directory.depth == 0 && below.is_none() {
            on_its_drive.set(is_on_drive(raw, start));
        }
        if let Some(entry) = unopened_start.take() {
            sink(entry, own_file_ref(raw));
        }
        let own = information(raw).ok();
        if directory.depth == 0 {
            root_serial = own.as_ref().map(|info| info.volume);
        }
        if let Some(listed) = deferred {
            let own = own
                .as_ref()
                .map(|info| (info.index(), info.volume, info.stat()));
            let (entry, file) = listed.entry(&directory.path, directory.id, own, root_serial);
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
                    subdirectories.push(Directory {
                        guarded: directory.guarded && guards(&path, &folded),
                        path,
                        id: listed.id,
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
                    listed
                        .id
                        .zip(own_id)
                        .map(|(id, parent)| FileRef { id, parent }),
                );
                true
            };
            match list_directory(&handle, &WITH_IDS, &mut buffer, &mut each) {
                Err(ListError::Unsupported(_)) => {
                    list_directory(&handle, &WITHOUT_IDS, &mut buffer, &mut each)
                }
                listed => listed,
            }
        };
        match listed {
            Ok(true) => {}
            Ok(false) => return false,
            Err(ListError::Unsupported(error) | ListError::Io(error)) => report(error, result),
        }
        if anchorable && anchor.is_none() {
            anchor = Some(Anchor { handle, base });
        }
        // Popped from the end, so reversed to keep listing order.
        pending.extend(subdirectories.into_iter().rev());
    }
    true
}

fn is_walked_directory(attributes: u32, reparse_tag: u32) -> bool {
    let is_link =
        attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 && reparse_tag & NAME_SURROGATE != 0;
    attributes & FILE_ATTRIBUTE_DIRECTORY != 0 && !is_link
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

impl FileInformation {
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

fn reparse_tag(handle: Handle) -> io::Result<u32> {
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

fn own_file_ref(handle: Handle) -> Option<FileRef> {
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

pub struct FileIdReader {
    hint: OwnedHandle,
}

impl FileIdReader {
    pub fn open(volume_path: &Path) -> Result<Self> {
        Ok(Self {
            hint: open_path(&volume_root(volume_path)?)?,
        })
    }

    pub fn metadata(&self, id: u64) -> io::Result<FileStat> {
        let descriptor = FileIdDescriptor {
            size: size_of::<FileIdDescriptor>() as u32,
            kind: FILE_ID_TYPE,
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
