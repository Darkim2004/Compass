use super::{Drive, DriveKind, JournalState, Mount, VolumeIdentity};
use crate::ffi::{
    file_reference_and_serial, last_error, volume_guid, volume_root, wide_null, CreateFileW,
    GetDriveTypeW, GetLastError, GetLogicalDrives, OwnedHandle, QueryDosDeviceW, DRIVE_FIXED,
    DRIVE_REMOVABLE, DRIVE_UNKNOWN, FILE_FLAG_BACKUP_SEMANTICS, INVALID_HANDLE_VALUE,
    OPEN_EXISTING, SHARE_READ_WRITE,
};
use crate::usn::journal_state;
use anyhow::Result;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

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

pub fn dos_device(root: &Path) -> Option<String> {
    let root = volume_root(root).ok()?;
    let letter = wide_null(root.to_str()?.trim_end_matches('\\'));
    let mut targets = [0u16; 1024];
    // SAFETY: `letter` is null-terminated and `targets` holds the length passed.
    let length =
        unsafe { QueryDosDeviceW(letter.as_ptr(), targets.as_mut_ptr(), targets.len() as u32) };
    let current = targets[..length as usize].split(|&unit| unit == 0).next()?;
    String::from_utf16(current)
        .ok()
        .filter(|device| !device.is_empty())
}

pub fn mount(root: &Path, with_journal: bool) -> Mount {
    let root = match volume_root(root) {
        Ok(root) => root,
        Err(error) => return Mount::unread(&error),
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
        Err(error) => return Mount::unread(&error),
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

fn mount_error_state(root: &Path, code: u32) -> Mount {
    const ERROR_FILE_NOT_FOUND: u32 = 2;
    const ERROR_PATH_NOT_FOUND: u32 = 3;
    const ERROR_ACCESS_DENIED: u32 = 5;
    const ERROR_INVALID_DRIVE: u32 = 15;
    const ERROR_NOT_READY: u32 = 21;
    const ERROR_UNRECOGNIZED_VOLUME: u32 = 1005;
    match code {
        ERROR_FILE_NOT_FOUND
        | ERROR_PATH_NOT_FOUND
        | ERROR_INVALID_DRIVE
        | ERROR_NOT_READY
        | ERROR_UNRECOGNIZED_VOLUME => Mount::Absent,
        _ => Mount::Unknown {
            why: format!("open {} failed with Win32 error {code}", root.display()),
            denied: code == ERROR_ACCESS_DENIED,
        },
    }
}
#[cfg(test)]
mod tests;
