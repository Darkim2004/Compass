//! Start Menu shortcuts. The Shell's app list merges shortcuts with the
//! same target and does not say where they are, so they are read here: a
//! shortcut whose target and arguments are an app's is a verified duplicate
//! of that app's row.

/// Shortcuts read at most, and folder levels walked at most, per root.
#[cfg(windows)]
const MAX_SHORTCUTS: usize = 5000;
#[cfg(windows)]
const MAX_DEPTH: usize = 12;

/// A shortcut and what it starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub path: String,
    /// With `%VARIABLE%`s expanded.
    pub target: String,
    pub arguments: String,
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

/// Every shortcut under `roots`, read without resolving it (no search for
/// a moved target, no network). The calling thread must be in a COM
/// apartment. A shortcut that cannot be read is noted and skipped.
#[cfg(windows)]
pub fn read_all(roots: &[std::path::PathBuf], problems: &mut Vec<String>) -> Vec<Shortcut> {
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

    let mut paths = Vec::new();
    for root in roots {
        collect(root, 0, &mut paths);
    }
    if paths.is_empty() {
        return Vec::new();
    }
    // SAFETY: plain COM creation on a thread in an apartment.
    let link: IShellLinkW =
        match unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) } {
            Ok(link) => link,
            Err(error) => {
                problems.push(format!("shortcuts: {error}"));
                return Vec::new();
            }
        };
    let mut found = Vec::new();
    for path in paths {
        match read(&link, &path) {
            Ok(Some(shortcut)) => found.push(shortcut),
            // A shortcut to something that is not a file (a shell item).
            Ok(None) => {}
            Err(error) => problems.push(format!("shortcut {}: {error}", path.display())),
        }
    }
    found
}

/// The `.lnk` files under `folder`, without following links to folders.
#[cfg(windows)]
fn collect(folder: &std::path::Path, depth: usize, paths: &mut Vec<std::path::PathBuf>) {
    if depth > MAX_DEPTH || paths.len() >= MAX_SHORTCUTS {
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
            collect(&path, depth + 1, paths);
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
    }))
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
