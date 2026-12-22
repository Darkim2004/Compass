use crate::catalog::discover::drive_root;
use compass_service::Bounded;
use serde::Serialize;
use std::time::Duration;
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumeInformationW};

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_RAMDISK: u32 = 6;
const MAX_NAME: usize = 261;

static LOOK: Bounded = Bounded::new("compass-drive-names", Duration::from_secs(1));

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct DriveName {
    pub path: String,
    pub label: Option<String>,
    pub file_system: Option<String>,
}

pub fn ask(paths: Vec<String>) -> Vec<DriveName> {
    LOOK.ask(move || paths.into_iter().filter_map(drive_name).collect())
}

fn drive_name(path: String) -> Option<DriveName> {
    let root = drive_root(&path).filter(|root| root.eq_ignore_ascii_case(&path))?;
    let root: Vec<u16> = root.encode_utf16().chain([0]).collect();
    // SAFETY: `root` is NUL-terminated and outlives the call.
    let kind = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
    if ![DRIVE_REMOVABLE, DRIVE_FIXED, DRIVE_RAMDISK].contains(&kind) {
        return None;
    }
    let mut label = [0u16; MAX_NAME];
    let mut file_system = [0u16; MAX_NAME];
    // SAFETY: `root` is NUL-terminated and, like the two buffers, outlives the
    // call, which is told their lengths.
    unsafe {
        GetVolumeInformationW(
            PCWSTR(root.as_ptr()),
            Some(&mut label),
            None,
            None,
            None,
            Some(&mut file_system),
        )
    }
    .ok()?;
    let unnamed = (kind == DRIVE_FIXED).then(|| "Local Disk".to_owned());
    Some(DriveName {
        path,
        label: text(&label).or(unnamed),
        file_system: text(&file_system),
    })
}

fn text(buffer: &[u16]) -> Option<String> {
    let end = buffer.iter().position(|&unit| unit == 0)?;
    let text = String::from_utf16_lossy(&buffer[..end]).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests;
