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
    let (settings, problem) = parse(r#"{ "multi_word": false }"#).unwrap();
    assert_eq!((settings.multi_word, problem), (false, None));
    assert!(Settings::default().multi_word);
    let (settings, problem) = parse(r#"{ "currency": false }"#).unwrap();
    assert_eq!((settings.currency, problem), (false, None));
    assert!(Settings::default().currency);
    let (settings, problem) = parse(r#"{ "windows_settings": false }"#).unwrap();
    assert_eq!((settings.windows_settings, problem), (false, None));
    assert!(Settings::default().windows_settings);
    let (settings, problem) = parse(r#"{ "seasonal": false }"#).unwrap();
    assert_eq!((settings.seasonal, problem), (false, None));
    assert!(Settings::default().seasonal);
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
fn window_keys_are_written_one_way_and_a_wrong_one_keeps_the_key_in_effect() {
    let (settings, problem) =
        parse(r#"{ "open_key": "alt+o", "copy_path_key": "shift+control+x" }"#).unwrap();
    assert_eq!(problem, None);
    assert_eq!(
        (settings.open_key.as_str(), settings.copy_path_key.as_str()),
        ("Alt+O", "Ctrl+Shift+X")
    );

    let in_effect = Settings {
        open_key: "Ctrl+O".into(),
        ..Settings::default()
    };
    let (settings, problem) = parse_onto(
        r#"{ "open_key": "O", "open_folder_key": 5, "copy_path_key": "Ctrl+Alt+C" }"#,
        &in_effect,
    )
    .unwrap();
    assert_eq!(settings.open_key, "Ctrl+O");
    assert_eq!(settings.open_folder_key, "Ctrl+Enter");
    assert_eq!(settings.copy_path_key, "Ctrl+Alt+C");
    let problem = problem.unwrap();
    assert!(
        problem.contains("open_key: O types in the search box"),
        "{problem}"
    );
    assert!(problem.contains("open_folder_key"), "{problem}");
}

#[test]
fn window_keys_that_share_a_combination_all_keep_the_keys_in_effect() {
    let in_effect = Settings {
        copy_path_key: "Ctrl+Alt+C".into(),
        ..Settings::default()
    };
    let (settings, problem) = parse_onto(
        r#"{ "open_key": "Ctrl+NumpadEnter", "copy_path_key": "Ctrl+Shift+X" }"#,
        &in_effect,
    )
    .unwrap();
    assert_eq!(
        [
            settings.open_key.as_str(),
            settings.open_folder_key.as_str(),
            settings.copy_path_key.as_str()
        ],
        ["Enter", "Ctrl+Enter", "Ctrl+Alt+C"]
    );
    assert_eq!(
        problem.as_deref(),
        Some("open_key and open_folder_key are both Ctrl+Enter")
    );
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
    let field = if cfg!(windows) {
        HotkeyField::Set
    } else {
        HotkeyField::Unset
    };
    assert_eq!(load(&file), (Settings::default(), None, field));
    assert!(file.exists());
    assert_eq!(load(&file), (Settings::default(), None, field));
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn a_file_problem_is_told_at_start_in_the_words_settings_uses() {
    let directory = std::env::temp_dir().join(format!(
        "compass-ui-settings-problem-{}",
        std::process::id()
    ));
    let file = path(&directory);
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();

    std::fs::write(&file, "{\n").unwrap();
    let (settings, problem, _) = load(&file);
    assert_eq!(settings, Settings::default());
    let problem = problem.unwrap();
    assert!(matches!(problem, FileProblem::Invalid(_)), "{problem:?}");
    assert!(
        problem
            .to_string()
            .starts_with("The settings file is not valid: EOF while parsing"),
        "{problem}"
    );
    assert_eq!(problem.notice(), format!("{problem}; using the defaults"));

    std::fs::write(&file, r#"{ "limit": 0, "theme": "dark" }"#).unwrap();
    let (settings, problem, _) = load(&file);
    assert_eq!((settings.limit, settings.theme), (50, Theme::Dark));
    let problem = problem.unwrap();
    assert_eq!(
        problem,
        FileProblem::Fields("limit: must be at least 1".into())
    );
    assert_eq!(
        problem.notice(),
        "In the settings file: limit: must be at least 1"
    );
    std::fs::remove_dir_all(&directory).unwrap();

    assert_eq!(
        FileProblem::Unreadable("Access is denied. (os error 5)".into()).notice(),
        "Cannot read the settings file: Access is denied. (os error 5); using the defaults"
    );
    assert_eq!(
        FileProblem::Uncreatable("disk full".into()).notice(),
        "Cannot create the settings file: disk full"
    );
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
    write(&file, &first, HotkeyField::Set).unwrap();
    let second = Settings {
        limit: 9,
        ..Settings::default()
    };
    write(&file, &second, HotkeyField::Set).unwrap();
    assert_eq!(
        load(&file),
        (second.clone(), None, HotkeyField::Set),
        "a write replaces the file"
    );

    let temporary = file.with_extension("json.tmp");
    std::fs::create_dir(&temporary).unwrap();
    assert!(write(&file, &first, HotkeyField::Set).is_err());
    assert_eq!(
        load(&file),
        (second, None, HotkeyField::Set),
        "the failed write left it as it was"
    );
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn a_file_without_a_hotkey_says_so_until_one_is_written() {
    let directory =
        std::env::temp_dir().join(format!("compass-ui-settings-field-{}", std::process::id()));
    let file = path(&directory);
    let _ = std::fs::remove_dir_all(&directory);
    let settings = Settings {
        hotkey: "Ctrl+Alt+K".into(),
        limit: 7,
        ..Settings::default()
    };
    write(&file, &settings, HotkeyField::Unset).unwrap();
    let (read, problem, field) = load(&file);
    assert_eq!((problem, field), (None, HotkeyField::Unset));
    assert_eq!((read.hotkey.as_str(), read.limit), (DEFAULT_HOTKEY, 7));
    write(&file, &settings, HotkeyField::Set).unwrap();
    assert_eq!(load(&file), (settings, None, HotkeyField::Set));
    std::fs::write(&file, "{\n").unwrap();
    assert_eq!(load(&file).2, HotkeyField::Unknown);
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn hotkeys_are_normalized_and_fallbacks_follow_without_repeats() {
    assert_eq!(hotkey_for_parser("Win + Alt + Space"), "Super+Alt+Space");
    assert_eq!(
        hotkey_candidates("Alt+Space"),
        if cfg!(windows) {
            vec!["Alt+Space", "Win+Alt+Space", "Ctrl+Alt+Space"]
        } else {
            vec!["Alt+Space", "Ctrl+Alt+Space"]
        }
    );
    assert_eq!(
        hotkey_candidates("super+alt+space"),
        ["super+alt+space", "Ctrl+Alt+Space"]
    );
}
