use super::*;
use windows_sys::Win32::System::Registry::RegDeleteTreeW;

const EXE: &str = r"C:\Program Files\Compass\compass-ui.exe";

/// Run `test` with a scratch key of the current user, deleted after; each
/// test names its own, since tests run in parallel.
fn with_scratch_key(name: &str, test: impl FnOnce(&str) + std::panic::UnwindSafe) {
    let scratch = format!(r"Software\CompassStartupTest-{name}-{}", std::process::id());
    let result = std::panic::catch_unwind(|| test(&scratch));
    unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(&scratch).as_ptr()) };
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[test]
fn the_command_quotes_the_path_and_names_its_target() {
    let exe = Path::new(EXE);
    assert_eq!(command(exe), format!("\"{EXE}\" --hidden"));
    assert_eq!(target(&command(exe)), EXE);
    assert_eq!(target(&format!("{EXE} --hidden")), EXE);
    assert_eq!(target(EXE), EXE);
    assert_eq!(target(&format!("  \"{EXE}\"")), EXE);
}

#[test]
fn enabling_writes_the_entry_once_and_disabling_removes_it() {
    with_scratch_key("sync", |user| {
        let exe = Path::new(EXE);
        let run = join(user, RUN_KEY);
        assert!(sync(HKEY_CURRENT_USER, user, exe, true).unwrap());
        assert!(!sync(HKEY_CURRENT_USER, user, exe, true).unwrap());
        assert_eq!(
            read_string(HKEY_CURRENT_USER, &run, VALUE_NAME).unwrap(),
            Some(command(exe))
        );
        // Switched off in Task Manager: enabling keeps that choice.
        let approved = join(user, APPROVED_KEY);
        write_string(HKEY_CURRENT_USER, &approved, VALUE_NAME, "off").unwrap();
        assert!(!sync(HKEY_CURRENT_USER, user, exe, true).unwrap());
        assert!(read_string(HKEY_CURRENT_USER, &approved, VALUE_NAME)
            .unwrap()
            .is_some());
        // A moved executable is followed.
        let moved = Path::new(r"C:\Users\a\AppData\Local\Programs\Compass\compass-ui.exe");
        assert!(sync(HKEY_CURRENT_USER, user, moved, true).unwrap());
        assert_eq!(
            read_string(HKEY_CURRENT_USER, &run, VALUE_NAME).unwrap(),
            Some(command(moved))
        );
        assert!(sync(HKEY_CURRENT_USER, user, moved, false).unwrap());
        assert_eq!(
            read_string(HKEY_CURRENT_USER, &run, VALUE_NAME).unwrap(),
            None
        );
        assert_eq!(
            read_string(HKEY_CURRENT_USER, &approved, VALUE_NAME).unwrap(),
            None
        );
        assert!(!sync(HKEY_CURRENT_USER, user, moved, false).unwrap());
    });
}

#[test]
fn removal_takes_only_entries_that_start_the_removed_executable() {
    with_scratch_key("removal", |users| {
        let exe = Path::new(EXE);
        let other = Path::new(r"D:\Elsewhere\compass-ui.exe");
        let ours = join(users, "S-1-5-21-1");
        let spelled = join(users, "S-1-5-21-2");
        let theirs = join(users, "S-1-5-21-3");
        let classes = join(users, "S-1-5-21-1_Classes");
        sync(HKEY_CURRENT_USER, &ours, exe, true).unwrap();
        write_string(
            HKEY_CURRENT_USER,
            &join(&ours, APPROVED_KEY),
            VALUE_NAME,
            "off",
        )
        .unwrap();
        write_string(
            HKEY_CURRENT_USER,
            &join(&spelled, RUN_KEY),
            VALUE_NAME,
            r#""c:/program files/compass/COMPASS-UI.EXE" --hidden"#,
        )
        .unwrap();
        sync(HKEY_CURRENT_USER, &theirs, other, true).unwrap();
        sync(HKEY_CURRENT_USER, &classes, exe, true).unwrap();
        // Another program's value in the same key stays.
        write_string(
            HKEY_CURRENT_USER,
            &join(&ours, RUN_KEY),
            "Compass",
            "other.exe",
        )
        .unwrap();

        let removal = remove_under(HKEY_CURRENT_USER, users, exe).unwrap();
        assert_eq!(removal.removed, 2, "{:?}", removal.failures);
        assert!(removal.failures.is_empty());
        let value = |user: &str, key: &str, name: &str| {
            read_string(HKEY_CURRENT_USER, &join(user, key), name).unwrap()
        };
        assert_eq!(value(&ours, RUN_KEY, VALUE_NAME), None);
        assert_eq!(value(&ours, APPROVED_KEY, VALUE_NAME), None);
        assert_eq!(
            value(&ours, RUN_KEY, "Compass").as_deref(),
            Some("other.exe")
        );
        assert_eq!(value(&spelled, RUN_KEY, VALUE_NAME), None);
        assert_eq!(value(&theirs, RUN_KEY, VALUE_NAME), Some(command(other)));
        assert_eq!(value(&classes, RUN_KEY, VALUE_NAME), Some(command(exe)));
    });
}
