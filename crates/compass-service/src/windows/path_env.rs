//! The machine-wide `PATH` entry that makes the installed CLI runnable from
//! any new terminal.
//!
//! The value is read and written raw, so its type (normally `REG_EXPAND_SZ`)
//! and unexpanded references such as `%SystemRoot%` are kept. Entries are
//! compared after expanding environment references, ignoring case and
//! trailing separators, so an existing `%ProgramFiles%\Compass` counts.

use super::scope::path_eq;
use super::wide;
use anyhow::{bail, Result};
use std::path::Path;
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_LOCAL_MACHINE,
    KEY_QUERY_VALUE, KEY_SET_VALUE, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
};

const ENVIRONMENT_KEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
const PATH_VALUE: &str = "Path";

/// Append `dir` to the machine `PATH` unless an entry already names it.
/// Returns whether the value changed.
pub(super) fn add_to_machine_path(dir: &Path) -> Result<bool> {
    let changed = update(HKEY_LOCAL_MACHINE, ENVIRONMENT_KEY, |path| {
        with_entry(path, dir)
    })?;
    if changed {
        announce_environment_change();
    }
    Ok(changed)
}

/// Remove every machine `PATH` entry naming `dir`. Returns whether the
/// value changed.
pub(super) fn remove_from_machine_path(dir: &Path) -> Result<bool> {
    let changed = update(HKEY_LOCAL_MACHINE, ENVIRONMENT_KEY, |path| {
        without_entry(path, dir)
    })?;
    if changed {
        announce_environment_change();
    }
    Ok(changed)
}

/// `path` with `dir` appended, or `None` if an entry already names it.
fn with_entry(path: &str, dir: &Path) -> Option<String> {
    if path.split(';').any(|entry| names(entry, dir)) {
        return None;
    }
    let mut updated = path.trim_end_matches(';').to_owned();
    if !updated.is_empty() {
        updated.push(';');
    }
    updated.push_str(&dir.to_string_lossy());
    Some(updated)
}

/// `path` without the entries naming `dir`, or `None` if there are none.
/// Every other entry, empty ones included, is kept as it was.
fn without_entry(path: &str, dir: &Path) -> Option<String> {
    let entries: Vec<&str> = path.split(';').collect();
    let kept: Vec<&str> = entries
        .iter()
        .copied()
        .filter(|entry| !names(entry, dir))
        .collect();
    (kept.len() != entries.len()).then(|| kept.join(";"))
}

fn names(entry: &str, dir: &Path) -> bool {
    let entry = expand(entry.trim().trim_matches('"'));
    let entry = entry.trim_end_matches(['\\', '/']);
    !entry.is_empty() && path_eq(Path::new(entry), dir)
}

/// Expand `%NAME%` references from this process's environment, leaving
/// unknown ones as they are.
fn expand(value: &str) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => match std::env::var(&after[..end]) {
                Ok(expanded) if end > 0 => {
                    out.push_str(&expanded);
                    rest = &after[end + 1..];
                }
                _ => {
                    out.push('%');
                    rest = after;
                }
            },
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// Read the `Path` value under `root\subkey`, let `change` compute a new
/// one, and write it back with the same type. A missing value counts as
/// empty and is created as `REG_EXPAND_SZ`.
fn update(root: HKEY, subkey: &str, change: impl FnOnce(&str) -> Option<String>) -> Result<bool> {
    let key = Key::open(root, subkey)?;
    let (current, kind) = key.read(PATH_VALUE)?;
    let Some(updated) = change(&current) else {
        return Ok(false);
    };
    key.write(PATH_VALUE, &updated, kind)?;
    Ok(true)
}

struct Key(HKEY);

impl Key {
    fn open(root: HKEY, subkey: &str) -> Result<Self> {
        let mut key: HKEY = std::ptr::null_mut();
        let status = unsafe {
            RegOpenKeyExW(
                root,
                wide(subkey).as_ptr(),
                0,
                KEY_QUERY_VALUE | KEY_SET_VALUE,
                &mut key,
            )
        };
        if status != ERROR_SUCCESS {
            bail!(
                "open the registry key {subkey}: {}",
                std::io::Error::from_raw_os_error(status as i32)
            );
        }
        Ok(Self(key))
    }

    fn read(&self, name: &str) -> Result<(String, REG_VALUE_TYPE)> {
        let name = wide(name);
        let mut kind: REG_VALUE_TYPE = 0;
        let mut size = 0u32;
        let query = |data: *mut u8, kind: &mut REG_VALUE_TYPE, size: &mut u32| unsafe {
            RegQueryValueExW(self.0, name.as_ptr(), std::ptr::null(), kind, data, size)
        };
        let status = query(std::ptr::null_mut(), &mut kind, &mut size);
        if status == ERROR_FILE_NOT_FOUND {
            return Ok((String::new(), REG_EXPAND_SZ));
        }
        if status != ERROR_SUCCESS {
            bail!(
                "read the PATH value: {}",
                std::io::Error::from_raw_os_error(status as i32)
            );
        }
        if kind != REG_SZ && kind != REG_EXPAND_SZ {
            bail!("the PATH value is not a string (registry type {kind})");
        }
        // The value can grow between the two calls; one extra unit of slack
        // also guarantees a terminator.
        let mut buffer = vec![0u16; size as usize / 2 + 1];
        let mut size = (buffer.len() * 2) as u32;
        let status = query(buffer.as_mut_ptr().cast(), &mut kind, &mut size);
        if status != ERROR_SUCCESS {
            bail!(
                "read the PATH value: {}",
                std::io::Error::from_raw_os_error(status as i32)
            );
        }
        buffer.truncate(size as usize / 2);
        while buffer.last() == Some(&0) {
            buffer.pop();
        }
        match String::from_utf16(&buffer) {
            Ok(value) => Ok((value, kind)),
            // Rewriting it lossily would corrupt the other entries.
            Err(_) => bail!("the PATH value is not valid Unicode; leaving it unchanged"),
        }
    }

    fn write(&self, name: &str, value: &str, kind: REG_VALUE_TYPE) -> Result<()> {
        let data = wide(value);
        let status = unsafe {
            RegSetValueExW(
                self.0,
                wide(name).as_ptr(),
                0,
                kind,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            )
        };
        if status != ERROR_SUCCESS {
            bail!(
                "write the PATH value: {}",
                std::io::Error::from_raw_os_error(status as i32)
            );
        }
        Ok(())
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

/// Tell running programs (Explorer in particular) that the environment
/// changed, so terminals opened from now on see the new `PATH`. Terminals
/// that are already open keep their old one.
fn announce_environment_change() {
    let area = wide("Environment");
    let mut result = 0usize;
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            area.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            2_000,
            &mut result,
        );
    }
}

#[cfg(test)]
mod tests;
