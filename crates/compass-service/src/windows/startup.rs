//! The launcher's start-at-login entry: one value in a user's
//! `Software\Microsoft\Windows\CurrentVersion\Run`.
//!
//! The launcher writes it for its own user only, never under `HKLM`, so
//! there is no machine-wide autostart and each user keeps their own choice.
//! The value is named after the launcher's identifier, so another program's
//! entry is never taken for it, and its command quotes the executable's
//! path. Switching the entry off in Task Manager or Settings > Apps > Startup
//! writes `StartupApproved\Run`, which enabling leaves alone: the user's
//! choice there wins over the settings file.
//!
//! When the programs are removed, the entry is removed from every user hive
//! Windows has loaded (signed-in users) where it starts the executable being
//! removed. Profiles that are not loaded are never opened.

use super::scope::path_eq;
use super::wide;
use anyhow::{bail, Result};
use std::path::Path;
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, HKEY_USERS, KEY_ENUMERATE_SUB_KEYS, KEY_SET_VALUE,
    REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
};

/// The launcher's identifier (`identifier` in its `tauri.conf.json`), also
/// its AppUserModelID and the name of its WebView2 data folder.
pub const LAUNCHER_ID: &str = "dev.compass.launcher";
/// Name of the entry's value: the launcher's identifier.
pub const VALUE_NAME: &str = LAUNCHER_ID;
/// Argument the entry passes, so the launcher starts hidden in the tray.
pub const HIDDEN_ARGUMENT: &str = "--hidden";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVED_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
/// The launcher's executable, in the install directory.
pub const LAUNCHER_EXECUTABLE: &str = "compass-ui.exe";

/// The entry's command for `exe`.
fn command(exe: &Path) -> String {
    format!("\"{}\" {HIDDEN_ARGUMENT}", exe.display())
}

/// The executable an entry's command starts: the quoted first token, or the
/// whole command without a trailing `--hidden` when it is not quoted.
fn target(command: &str) -> &str {
    let command = command.trim();
    match command.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or(rest),
        None => command
            .strip_suffix(HIDDEN_ARGUMENT)
            .map_or(command, str::trim_end),
    }
}

/// Make the current user's entry start `exe` when `enabled`, or remove it
/// (and Task Manager's record of it) when not. Returns whether anything
/// changed.
pub fn sync_current_user(exe: &Path, enabled: bool) -> Result<bool> {
    sync(HKEY_CURRENT_USER, "", exe, enabled)
}

/// What `remove_for_loaded_users` did.
#[derive(Debug, Default)]
pub struct Removal {
    /// Hives the entry was removed from.
    pub removed: usize,
    /// Hives that could not be read or changed, each with the reason.
    pub failures: Vec<String>,
}

/// Remove the entry from every user hive Windows has loaded (signed-in
/// users, and accounts whose profile a service holds) where it starts `exe`.
/// An entry that starts anything else is kept.
pub fn remove_for_loaded_users(exe: &Path) -> Result<Removal> {
    remove_under(HKEY_USERS, "", exe)
}

/// `sync` on the user hive at `root\base` (the current user: `HKCU`, "").
fn sync(root: HKEY, base: &str, exe: &Path, enabled: bool) -> Result<bool> {
    let run = join(base, RUN_KEY);
    let current = read_string(root, &run, VALUE_NAME)?;
    if enabled {
        let wanted = command(exe);
        if current.as_deref() == Some(wanted.as_str()) {
            return Ok(false);
        }
        write_string(root, &run, VALUE_NAME, &wanted)?;
        return Ok(true);
    }
    let removed = delete_value(root, &run, VALUE_NAME)?;
    let forgotten = delete_value(root, &join(base, APPROVED_KEY), VALUE_NAME)?;
    Ok(removed || forgotten)
}

/// `remove_for_loaded_users` over the hives that are subkeys of
/// `root\base` (`HKEY_USERS` in use; a scratch key in the tests).
fn remove_under(root: HKEY, base: &str, exe: &Path) -> Result<Removal> {
    let mut removal = Removal::default();
    for hive in subkeys(root, base)? {
        // `<SID>_Classes` is the user's class registration, not a profile.
        if hive.ends_with("_Classes") {
            continue;
        }
        let user = join(base, &hive);
        let run = join(&user, RUN_KEY);
        let result = read_string(root, &run, VALUE_NAME).and_then(|current| match current {
            Some(command) if path_eq(Path::new(target(&command)), exe) => {
                delete_value(root, &run, VALUE_NAME)?;
                delete_value(root, &join(&user, APPROVED_KEY), VALUE_NAME)?;
                Ok(true)
            }
            _ => Ok(false),
        });
        match result {
            Ok(true) => removal.removed += 1,
            Ok(false) => {}
            Err(error) => removal.failures.push(format!("{hive}: {error:#}")),
        }
    }
    Ok(removal)
}

