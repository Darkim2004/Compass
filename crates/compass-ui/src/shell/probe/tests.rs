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
fn enter_and_the_keypad_enter_are_one_key() {
    assert!(same_key(Code::Enter, Code::NumpadEnter));
    assert!(same_key(Code::F9, Code::F9));
    assert!(!same_key(Code::F9, Code::F10));
    assert!(!same_key(Code::Numpad1, Code::End));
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
