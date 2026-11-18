//! Shortcuts: the Start Menu's, the taskbar's and Quick Launch's, and the
//! desktops'. The Shell's app list merges shortcuts with the same target
//! and does not say where they are, so they are read here. A shortcut whose
//! target and arguments are an app's, or that records the app's AUMID, is
//! a verified duplicate of that app's row.

/// Shortcuts read at most.
#[cfg(windows)]
const MAX_SHORTCUTS: usize = 5000;

/// A shortcut and what it starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shortcut {
    pub path: String,
    /// With `%VARIABLE%`s expanded.
    pub target: String,
    pub arguments: String,
    /// `System.AppUserModel.ID`, which applications such as Chrome record
    /// in their shortcuts: the app it starts, whatever its arguments.
    pub aumid: Option<String>,
}

/// A folder of shortcuts and how many folder levels below it are read.
#[cfg(windows)]
pub struct Root {
    pub folder: std::path::PathBuf,
    pub depth: usize,
}

/// `text` with each `%NAME%` that `lookup` knows replaced (names compared
/// as Windows does, without regard to case: `lookup` decides). Unknown
/// names and a lone `%` stay as they are.
pub fn expand_variables(text: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 => {
                let name = &after[..end];
                match lookup(name) {
                    Some(value) => {
                        out.push_str(&value);
                        rest = &after[end + 1..];
                    }
                    None => {
                        out.push('%');
                        rest = after;
                    }
                }
            }
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// The app list the Shell would show if `shortcuts` were the whole Start
/// menu: each shortcut to a program is a desktop app, named after the
/// shortcut, with the program and arguments it starts, and launched by the
/// program's path (`shell:AppsFolder\C:\...\app.exe`). For the fixture
/// catalog of the window scripts (`discover::FIXTURE_VARIABLE`); unlike the
/// Shell it does not merge shortcuts with the same target.
pub fn as_apps(shortcuts: &[Shortcut]) -> Vec<super::ShellApp> {
    shortcuts
        .iter()
        .filter(|shortcut| !shortcut.target.is_empty())
        .map(|shortcut| {
            let file = shortcut.path.rsplit(['\\', '/']).next().unwrap_or_default();
            let name = match file.len().checked_sub(4) {
                Some(end)
                    if file.is_char_boundary(end) && file[end..].eq_ignore_ascii_case(".lnk") =>
                {
                    &file[..end]
                }
                _ => file,
            };
            super::ShellApp {
                name: name.to_string(),
                parsing_name: shortcut.target.clone(),
                aumid: shortcut.aumid.clone(),
                target: Some(shortcut.target.clone()),
                arguments: shortcut.arguments.clone(),
                install_path: None,
            }
        })
        .collect()
}

/// Every shortcut under `roots`, read without resolving it (no search for
/// a moved target, no network). The calling thread must be in a COM
/// apartment. A shortcut that cannot be read is noted and skipped.
#[cfg(windows)]
pub fn read_all(roots: &[Root], problems: &mut Vec<String>) -> Vec<Shortcut> {
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

    let mut paths = Vec::new();
    for root in roots {
        collect(&root.folder, root.depth, &mut paths);
    }
    let mut found = Vec::new();
    for path in paths {
        // A fresh object for each shortcut: a reused one kept the previous
        // shortcut's properties (its AUMID) when the next had none.
        // SAFETY: plain COM creation on a thread in an apartment.
        let link: IShellLinkW =
            match unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) } {
                Ok(link) => link,
                Err(error) => {
                    problems.push(format!("shortcuts: {error}"));
                    return found;
                }
            };
        match read(&link, &path) {
            Ok(Some(shortcut)) => found.push(shortcut),
            // A shortcut to something that is not a file (a shell item).
            Ok(None) => {}
            Err(error) => problems.push(format!("shortcut {}: {error}", path.display())),
        }
    }
    found
}

