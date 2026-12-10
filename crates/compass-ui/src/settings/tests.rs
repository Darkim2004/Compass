use super::*;

#[test]
#[cfg(windows)]
fn only_a_copy_under_an_install_directory_is_installed() {
    let installed_in = [
        PathBuf::from(r"C:\Program Files"),
        PathBuf::from(r"C:\Users\a\AppData\Local\Programs"),
    ];
    let installed = |path: &str| is_installed(Path::new(path), &installed_in);
    assert!(installed(r"C:\Program Files\Compass\compass-ui.exe"));
    assert!(installed(r"c:\program files\Compass\compass-ui.exe"));
    assert!(installed(
        r"C:\Users\a\AppData\Local\Programs\Compass\compass-ui.exe"
    ));
    assert!(!installed(r"C:\work\compass\target\release\compass-ui.exe"));
    assert!(!installed(r"C:\Program Files (x86)\Compass\compass-ui.exe"));
    assert!(!is_installed(Path::new(r"C:\x.exe"), &[]));
}

#[test]
fn missing_fields_take_their_defaults() {
    let (settings, problem) = parse(r#"{ "theme": "dark" }"#).unwrap();
    assert_eq!(problem, None);
    assert_eq!(
        settings,
        Settings {
            theme: Theme::Dark,
            ..Settings::default()
        }
    );
    assert_eq!(parse("{}").unwrap(), (Settings::default(), None));
    let (settings, problem) = parse(r#"{ "fuzzy": false }"#).unwrap();
    assert_eq!((settings.fuzzy, problem), (false, None));
    assert!(Settings::default().fuzzy);
    let (settings, problem) = parse(r#"{ "history": false }"#).unwrap();
    assert_eq!((settings.history, problem), (false, None));
    assert!(Settings::default().history);
    let (settings, problem) = parse(r#"{ "history": "no" }"#).unwrap();
    assert!(settings.history);
    assert!(problem.unwrap().contains("history"));
    let (settings, problem) = parse(r#"{ "updates": false }"#).unwrap();
    assert_eq!((settings.updates, problem), (false, None));
    assert!(Settings::default().updates);
}

#[test]
fn an_invalid_field_is_reported_and_the_others_are_kept() {
    let (settings, problem) =
        parse(r#"{ "theme": "purple", "limit": 0, "hotkey": "Ctrl+K", "colour": 1 }"#).unwrap();
    assert_eq!(settings.theme, Theme::System);
    assert_eq!(settings.limit, 50);
    assert_eq!(settings.hotkey, "Ctrl+K");
    let problem = problem.unwrap();
    for name in ["theme", "limit", "colour"] {
        assert!(problem.contains(name), "{problem}");
    }
    assert!(parse("[1]").is_err());
    assert!(parse("not json").is_err());
}

#[test]
fn a_limit_above_the_maximum_is_capped_and_reported() {
    let (settings, problem) = parse(r#"{ "limit": 5000, "theme": "light" }"#).unwrap();
    assert_eq!(settings.limit, MAX_LIMIT);
    assert_eq!(settings.theme, Theme::Light);
    let problem = problem.unwrap();
    assert!(
        problem.contains("limit: at most 200; using 200"),
        "{problem}"
    );
    let (settings, problem) = parse(r#"{ "limit": 200 }"#).unwrap();
    assert_eq!((settings.limit, problem), (200, None));
}

#[test]
fn a_missing_file_is_created_with_the_defaults() {
    let directory =
        std::env::temp_dir().join(format!("compass-ui-settings-{}", std::process::id()));
    let file = path(&directory);
    let _ = std::fs::remove_dir_all(&directory);
    assert_eq!(load(&file), (Settings::default(), None));
    assert!(file.exists());
    assert_eq!(load(&file), (Settings::default(), None));
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn a_write_that_fails_leaves_the_previous_file_whole() {
    let directory =
        std::env::temp_dir().join(format!("compass-ui-settings-write-{}", std::process::id()));
    let file = path(&directory);
    let _ = std::fs::remove_dir_all(&directory);
    let first = Settings {
        limit: 7,
        ..Settings::default()
    };
    write(&file, &first).unwrap();
    let second = Settings {
        limit: 9,
        ..Settings::default()
    };
    write(&file, &second).unwrap();
    assert_eq!(
        load(&file),
        (second.clone(), None),
        "a write replaces the file"
    );

    let temporary = file.with_extension("json.tmp");
    std::fs::create_dir(&temporary).unwrap();
    assert!(write(&file, &first).is_err());
    assert_eq!(
        load(&file),
        (second, None),
        "the failed write left it as it was"
    );
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn hotkeys_are_normalized_and_fallbacks_follow_without_repeats() {
    assert_eq!(hotkey_for_parser("Win + Alt + Space"), "Super+Alt+Space");
    assert_eq!(
        hotkey_candidates("Alt+Space"),
        ["Alt+Space", "Win+Alt+Space", "Ctrl+Alt+Space"]
    );
    assert_eq!(
        hotkey_candidates("super+alt+space"),
        ["super+alt+space", "Ctrl+Alt+Space"]
    );
}
