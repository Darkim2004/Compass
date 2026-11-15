//! Execution aliases: the `*.exe` stubs under
//! `%LOCALAPPDATA%\Microsoft\WindowsApps` (and its per-package folders) that
//! start a packaged app. Each is a reparse point
//! (`IO_REPARSE_TAG_APPEXECLINK`) whose data names the app's package family
//! and AUMID, so an alias is tied to its app by that data, never by name.

/// `IO_REPARSE_TAG_APPEXECLINK` (checked against the SDK's in a test).
pub const APP_EXEC_LINK_TAG: u32 = 0x8000_001B;
/// The version of the data the parser understands.
const VERSION: u32 = 3;

/// An alias and what it starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alias {
    pub path: String,
    pub package_family: String,
    pub aumid: String,
    /// The executable it starts, inside the package.
    pub target: String,
}

/// The package family, AUMID and target of an `FSCTL_GET_REPARSE_POINT`
/// answer, or `None` if it is not a version-3 app execution link.
///
/// Layout: the tag (u32), the data length (u16), a reserved u16, then the
/// data: the version (u32) and NUL-terminated UTF-16 strings, the package
/// family, the AUMID, the target and (version 3) the application type.
pub fn parse(buffer: &[u8]) -> Option<(String, String, String)> {
    let u32_at = |at: usize| -> Option<u32> {
        Some(u32::from_le_bytes(buffer.get(at..at + 4)?.try_into().ok()?))
    };
    if u32_at(0)? != APP_EXEC_LINK_TAG {
        return None;
    }
    let length = usize::from(u16::from_le_bytes(buffer.get(4..6)?.try_into().ok()?));
    let data = buffer.get(8..8 + length)?;
    if u32::from_le_bytes(data.get(..4)?.try_into().ok()?) != VERSION {
        return None;
    }
    let units: Vec<u16> = data[4..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    let mut strings = units.split(|unit| *unit == 0);
    let mut next = || -> Option<String> {
        let text = String::from_utf16(strings.next()?).ok()?;
        (!text.is_empty()).then_some(text)
    };
    let package_family = next()?;
    let aumid = next()?;
    let target = next()?;
    Some((package_family, aumid, target))
}

/// Every alias in `folder` and its immediate subfolders. An alias that
/// cannot be read is noted in `problems` and skipped.
#[cfg(windows)]
pub fn read_all(folder: &std::path::Path, problems: &mut Vec<String>) -> Vec<Alias> {
    let mut found = Vec::new();
    let mut folders = vec![folder.to_path_buf()];
    let Ok(entries) = std::fs::read_dir(folder) else {
        // No aliases folder: no packaged apps with aliases.
        return found;
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            folders.push(entry.path());
        }
    }
    for folder in folders {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_exe = path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"));
            if !is_exe || entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            match read(&path) {
                Ok(Some((package_family, aumid, target))) => found.push(Alias {
                    path: path.to_string_lossy().into_owned(),
                    package_family,
                    aumid,
                    target,
                }),
                // Another kind of file or reparse point: not an alias.
                Ok(None) => {}
                Err(error) => problems.push(format!("alias {}: {error}", path.display())),
            }
        }
    }
    found
}

/// The reparse data of `path`, parsed.
#[cfg(windows)]
fn read(path: &std::path::Path) -> Result<Option<(String, String, String)>, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, GENERIC_ACCESS_RIGHTS};
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        MAXIMUM_REPARSE_DATA_BUFFER_SIZE, OPEN_EXISTING,
    };
    use windows::Win32::System::Ioctl::FSCTL_GET_REPARSE_POINT;
    use windows::Win32::System::IO::DeviceIoControl;

    let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `name` is NUL-terminated and outlives the call. Opening the
    // reparse point itself: nothing is started or followed.
    let handle = unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
            GENERIC_ACCESS_RIGHTS(FILE_READ_ATTRIBUTES.0).0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .map_err(|error| error.to_string())?;
    let mut buffer = vec![0u8; MAXIMUM_REPARSE_DATA_BUFFER_SIZE as usize];
    let mut returned = 0u32;
    // SAFETY: a valid handle, an output buffer of the length given, and a
    // counter that outlive the synchronous call.
    let result = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_GET_REPARSE_POINT,
            None,
            0,
            Some(buffer.as_mut_ptr().cast()),
            buffer.len() as u32,
            Some(&mut returned),
            None,
        )
    };
    // SAFETY: the handle is ours and closed once.
    let _ = unsafe { CloseHandle(handle) };
    match result {
        Ok(()) => {
            buffer.truncate(returned as usize);
            Ok(parse(&buffer))
        }
        // ERROR_NOT_A_REPARSE_POINT: a plain executable.
        Err(error)
            if error.code()
                == windows::Win32::Foundation::ERROR_NOT_A_REPARSE_POINT.to_hresult() =>
        {
            Ok(None)
        }
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reparse buffer as `FSCTL_GET_REPARSE_POINT` returns it.
    fn buffer(tag: u32, version: u32, strings: &[&str]) -> Vec<u8> {
        let mut data = version.to_le_bytes().to_vec();
        for text in strings {
            for unit in text.encode_utf16().chain([0]) {
                data.extend_from_slice(&unit.to_le_bytes());
            }
        }
        let mut out = tag.to_le_bytes().to_vec();
        out.extend_from_slice(&(data.len() as u16).to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        out.extend(data);
        out
    }

    const NOTEPAD: [&str; 4] = [
        "Microsoft.WindowsNotepad_8wekyb3d8bbwe",
        "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App",
        "C:\\Program Files\\WindowsApps\\Microsoft.WindowsNotepad_11.2609.11.0_x64__8wekyb3d8bbwe\\Notepad\\Notepad.exe",
        "0",
    ];

    #[test]
    fn reads_a_version_3_link() {
        assert_eq!(
            parse(&buffer(APP_EXEC_LINK_TAG, 3, &NOTEPAD)),
            Some((NOTEPAD[0].into(), NOTEPAD[1].into(), NOTEPAD[2].into()))
        );
    }

    #[test]
    fn refuses_other_tags_versions_and_truncated_data() {
        assert_eq!(parse(&buffer(0xA000_000C, 3, &NOTEPAD)), None);
        assert_eq!(parse(&buffer(APP_EXEC_LINK_TAG, 2, &NOTEPAD)), None);
        let whole = buffer(APP_EXEC_LINK_TAG, 3, &NOTEPAD);
        for cut in [0, 3, 7, 11, whole.len() / 2] {
            assert_eq!(parse(&whole[..cut]), None, "cut at {cut}");
        }
        assert_eq!(
            parse(&buffer(APP_EXEC_LINK_TAG, 3, &["family", "", "target"])),
            None
        );
        assert_eq!(
            parse(&buffer(APP_EXEC_LINK_TAG, 3, &["family", "aumid"])),
            None
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_tag_matches_the_windows_sdk() {
        assert_eq!(
            APP_EXEC_LINK_TAG,
            windows::Win32::System::SystemServices::IO_REPARSE_TAG_APPEXECLINK
        );
    }
}
