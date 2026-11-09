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
mod tests {
    use super::*;
    use windows_sys::Win32::System::Registry::{
        RegCreateKeyExW, RegDeleteTreeW, HKEY_CURRENT_USER, KEY_ALL_ACCESS, REG_OPTION_NON_VOLATILE,
    };

    const DIR: &str = r"C:\Program Files\Compass";

    #[test]
    fn an_entry_is_added_once_and_removed_without_touching_the_rest() {
        let dir = Path::new(DIR);
        let path = r"%SystemRoot%\system32;C:\Tools;";
        let added = with_entry(path, dir).unwrap();
        assert_eq!(added, format!(r"%SystemRoot%\system32;C:\Tools;{DIR}"));
        assert_eq!(with_entry(&added, dir), None);
        assert_eq!(with_entry("", dir).unwrap(), DIR);
        // Spelled differently, it is still the same directory.
        for existing in [
            r"c:\program files\compass\",
            r#""C:\Program Files\Compass""#,
            r"C:/Program Files/Compass",
        ] {
            assert_eq!(
                with_entry(&format!("C:\\x;{existing}"), dir),
                None,
                "{existing}"
            );
        }
        assert_eq!(
            without_entry(&format!(r"C:\x;;{DIR};C:\y;c:\program files\compass\"), dir).unwrap(),
            r"C:\x;;C:\y"
        );
        assert_eq!(without_entry(r"C:\x;C:\Program Files\Compass2", dir), None);
    }

    #[test]
    fn environment_references_are_expanded_for_comparison_only() {
        std::env::set_var("COMPASS_TEST_ROOT", r"C:\Program Files");
        let dir = Path::new(DIR);
        assert_eq!(with_entry(r"%COMPASS_TEST_ROOT%\Compass", dir), None);
        assert_eq!(
            without_entry(
                r"%COMPASS_TEST_ROOT%\Compass;%UNSET_COMPASS_VARIABLE%\bin",
                dir
            )
            .unwrap(),
            r"%UNSET_COMPASS_VARIABLE%\bin"
        );
        assert_eq!(expand("100% sure"), "100% sure");
        assert_eq!(expand("%%"), "%%");
    }

    /// The registry code, against a scratch key of the current user.
    #[test]
    fn the_registry_value_keeps_its_type_and_unexpanded_entries() {
        let subkey = format!(r"Software\CompassTest-{}", std::process::id());
        let mut created: HKEY = std::ptr::null_mut();
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                wide(&subkey).as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_ALL_ACCESS,
                std::ptr::null(),
                &mut created,
                std::ptr::null_mut(),
            )
        };
        assert_eq!(status, ERROR_SUCCESS);
        unsafe { RegCloseKey(created) };
        let dir = Path::new(DIR);
        let result = std::panic::catch_unwind(|| {
            // A missing value is created.
            assert!(update(HKEY_CURRENT_USER, &subkey, |path| with_entry(path, dir)).unwrap());
            let key = Key::open(HKEY_CURRENT_USER, &subkey).unwrap();
            assert_eq!(key.read(PATH_VALUE).unwrap(), (DIR.into(), REG_EXPAND_SZ));
            key.write(PATH_VALUE, r"%SystemRoot%\system32", REG_EXPAND_SZ)
                .unwrap();
            assert!(update(HKEY_CURRENT_USER, &subkey, |path| with_entry(path, dir)).unwrap());
            assert!(!update(HKEY_CURRENT_USER, &subkey, |path| with_entry(path, dir)).unwrap());
            assert_eq!(
                key.read(PATH_VALUE).unwrap(),
                (format!(r"%SystemRoot%\system32;{DIR}"), REG_EXPAND_SZ)
            );
            assert!(update(HKEY_CURRENT_USER, &subkey, |path| without_entry(path, dir)).unwrap());
            assert_eq!(
                key.read(PATH_VALUE).unwrap(),
                (r"%SystemRoot%\system32".into(), REG_EXPAND_SZ)
            );
        });
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(&subkey).as_ptr()) };
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }
}
