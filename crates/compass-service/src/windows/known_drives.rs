use super::startup::subkeys;
use super::{wide, Handle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;
use windows_sys::Wdk::Storage::FileSystem::{
    FileFsDriverPathInformation, NtQueryVolumeInformationFile,
};
use windows_sys::Win32::Foundation::{
    ERROR_SUCCESS, INVALID_HANDLE_VALUE, STATUS_OBJECT_NAME_NOT_FOUND, STATUS_SUCCESS,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD};
use windows_sys::Win32::System::Services::SERVICE_FILE_SYSTEM_DRIVER;
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

const PATIENCE: Duration = Duration::from_secs(1);
const SERVICES: &str = r"SYSTEM\CurrentControlSet\Services";
const GOOGLE_DRIVER: &str = "googledrivefs";
const DISK_DRIVERS: [&str; 4] = ["Ntfs", "ReFS", "fastfat", "exfat"];

static ASKING: AtomicBool = AtomicBool::new(false);

pub(crate) fn google_drives(devices: Vec<String>) -> Vec<bool> {
    ask(&ASKING, PATIENCE, move || {
        let drivers = google_drivers();
        devices
            .iter()
            .map(|device| is_google_drive(device, &drivers))
            .collect()
    })
}

fn ask(
    asking: &'static AtomicBool,
    patience: Duration,
    look: impl FnOnce() -> Vec<bool> + Send + 'static,
) -> Vec<bool> {
    if asking.swap(true, Ordering::AcqRel) {
        return Vec::new();
    }
    let (answer, answered) = mpsc::channel();
    let worker = thread::Builder::new()
        .name("compass-known-drives".into())
        .spawn(move || {
            let found = look();
            asking.store(false, Ordering::Release);
            let _ = answer.send(found);
        });
    if worker.is_err() {
        asking.store(false, Ordering::Release);
    }
    answered.recv_timeout(patience).unwrap_or_default()
}

fn is_google_drive(device: &str, drivers: &[String]) -> bool {
    if drivers.is_empty() || !is_volume_device(device) {
        return false;
    }
    open(device).is_some_and(|volume| is_googles(drivers, |driver| in_path(&volume, driver)))
}

fn is_googles(drivers: &[String], in_path: impl Fn(&str) -> Option<bool>) -> bool {
    drivers.iter().any(|driver| in_path(driver) == Some(true))
        && DISK_DRIVERS
            .iter()
            .all(|driver| in_path(driver) == Some(false))
}

fn is_volume_device(device: &str) -> bool {
    device
        .strip_prefix(r"\Device\Volume{")
        .and_then(|rest| rest.strip_suffix('}'))
        .is_some_and(|guid| {
            guid.len() == 36
                && guid
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
        })
}

fn google_drivers() -> Vec<String> {
    subkeys(HKEY_LOCAL_MACHINE, SERVICES)
        .unwrap_or_default()
        .into_iter()
        .filter(|service| is_google_driver(service) && is_file_system(service))
        .collect()
}

fn is_google_driver(service: &str) -> bool {
    service
        .to_ascii_lowercase()
        .strip_prefix(GOOGLE_DRIVER)
        .is_some_and(|version| {
            !version.is_empty() && version.bytes().all(|byte| byte.is_ascii_digit())
        })
}

fn is_file_system(service: &str) -> bool {
    let mut kind = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: the names are null-terminated, and `kind` holds the `size` bytes
    // of the one type asked for.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            wide(format!(r"{SERVICES}\{service}")).as_ptr(),
            wide("Type").as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut kind as *mut u32).cast(),
            &mut size,
        )
    };
    status == ERROR_SUCCESS && kind == SERVICE_FILE_SYSTEM_DRIVER
}

fn open(device: &str) -> Option<Handle> {
    let path = wide(format!(r"\\?\GLOBALROOT{device}\"));
    // SAFETY: `path` is null-terminated and outlives the call; no security
    // attributes or template are passed.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    (handle != INVALID_HANDLE_VALUE).then_some(Handle(handle))
}

fn in_path(volume: &Handle, driver: &str) -> Option<bool> {
    let (mut query, length) = driver_query(driver);
    // SAFETY: plain data, filled by the call below.
    let mut result: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: a live handle, and `query` holds at least the length passed, in
    // the layout and on the 8-byte boundary the class asks for.
    let status = unsafe {
        NtQueryVolumeInformationFile(
            volume.0,
            &mut result,
            query.as_mut_ptr().cast(),
            length as u32,
            FileFsDriverPathInformation,
        )
    };
    match status {
        STATUS_SUCCESS => Some(query[0].to_le_bytes()[0] != 0),
        STATUS_OBJECT_NAME_NOT_FOUND => Some(false),
        _ => None,
    }
}

// FILE_FS_DRIVER_PATH_INFORMATION: the answer, the name's length in bytes at 4,
// the name at 8.
fn driver_query(driver: &str) -> (Vec<u64>, usize) {
    let name: Vec<u8> = format!(r"\FileSystem\{driver}")
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let header = (name.len() as u64) << 32;
    let query = std::iter::once(header)
        .chain(name.chunks(8).map(|bytes| {
            let mut word = [0; 8];
            word[..bytes.len()].copy_from_slice(bytes);
            u64::from_le_bytes(word)
        }))
        .collect();
    (query, 8 + name.len())
}

#[cfg(test)]
mod tests;
