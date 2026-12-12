use super::*;
use crate::shell::preferences::parse_shortcut;

#[test]
fn the_modifiers_are_those_global_hotkey_registers() {
    let flags = |hotkey: &str| modifier_flags(parse_shortcut(hotkey).unwrap().mods);
    assert_eq!(flags("Ctrl+Alt+F9"), MOD_CONTROL | MOD_ALT);
    assert_eq!(flags("Shift+Win+K"), MOD_SHIFT | MOD_WIN);
    assert_eq!(flags("Alt+Space"), MOD_ALT);
}

#[test]
fn keys_global_hotkey_registers_as_one_virtual_key_are_one_key() {
    assert!(same_key(Code::Enter, Code::NumpadEnter));
    assert!(same_key(Code::KeyE, Code::NumpadEqual));
    assert!(same_key(Code::Pause, Code::MediaPause));
    assert!(same_key(Code::F9, Code::F9));
    assert!(!same_key(Code::F9, Code::F10));
    assert!(!same_key(Code::Numpad1, Code::End));
}

#[test]
fn a_chord_is_the_same_only_with_the_same_modifiers_and_virtual_key() {
    let same = |left: &str, right: &str| {
        same_chord(
            &parse_shortcut(left).unwrap(),
            &parse_shortcut(right).unwrap(),
        )
    };
    assert!(same("Ctrl+Enter", "Ctrl+NumpadEnter"));
    assert!(same("Ctrl+E", "Ctrl+NumpadEqual"));
    assert!(same("Win+Pause", "Win+MediaPause"));
    assert!(same("Alt+Ctrl+K", "Ctrl+Alt+K"));
    assert!(!same("Ctrl+Enter", "Ctrl+Shift+NumpadEnter"));
    assert!(!same("Ctrl+E", "Alt+E"));
}

#[test]
fn only_global_hotkeys_already_registered_error_is_taken() {
    let shortcut = Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::F9);
    let taken = ShortcutError::from(global_hotkey::Error::AlreadyRegistered(shortcut));
    assert!(matches!(refusal(&taken), Refusal::Taken(_)), "{taken}");
    for error in [
        ShortcutError::from(global_hotkey::Error::FailedToRegister(
            "Unknown VKCode for F25".into(),
        )),
        ShortcutError::from(global_hotkey::Error::OsError(
            std::io::Error::from_raw_os_error(5),
        )),
        ShortcutError::Tauri(tauri::Error::Io(std::io::Error::other(
            "HotKey already registered: HotKey { .. }",
        ))),
    ] {
        assert!(matches!(refusal(&error), Refusal::Failed(_)), "{error}");
    }
}

#[test]
fn a_combination_held_on_this_thread_is_taken_and_a_free_one_free() {
    let shortcut = parse_shortcut("Ctrl+Alt+Shift+F23").unwrap();
    let virtual_key = 0x86;
    assert_eq!(probe(&shortcut, virtual_key), Probe::Free);
    let modifiers = modifier_flags(shortcut.mods) | MOD_NOREPEAT;
    // SAFETY: a hotkey of this test's thread, released below.
    assert_ne!(
        unsafe { RegisterHotKey(std::ptr::null_mut(), 7, modifiers, virtual_key) },
        0
    );
    assert_eq!(probe(&shortcut, virtual_key), Probe::Taken);
    // SAFETY: the registration made above on this thread.
    unsafe { UnregisterHotKey(std::ptr::null_mut(), 7) };
    assert_eq!(probe(&shortcut, virtual_key), Probe::Free);
}