/// The `.lnk` files in `folder` and `levels` levels below it, without
/// following links to folders.
#[cfg(windows)]
fn collect(folder: &std::path::Path, levels: usize, paths: &mut Vec<std::path::PathBuf>) {
    if paths.len() >= MAX_SHORTCUTS {
        return;
    }
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            if levels > 0 {
                collect(&path, levels - 1, paths);
            }
        } else if kind.is_file()
            && path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("lnk"))
            && paths.len() < MAX_SHORTCUTS
        {
            paths.push(path);
        }
    }
}

/// One shortcut's target and arguments, through `link` (reused).
#[cfg(windows)]
fn read(
    link: &windows::Win32::UI::Shell::IShellLinkW,
    path: &std::path::Path,
) -> Result<Option<Shortcut>, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::{Interface, PCWSTR};
    use windows::Win32::System::Com::{IPersistFile, STGM_READ};
    use windows::Win32::UI::Shell::SLGP_RAWPATH;

    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let file: IPersistFile = link.cast().map_err(|error| error.to_string())?;
    // SAFETY: `name` is NUL-terminated and outlives the call; loading only
    // reads the shortcut file.
    unsafe { file.Load(PCWSTR(name.as_ptr()), STGM_READ) }.map_err(|error| error.to_string())?;
    let mut target = vec![0u16; 32768];
    // SAFETY: the buffer and its length are given together; no find data.
    unsafe { link.GetPath(&mut target, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32) }
        .map_err(|error| error.to_string())?;
    let target = from_wide(&target);
    if target.is_empty() {
        return Ok(None);
    }
    let mut arguments = vec![0u16; 32768];
    // SAFETY: as above.
    unsafe { link.GetArguments(&mut arguments) }.map_err(|error| error.to_string())?;
    Ok(Some(Shortcut {
        path: path.to_string_lossy().into_owned(),
        target: expand_variables(&target, |name| std::env::var(name).ok()),
        arguments: from_wide(&arguments).trim().to_owned(),
        aumid: aumid(link),
    }))
}

/// The AUMID a loaded shortcut records, if any.
#[cfg(windows)]
fn aumid(link: &windows::Win32::UI::Shell::IShellLinkW) -> Option<String> {
    use windows::core::Interface;
    use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
    use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;

    let store: IPropertyStore = link.cast().ok()?;
    // SAFETY: COM calls on a loaded shortcut; the string is freed below and
    // the value clears itself on drop.
    unsafe {
        let value = store.GetValue(&PKEY_AppUserModel_ID).ok()?;
        let text = PropVariantToStringAlloc(&value).ok()?;
        let copy = text.to_string().ok();
        CoTaskMemFree(Some(text.0 as *const _));
        copy.filter(|aumid| !aumid.is_empty())
    }
}

/// The text before the first NUL.
#[cfg(windows)]
fn from_wide(units: &[u16]) -> String {
    let end = units
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(name: &str) -> Option<String> {
        match name.to_ascii_lowercase().as_str() {
            "programfiles" => Some("C:\\Program Files".into()),
            "localappdata" => Some("C:\\Users\\A\\AppData\\Local".into()),
            _ => None,
        }
    }

    #[test]
    fn expands_known_variables_without_regard_to_case() {
        assert_eq!(
            expand_variables("%ProgramFiles%\\App\\app.exe", lookup),
            "C:\\Program Files\\App\\app.exe"
        );
        assert_eq!(
            expand_variables("%LOCALAPPDATA%\\x\\%programfiles%", lookup),
            "C:\\Users\\A\\AppData\\Local\\x\\C:\\Program Files"
        );
    }

    #[test]
    fn leaves_unknown_names_and_lone_percents() {
        assert_eq!(expand_variables("%NOPE%\\a.exe", lookup), "%NOPE%\\a.exe");
        assert_eq!(expand_variables("100% done", lookup), "100% done");
        assert_eq!(expand_variables("%%", lookup), "%%");
        assert_eq!(expand_variables("a%", lookup), "a%");
        assert_eq!(
            expand_variables("%x%programfiles%", lookup),
            "%xC:\\Program Files"
        );
        assert_eq!(expand_variables("plain", lookup), "plain");
    }
}
