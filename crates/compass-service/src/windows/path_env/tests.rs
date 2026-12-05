use super::*;
use windows_sys::Win32::System::Registry::{
    RegCreateKeyExW, RegDeleteTreeW, HKEY_CURRENT_USER, KEY_ALL_ACCESS, REG_OPTION_NON_VOLATILE,
};

const DIR: &str = r"C:\Program Files\Compass";

#[test]
fn an_entry_is_added_once_and_removed_without_touching_the_rest() {
    let dir = Path::new(DIR);
    let path = r"%SystemRoot%\system32;C:\Tools;";
    let added = with_entry(path, dir).unwrap();
    assert_eq!(added, format!(r"%SystemRoot%\system32;C:\Tools;{DIR}"));
    assert_eq!(with_entry(&added, dir), None);
    assert_eq!(with_entry("", dir).unwrap(), DIR);
    // Spelled differently, it is still the same directory.
    for existing in [
        r"c:\program files\compass\",
        r#""C:\Program Files\Compass""#,
        r"C:/Program Files/Compass",
    ] {
        assert_eq!(
            with_entry(&format!("C:\\x;{existing}"), dir),
            None,
            "{existing}"
        );
    }
    assert_eq!(
        without_entry(&format!(r"C:\x;;{DIR};C:\y;c:\program files\compass\"), dir).unwrap(),
        r"C:\x;;C:\y"
    );
    assert_eq!(without_entry(r"C:\x;C:\Program Files\Compass2", dir), None);
}

#[test]
fn environment_references_are_expanded_for_comparison_only() {
    std::env::set_var("COMPASS_TEST_ROOT", r"C:\Program Files");
    let dir = Path::new(DIR);
    assert_eq!(with_entry(r"%COMPASS_TEST_ROOT%\Compass", dir), None);
    assert_eq!(
        without_entry(
            r"%COMPASS_TEST_ROOT%\Compass;%UNSET_COMPASS_VARIABLE%\bin",
            dir
        )
        .unwrap(),
        r"%UNSET_COMPASS_VARIABLE%\bin"
    );
    assert_eq!(expand("100% sure"), "100% sure");
    assert_eq!(expand("%%"), "%%");
}

/// The registry code, against a scratch key of the current user.
#[test]
fn the_registry_value_keeps_its_type_and_unexpanded_entries() {
    let subkey = format!(r"Software\CompassTest-{}", std::process::id());
    let mut created: HKEY = std::ptr::null_mut();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            wide(&subkey).as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_ALL_ACCESS,
            std::ptr::null(),
            &mut created,
            std::ptr::null_mut(),
        )
    };
    assert_eq!(status, ERROR_SUCCESS);
    unsafe { RegCloseKey(created) };
    let dir = Path::new(DIR);
    let result = std::panic::catch_unwind(|| {
        // A missing value is created.
        assert!(update(HKEY_CURRENT_USER, &subkey, |path| with_entry(path, dir)).unwrap());
        let key = Key::open(HKEY_CURRENT_USER, &subkey).unwrap();
        assert_eq!(key.read(PATH_VALUE).unwrap(), (DIR.into(), REG_EXPAND_SZ));
        key.write(PATH_VALUE, r"%SystemRoot%\system32", REG_EXPAND_SZ)
            .unwrap();
        assert!(update(HKEY_CURRENT_USER, &subkey, |path| with_entry(path, dir)).unwrap());
        assert!(!update(HKEY_CURRENT_USER, &subkey, |path| with_entry(path, dir)).unwrap());
        assert_eq!(
            key.read(PATH_VALUE).unwrap(),
            (format!(r"%SystemRoot%\system32;{DIR}"), REG_EXPAND_SZ)
        );
        assert!(update(HKEY_CURRENT_USER, &subkey, |path| without_entry(path, dir)).unwrap());
        assert_eq!(
            key.read(PATH_VALUE).unwrap(),
            (r"%SystemRoot%\system32".into(), REG_EXPAND_SZ)
        );
    });
    unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(&subkey).as_ptr()) };
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
