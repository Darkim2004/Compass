use crate::walk::strict_os_string;
use anyhow::{anyhow, ensure, Context, Result};
use std::ffi::{c_void, OsString};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::null_mut;

pub(crate) type Handle = *mut c_void;
pub(crate) const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;
pub(crate) const GENERIC_READ: u32 = 0x8000_0000;
pub(crate) const SHARE_READ_WRITE: u32 = 3;
pub(crate) const OPEN_EXISTING: u32 = 3;
pub(crate) const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
pub(crate) const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

pub(crate) const DRIVE_UNKNOWN: u32 = 0;
pub(crate) const DRIVE_REMOVABLE: u32 = 2;
pub(crate) const DRIVE_FIXED: u32 = 3;

pub(crate) const FILE_ID_TYPE: u32 = 0;

pub(crate) const VOLUME_NAME_DOS: u32 = 0;
pub(crate) const VOLUME_NAME_GUID: u32 = 1;
const VOLUME_NAME_CHARS: usize = 50;

const FILE_DEVICE_FILE_SYSTEM: u32 = 9;
const METHOD_BUFFERED: u32 = 0;
const METHOD_NEITHER: u32 = 3;
// The method is part of each code and must match winioctl.h: NTFS rejects
// another with ERROR_INVALID_FUNCTION.
pub(crate) const FSCTL_ENUM_USN_DATA: u32 = ctl_code(44, METHOD_NEITHER);
pub(crate) const FSCTL_READ_USN_JOURNAL: u32 = ctl_code(46, METHOD_NEITHER);
pub(crate) const FSCTL_QUERY_USN_JOURNAL: u32 = ctl_code(61, METHOD_BUFFERED);
pub(crate) const FSCTL_CREATE_USN_JOURNAL: u32 = ctl_code(57, METHOD_NEITHER);
pub(crate) const FSCTL_READ_FILE_USN_DATA: u32 = ctl_code(58, METHOD_NEITHER);
pub(crate) const FSCTL_QUERY_FILE_LAYOUT: u32 = ctl_code(157, METHOD_NEITHER);

pub(crate) const BUFFER_SIZE: usize = 1024 * 1024;

pub(crate) const SHARE_ALL: u32 = 7;
pub(crate) const ERROR_INVALID_FUNCTION: i32 = 1;
pub(crate) const ERROR_NOT_SUPPORTED: i32 = 50;

pub(crate) const FILE_LIST_DIRECTORY: u32 = 0x0001;
pub(crate) const FILE_READ_ATTRIBUTES: u32 = 0x0080;
const SYNCHRONIZE: u32 = 0x0010_0000;
const OBJ_CASE_INSENSITIVE: u32 = 0x0040;
const OBJ_DONT_REPARSE: u32 = 0x1000;
const FILE_DIRECTORY_FILE: u32 = 0x0001;
const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0020;
const FILE_OPEN_FOR_BACKUP_INTENT: u32 = 0x4000;

const fn ctl_code(function: u32, method: u32) -> u32 {
    (FILE_DEVICE_FILE_SYSTEM << 16) | (function << 2) | method
}

