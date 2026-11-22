//! End the programs running from an executable about to be replaced or
//! deleted: the launcher, which runs in every signed-in user's session and
//! keeps its executable open.
//!
//! The processes are ended, not asked to close: the Restart Manager's polite
//! shutdown waited about 30 seconds for a console program before giving up,
//! and the launcher keeps nothing in memory that a removal or an upgrade
//! needs.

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

/// What `end_running` did.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Ended {
    /// Processes ended.
    pub ended: usize,
    /// Processes that may run `exe` but could not be ended, with the reason.
    pub failures: Vec<String>,
}

/// End every process whose image is `exe` and wait for it to exit. Only
/// processes with `exe`'s file name are opened; ending another user's needs
/// administrator rights, and one that cannot be opened is reported.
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

/// Every process's ID and executable file name.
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

/// File names compared as Windows does for ASCII letters.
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
mod tests {
    use super::*;

    #[test]
    fn a_program_running_from_the_executable_is_ended_and_others_are_kept() {
        let dir = std::env::temp_dir().join(format!("compass-running-{}", std::process::id()));
        let other = dir.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let system = std::env::var_os("SystemRoot").unwrap();
        let ping = Path::new(&system).join(r"System32\PING.EXE");
        let exe = dir.join("Compass-Test-Ping.exe");
        // The same file name in another folder is another executable.
        let namesake = other.join("compass-test-ping.exe");
        std::fs::copy(&ping, &exe).unwrap();
        std::fs::copy(&ping, &namesake).unwrap();
        let spawn = |exe: &Path| {
            std::process::Command::new(exe)
                .args(["-n", "60", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        };
        let mut target = spawn(&exe);
        let mut kept = spawn(&namesake);
        let spelled = PathBuf::from(exe.to_string_lossy().to_uppercase());
        let ended = end_running(&spelled).unwrap();
        let target_exit = target.wait().unwrap();
        let kept_running = kept.try_wait().unwrap().is_none();
        let _ = kept.kill();
        let _ = kept.wait();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            ended,
            Ended {
                ended: 1,
                failures: Vec::new()
            }
        );
        assert_eq!(target_exit.code(), Some(1));
        assert!(kept_running);
        assert_eq!(end_running(&exe).unwrap(), Ended::default());
    }
}
