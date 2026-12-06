use super::scope::path_eq;
use super::{wide, Handle};
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Ended {
    pub ended: usize,
    pub failures: Vec<String>,
}

pub(super) fn end_running(exe: &Path) -> std::io::Result<Ended> {
    let mut result = Ended::default();
    let Some(name) = exe.file_name() else {
        return Ok(result);
    };
    let name = wide(name);
    let name = &name[..name.len() - 1];
    for (process_id, image) in processes()? {
        if !eq_ignore_case(&image, name) || process_id == std::process::id() {
            continue;
        }
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
                0,
                process_id,
            )
        };
        if handle.is_null() {
            let error = std::io::Error::last_os_error();
            result
                .failures
                .push(format!("process {process_id}: {error}"));
            continue;
        }
        let handle = Handle(handle);
        if !image_path(&handle).is_some_and(|path| path_eq(&path, exe)) {
            continue;
        }
        if unsafe { TerminateProcess(handle.0, 1) } == 0 {
            let error = std::io::Error::last_os_error();
            result
                .failures
                .push(format!("process {process_id}: {error}"));
            continue;
        }
        if unsafe { WaitForSingleObject(handle.0, 5_000) } != WAIT_OBJECT_0 {
            result
                .failures
                .push(format!("process {process_id} did not exit within 5 s"));
            continue;
        }
        result.ended += 1;
    }
    Ok(result)
}

fn processes() -> std::io::Result<Vec<(u32, Vec<u16>)>> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    let snapshot = Handle(snapshot);
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut found = Vec::new();
    let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) } != 0;
    while more {
        let length = entry
            .szExeFile
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(entry.szExeFile.len());
        found.push((entry.th32ProcessID, entry.szExeFile[..length].to_vec()));
        more = unsafe { Process32NextW(snapshot.0, &mut entry) } != 0;
    }
    Ok(found)
}

fn image_path(process: &Handle) -> Option<PathBuf> {
    let mut buffer = vec![0u16; 32_768];
    let mut size = buffer.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process.0,
            PROCESS_NAME_WIN32,
            buffer.as_mut_ptr(),
            &mut size,
        )
    };
    (ok != 0).then(|| PathBuf::from(String::from_utf16_lossy(&buffer[..size as usize])))
}

fn eq_ignore_case(left: &[u16], right: &[u16]) -> bool {
    let fold = |unit: u16| {
        if (u16::from(b'A')..=u16::from(b'Z')).contains(&unit) {
            unit + 32
        } else {
            unit
        }
    };
    left.len() == right.len() && left.iter().zip(right).all(|(&l, &r)| fold(l) == fold(r))
}

#[cfg(test)]
mod tests;