#[link(name = "kernel32")]
extern "system" {
    pub(crate) fn GetLogicalDrives() -> u32;
    pub(crate) fn GetDriveTypeW(path: *const u16) -> u32;
    pub(crate) fn QueryDosDeviceW(device: *const u16, target: *mut u16, length: u32) -> u32;
    pub(crate) fn GetVolumeNameForVolumeMountPointW(
        mount_point: *const u16,
        volume_name: *mut u16,
        length: u32,
    ) -> i32;
    pub(crate) fn CreateFileW(
        path: *const u16,
        access: u32,
        share: u32,
        security: *mut c_void,
        disposition: u32,
        flags: u32,
        template: Handle,
    ) -> Handle;
    pub(crate) fn DeviceIoControl(
        device: Handle,
        code: u32,
        input: *mut c_void,
        input_len: u32,
        output: *mut c_void,
        output_len: u32,
        returned: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    pub(crate) fn CloseHandle(handle: Handle) -> i32;
    pub(crate) fn GetLastError() -> u32;
    pub(crate) fn GetFileInformationByHandle(handle: Handle, info: *mut FileInformation) -> i32;
    pub(crate) fn OpenFileById(
        volume_hint: Handle,
        file_id: *const FileIdDescriptor,
        access: u32,
        share: u32,
        security: *mut c_void,
        flags: u32,
    ) -> Handle;
    pub(crate) fn GetFinalPathNameByHandleW(
        handle: Handle,
        path: *mut u16,
        length: u32,
        flags: u32,
    ) -> u32;
    #[allow(clippy::too_many_arguments)] // The Win32 signature.
    pub(crate) fn GetVolumeInformationByHandleW(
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

#[link(name = "ntdll")]
extern "system" {
    fn NtOpenFile(
        handle: *mut Handle,
        access: u32,
        object: *const ObjectAttributes,
        status: *mut IoStatusBlock,
        share: u32,
        options: u32,
    ) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> u32;
}

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[repr(C)]
struct ObjectAttributes {
    length: u32,
    root: Handle,
    name: *const UnicodeString,
    attributes: u32,
    security_descriptor: *mut c_void,
    security_quality: *mut c_void,
}

#[repr(C)]
struct IoStatusBlock {
    status: usize,
    information: usize,
}

// FILE_ID_DESCRIPTOR: its union is 16 bytes (FILE_ID_128), the 64-bit
// member leaves the rest in `_union_tail`.
#[repr(C)]
pub(crate) struct FileIdDescriptor {
    pub(crate) size: u32,
    pub(crate) kind: u32,
    pub(crate) file_id: u64,
    pub(crate) _union_tail: u64,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct FileTime {
    pub(crate) low: u32,
    pub(crate) high: u32,
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct FileInformation {
    pub(crate) attributes: u32,
    pub(crate) creation: FileTime,
    pub(crate) access: FileTime,
    pub(crate) write: FileTime,
    pub(crate) volume: u32,
    pub(crate) size_high: u32,
    pub(crate) size_low: u32,
    pub(crate) links: u32,
    pub(crate) index_high: u32,
    pub(crate) index_low: u32,
}

pub(crate) struct OwnedHandle(pub(crate) Handle);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                CloseHandle(self.0);
            }
        }
    }
}

#[repr(C)]
pub(crate) struct MftEnumData {
    pub(crate) start: u64,
    pub(crate) low: i64,
    pub(crate) high: i64,
}
#[repr(C)]
pub(crate) struct QueryFileLayoutInput {
    pub(crate) filter_entry_count: u32,
    pub(crate) flags: u32,
    pub(crate) filter_type: u32,
    pub(crate) reserved: u32,
    pub(crate) filter: [u64; 2],
}
#[repr(C)]
pub(crate) struct ReadJournalData {
    pub(crate) start: i64,
    pub(crate) reason_mask: u32,
    pub(crate) return_only_on_close: u32,
    pub(crate) timeout: u64,
    pub(crate) bytes_to_wait: u64,
    pub(crate) journal_id: u64,
}

#[repr(C)]
pub(crate) struct CreateJournalData {
    pub(crate) maximum_size: u64,
    pub(crate) allocation_delta: u64,
}

impl FileInformation {
    pub(crate) fn index(&self) -> u64 {
        (u64::from(self.index_high) << 32) | u64::from(self.index_low)
    }
}

pub(crate) fn information(handle: Handle) -> io::Result<FileInformation> {
    let mut info = FileInformation::default();
    // SAFETY: `info` is a writable `BY_HANDLE_FILE_INFORMATION`.
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

pub(crate) fn open_volume(root: &Path) -> Result<OwnedHandle> {
    let letter = drive_letter(root)?;
    open_handle(
        &format!(r"\\.\{letter}:"),
        GENERIC_READ,
        FILE_ATTRIBUTE_NORMAL,
    )
    .with_context(|| format!("open volume for {}", root.display()))
}
pub(crate) fn open_path(path: &Path) -> Result<OwnedHandle> {
    let path_text = strict_os_string(path.as_os_str())
        .ok_or_else(|| anyhow!("path contains non-Unicode native text"))?;
    open_handle(&path_text, 0, FILE_FLAG_BACKUP_SEMANTICS)
        .with_context(|| format!("open {} to obtain its file reference", path.display()))
}
pub(crate) fn open_handle(path: &str, access: u32, flags: u32) -> Result<OwnedHandle> {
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

pub(crate) fn open_directory_below(root: &fs::File, relative: &str) -> io::Result<fs::File> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    let wide: Vec<u16> = relative.encode_utf16().collect();
    let length =
        u16::try_from(size_of_val(wide.as_slice())).map_err(|_| io::ErrorKind::InvalidInput)?;
    let name = UnicodeString {
        length,
        maximum_length: length,
        buffer: wide.as_ptr(),
    };
    let object = ObjectAttributes {
        length: size_of::<ObjectAttributes>() as u32,
        root: root.as_raw_handle().cast(),
        name: &name,
        attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        security_descriptor: null_mut(),
        security_quality: null_mut(),
    };
    let mut handle = null_mut();
    let mut result = IoStatusBlock {
        status: 0,
        information: 0,
    };
    // SAFETY: `root` is open, and `object`, `name` and the text it points to
    // outlive the synchronous call, which writes only `handle` and `result`.
    let status = unsafe {
        NtOpenFile(
            &mut handle,
            FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            &object,
            &mut result,
            SHARE_ALL,
            FILE_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_FOR_BACKUP_INTENT,
        )
    };
    if status < 0 {
        // SAFETY: a plain translation of a status code.
        let error = unsafe { RtlNtStatusToDosError(status) };
        return Err(io::Error::from_raw_os_error(error as i32));
    }
    // SAFETY: the call succeeded, so `handle` is open and owned by nobody else.
    Ok(unsafe { fs::File::from_raw_handle(handle.cast()) })
}

pub(crate) fn file_reference(handle: Handle) -> Result<u64> {
    file_reference_and_serial(handle).map(|(id, _)| id)
}

pub(crate) fn file_reference_and_serial(handle: Handle) -> Result<(u64, u32)> {
    let info = information(handle).context("GetFileInformationByHandle")?;
    Ok((info.index(), info.volume))
}

pub(crate) fn volume_root(root: &Path) -> Result<PathBuf> {
    Ok(PathBuf::from(format!("{}:\\", drive_letter(root)?)))
}

pub(crate) fn volume_guid(root: &Path) -> Option<String> {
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

pub(crate) fn final_path(handle: Handle, form: u32) -> Result<String> {
    let mut buffer = vec![0u16; 512];
    loop {
        // SAFETY: `buffer` is as long as the length passed.
        let length = unsafe {
            GetFinalPathNameByHandleW(handle, buffer.as_mut_ptr(), buffer.len() as u32, form)
        } as usize;
        if length == 0 {
            return Err(last_error("GetFinalPathNameByHandleW"));
        }
        if length < buffer.len() {
            buffer.truncate(length);
            return String::from_utf16(&buffer).context("the path is not Unicode");
        }
        // Too small: the return value is the size needed, with the NUL.
        buffer.resize(length, 0);
    }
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

pub fn verbatim(path: &Path) -> PathBuf {
    let mut components = path.components();
    let mut exact = match components.next() {
        Some(Component::Prefix(prefix)) if path.has_root() => match prefix.kind() {
            Prefix::Disk(letter) => PathBuf::from(format!(r"\\?\{}:", char::from(letter))),
            Prefix::UNC(server, share) => {
                let mut root = OsString::from(r"\\?\UNC\");
                root.push(server);
                root.push(r"\");
                root.push(share);
                PathBuf::from(root)
            }
            _ => return path.to_path_buf(),
        },
        _ => return path.to_path_buf(),
    };
    exact.push(components.as_path());
    exact
}

pub(crate) fn wide_null(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}
pub(crate) fn last_error(operation: &str) -> anyhow::Error {
    anyhow!("{operation} failed with Win32 error {}", unsafe {
        GetLastError()
    })
}

pub(crate) fn get_u16(bytes: &[u8], offset: usize) -> Result<u16> {
    let value = bytes
        .get(offset..offset + 2)
        .ok_or_else(|| anyhow!("truncated USN field"))?;
    Ok(u16::from_le_bytes([value[0], value[1]]))
}
pub(crate) fn get_u32(bytes: &[u8], offset: usize) -> Result<u32> {
    let value = bytes
        .get(offset..offset + 4)
        .ok_or_else(|| anyhow!("truncated USN field"))?;
    Ok(u32::from_le_bytes(value.try_into().unwrap()))
}
pub(crate) fn get_u64(bytes: &[u8], offset: usize) -> Result<u64> {
    let value = bytes
        .get(offset..offset + 8)
        .ok_or_else(|| anyhow!("truncated USN field"))?;
    Ok(u64::from_le_bytes(value.try_into().unwrap()))
}
pub(crate) fn get_i64(bytes: &[u8], offset: usize) -> Result<i64> {
    Ok(get_u64(bytes, offset)? as i64)
}

pub(crate) fn record_name(bytes: &[u8]) -> (String, bool) {
    let units = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect::<Vec<_>>();
    match String::from_utf16(&units) {
        Ok(name) => (name, true),
        Err(_) => (String::from_utf16_lossy(&units), false),
    }
}

#[cfg(test)]
mod tests;
