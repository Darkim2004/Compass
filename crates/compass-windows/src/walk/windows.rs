use super::{FileRef, ScanResult};
use crate::ffi::{
    information, open_path, volume_root, DeviceIoControl, FileIdDescriptor, FileInformation,
    FileTime, Handle, OpenFileById, OwnedHandle, ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_TYPE, FSCTL_READ_FILE_USN_DATA, INVALID_HANDLE_VALUE,
    SHARE_ALL,
};
use crate::usn::parse_records;
use anyhow::Result;
use compass_core::Entry;
use std::ffi::c_void;
use std::fs;
use std::io;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};

const FILE_LIST_DIRECTORY: u32 = 0x0001;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const NAME_SURROGATE: u32 = 0x2000_0000;
const FILE_ATTRIBUTE_TAG_INFO: u32 = 9;
const FILE_ID_BOTH_DIRECTORY_INFO: u32 = 10;
const LISTED_HEADER: usize = 104;
const LISTING_BUFFER: usize = 64 * 1024;
const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_NO_MORE_FILES: i32 = 18;
const ERROR_INVALID_PARAMETER: i32 = 87;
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

struct Listed<'a> {
    name: &'a [u8],
    attributes: u32,
    reparse_tag: u32,
    size: u64,
    created: i64,
    modified: i64,
    id: u64,
}

enum ListError {
    Unsupported,
    Io(io::Error),
}

fn open_directory(path: &str) -> io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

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
                Some(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED | ERROR_INVALID_PARAMETER)
                    if first =>
                {
                    Err(ListError::Unsupported)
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
                .filter(|record| record.len() >= LISTED_HEADER)
                .ok_or_else(truncated)?;
            let u32_at =
                |at: usize| u32::from_le_bytes(record[at..at + 4].try_into().expect("four bytes"));
            let i64_at =
                |at: usize| i64::from_le_bytes(record[at..at + 8].try_into().expect("eight bytes"));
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
    let mut prefix = directory.to_lowercase();
    if !prefix.ends_with('\\') {
        prefix.push('\\');
    }
    exclusions
        .iter()
        .any(|excluded| excluded.starts_with(&prefix))
}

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
    let listable = metadata.is_dir()
        || (follow_link
            && metadata.file_type().is_symlink()
            && fs::metadata(root).is_ok_and(|target| target.is_dir()));
    let entry = super::entry_from_metadata(root_text.clone(), name, &metadata);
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
    let mut root_serial = None;
    while let Some(mut directory) = pending.pop() {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let report = |error: io::Error, result: &mut ScanResult| {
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
