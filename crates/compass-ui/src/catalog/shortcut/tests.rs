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
