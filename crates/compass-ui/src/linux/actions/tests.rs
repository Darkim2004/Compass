use super::*;

#[test]
fn only_a_full_path_that_is_there_is_acted_on() {
    let refused = |path: &str| existing(path, "Cannot").unwrap_err().to_string();
    assert_eq!(refused("etc"), "Cannot: it is not a full path.");
    assert_eq!(
        refused("/etc\0"),
        "Cannot: the path contains a NUL character."
    );
    assert_eq!(refused("/no/such/file"), "Cannot: it no longer exists.");
    assert_eq!(existing("/etc", "Cannot").unwrap(), Path::new("/etc"));
}

#[test]
fn a_name_that_is_not_text_is_not_copied() {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::OsStr::from_bytes(b"/tmp/\xff");
    let error = copy_text(&native::text(name)).unwrap_err().to_string();
    assert!(error.contains("not valid text"), "{error}");
}