fn join(base: &str, key: &str) -> String {
    if base.is_empty() {
        key.to_owned()
    } else {
        format!(r"{base}\{key}")
    }
}

fn os_error(status: u32) -> std::io::Error {
    std::io::Error::from_raw_os_error(status as i32)
}

/// The string value `name` of `root\key`, or `None` when the key or the
/// value is missing.
pub(super) fn read_string(root: HKEY, key: &str, name: &str) -> Result<Option<String>> {
    let (key_wide, name_wide) = (wide(key), wide(name));
    let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ;
    let mut size = 0u32;
    let query = |data: *mut core::ffi::c_void, size: &mut u32| unsafe {
        RegGetValueW(
            root,
            key_wide.as_ptr(),
            name_wide.as_ptr(),
            flags,
            std::ptr::null_mut(),
            data,
            size,
        )
    };
    let status = query(std::ptr::null_mut(), &mut size);
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if status != ERROR_SUCCESS {
        bail!("read {key}\\{name}: {}", os_error(status));
    }
    // The value can grow between the two calls; one extra unit of slack.
    let mut buffer = vec![0u16; size as usize / 2 + 1];
    let mut size = (buffer.len() * 2) as u32;
    let status = query(buffer.as_mut_ptr().cast(), &mut size);
    if status == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if status != ERROR_SUCCESS {
        bail!("read {key}\\{name}: {}", os_error(status));
    }
    buffer.truncate(size as usize / 2);
    while buffer.last() == Some(&0) {
        buffer.pop();
    }
    Ok(Some(String::from_utf16_lossy(&buffer)))
}

/// Set the string value `name` of `root\key`, creating the key if needed.
fn write_string(root: HKEY, key: &str, name: &str, value: &str) -> Result<()> {
    let mut opened: HKEY = std::ptr::null_mut();
    let status = unsafe {
        RegCreateKeyExW(
            root,
            wide(key).as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut opened,
            std::ptr::null_mut(),
        )
    };
    if status != ERROR_SUCCESS {
        bail!("open {key}: {}", os_error(status));
    }
    let data = wide(value);
    let status = unsafe {
        RegSetValueExW(
            opened,
            wide(name).as_ptr(),
            0,
            REG_SZ,
            data.as_ptr().cast(),
            (data.len() * 2) as u32,
        )
    };
    unsafe { RegCloseKey(opened) };
    if status != ERROR_SUCCESS {
        bail!("write {key}\\{name}: {}", os_error(status));
    }
    Ok(())
}

/// Delete the value `name` of `root\key`. Returns whether it existed.
fn delete_value(root: HKEY, key: &str, name: &str) -> Result<bool> {
    let status = unsafe { RegDeleteKeyValueW(root, wide(key).as_ptr(), wide(name).as_ptr()) };
    match status {
        ERROR_SUCCESS => Ok(true),
        ERROR_FILE_NOT_FOUND => Ok(false),
        _ => bail!("delete {key}\\{name}: {}", os_error(status)),
    }
}

