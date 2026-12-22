use super::*;

#[test]
fn only_the_root_of_a_local_drive_has_a_name() {
    let system = std::env::var("SystemDrive").unwrap() + "\\";
    let named = drive_name(system.clone()).expect("the system drive has a name");
    assert_eq!(named.path, system);
    assert!(named.label.is_some() && named.file_system.is_some());
    for other in [
        format!("{system}Windows"),
        r"\\server\share".to_owned(),
        String::new(),
    ] {
        assert_eq!(drive_name(other.clone()), None, "{other}");
    }
}

#[test]
fn a_name_ends_at_its_null_and_an_empty_one_is_none() {
    let units = |text: &str| text.encode_utf16().collect::<Vec<_>>();
    assert_eq!(text(&units("Data\0rest")).as_deref(), Some("Data"));
    assert_eq!(text(&units("\0")), None);
    assert_eq!(text(&units("  \0")), None);
}
