use super::*;

/// On by default: with no file, a file without the setting, or one
/// that says so; off only when the file says so (issue #95).
#[test]
fn journals_are_created_unless_the_file_turns_it_off() {
    let temp = crate::windows::test_support::TempDir::new();
    let dir = &temp.0;
    let create = || configured_settings(dir, false).unwrap().create_journals;
    assert!(create(), "no config.json");
    for (text, expected) in [
        (r#"{}"#, true),
        (r#"{"exclusions": ["C:\\Temp"]}"#, true),
        (r#"{"create_journals": true}"#, true),
        (r#"{"create_journals": false}"#, false),
    ] {
        std::fs::write(dir.join("config.json"), text).unwrap();
        assert_eq!(create(), expected, "{text}");
    }
    std::fs::write(dir.join("config.json"), r#"{"create_journals": "no"}"#).unwrap();
    assert!(configured_settings(dir, false).is_err());
}

#[test]
fn relative_configured_paths_become_absolute() {
    let resolved = absolute(PathBuf::from("data"));
    assert!(resolved.is_absolute());
    assert_eq!(resolved, std::env::current_dir().unwrap().join("data"));
}