/// The names of the subkeys of `root\key` (`root` itself when `key` is "").
fn subkeys(root: HKEY, key: &str) -> Result<Vec<String>> {
    let mut opened: HKEY = std::ptr::null_mut();
    let status = unsafe {
        RegOpenKeyExW(
            root,
            wide(key).as_ptr(),
            0,
            KEY_ENUMERATE_SUB_KEYS,
            &mut opened,
        )
    };
    if status != ERROR_SUCCESS {
        bail!("open {key}: {}", os_error(status));
    }
    let mut names = Vec::new();
    // A registry key name is at most 255 characters.
    let mut buffer = [0u16; 256];
    let mut index = 0;
    let result = loop {
        let mut length = buffer.len() as u32;
        let status = unsafe {
            RegEnumKeyExW(
                opened,
                index,
                buffer.as_mut_ptr(),
                &mut length,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        match status {
            ERROR_SUCCESS => names.push(String::from_utf16_lossy(&buffer[..length as usize])),
            ERROR_NO_MORE_ITEMS => break Ok(names),
            _ => break Err(anyhow::anyhow!("list {key}: {}", os_error(status))),
        }
        index += 1;
    };
    unsafe { RegCloseKey(opened) };
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Registry::RegDeleteTreeW;

    const EXE: &str = r"C:\Program Files\Compass\compass-ui.exe";

    /// Run `test` with a scratch key of the current user, deleted after; each
    /// test names its own, since tests run in parallel.
    fn with_scratch_key(name: &str, test: impl FnOnce(&str) + std::panic::UnwindSafe) {
        let scratch = format!(r"Software\CompassStartupTest-{name}-{}", std::process::id());
        let result = std::panic::catch_unwind(|| test(&scratch));
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(&scratch).as_ptr()) };
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }

    #[test]
    fn the_command_quotes_the_path_and_names_its_target() {
        let exe = Path::new(EXE);
        assert_eq!(command(exe), format!("\"{EXE}\" --hidden"));
        assert_eq!(target(&command(exe)), EXE);
        assert_eq!(target(&format!("{EXE} --hidden")), EXE);
        assert_eq!(target(EXE), EXE);
        assert_eq!(target(&format!("  \"{EXE}\"")), EXE);
    }

    #[test]
    fn enabling_writes_the_entry_once_and_disabling_removes_it() {
        with_scratch_key("sync", |user| {
            let exe = Path::new(EXE);
            let run = join(user, RUN_KEY);
            assert!(sync(HKEY_CURRENT_USER, user, exe, true).unwrap());
            assert!(!sync(HKEY_CURRENT_USER, user, exe, true).unwrap());
            assert_eq!(
                read_string(HKEY_CURRENT_USER, &run, VALUE_NAME).unwrap(),
                Some(command(exe))
            );
            // Switched off in Task Manager: enabling keeps that choice.
            let approved = join(user, APPROVED_KEY);
            write_string(HKEY_CURRENT_USER, &approved, VALUE_NAME, "off").unwrap();
            assert!(!sync(HKEY_CURRENT_USER, user, exe, true).unwrap());
            assert!(read_string(HKEY_CURRENT_USER, &approved, VALUE_NAME)
                .unwrap()
                .is_some());
            // A moved executable is followed.
            let moved = Path::new(r"C:\Users\a\AppData\Local\Programs\Compass\compass-ui.exe");
            assert!(sync(HKEY_CURRENT_USER, user, moved, true).unwrap());
            assert_eq!(
                read_string(HKEY_CURRENT_USER, &run, VALUE_NAME).unwrap(),
                Some(command(moved))
            );
            assert!(sync(HKEY_CURRENT_USER, user, moved, false).unwrap());
            assert_eq!(
                read_string(HKEY_CURRENT_USER, &run, VALUE_NAME).unwrap(),
                None
            );
            assert_eq!(
                read_string(HKEY_CURRENT_USER, &approved, VALUE_NAME).unwrap(),
                None
            );
            assert!(!sync(HKEY_CURRENT_USER, user, moved, false).unwrap());
        });
    }

    #[test]
    fn removal_takes_only_entries_that_start_the_removed_executable() {
        with_scratch_key("removal", |users| {
            let exe = Path::new(EXE);
            let other = Path::new(r"D:\Elsewhere\compass-ui.exe");
            let ours = join(users, "S-1-5-21-1");
            let spelled = join(users, "S-1-5-21-2");
            let theirs = join(users, "S-1-5-21-3");
            let classes = join(users, "S-1-5-21-1_Classes");
            sync(HKEY_CURRENT_USER, &ours, exe, true).unwrap();
            write_string(
                HKEY_CURRENT_USER,
                &join(&ours, APPROVED_KEY),
                VALUE_NAME,
                "off",
            )
            .unwrap();
            write_string(
                HKEY_CURRENT_USER,
                &join(&spelled, RUN_KEY),
                VALUE_NAME,
                r#""c:/program files/compass/COMPASS-UI.EXE" --hidden"#,
            )
            .unwrap();
            sync(HKEY_CURRENT_USER, &theirs, other, true).unwrap();
            sync(HKEY_CURRENT_USER, &classes, exe, true).unwrap();
            // Another program's value in the same key stays.
            write_string(
                HKEY_CURRENT_USER,
                &join(&ours, RUN_KEY),
                "Compass",
                "other.exe",
            )
            .unwrap();

            let removal = remove_under(HKEY_CURRENT_USER, users, exe).unwrap();
            assert_eq!(removal.removed, 2, "{:?}", removal.failures);
            assert!(removal.failures.is_empty());
            let value = |user: &str, key: &str, name: &str| {
                read_string(HKEY_CURRENT_USER, &join(user, key), name).unwrap()
            };
            assert_eq!(value(&ours, RUN_KEY, VALUE_NAME), None);
            assert_eq!(value(&ours, APPROVED_KEY, VALUE_NAME), None);
            assert_eq!(
                value(&ours, RUN_KEY, "Compass").as_deref(),
                Some("other.exe")
            );
            assert_eq!(value(&spelled, RUN_KEY, VALUE_NAME), None);
            assert_eq!(value(&theirs, RUN_KEY, VALUE_NAME), Some(command(other)));
            assert_eq!(value(&classes, RUN_KEY, VALUE_NAME), Some(command(exe)));
        });
    }
}
