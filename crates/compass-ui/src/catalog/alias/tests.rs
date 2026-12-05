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
