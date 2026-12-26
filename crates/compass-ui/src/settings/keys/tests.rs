use super::*;

fn text(typed: &str) -> String {
    window_key(typed)
        .map(|key| key.text)
        .unwrap_or_else(|reason| panic!("{typed}: {reason}"))
}

fn refused(typed: &str) -> String {
    window_key(typed).expect_err(typed)
}

#[test]
fn a_key_is_written_with_its_modifiers_in_one_order_and_its_own_name() {
    assert_eq!(text("shift+ctrl+c"), "Ctrl+Shift+C");
    assert_eq!(text(" Control + Enter "), "Ctrl+Enter");
    assert_eq!(text("alt+period"), "Alt+Period");
    assert_eq!(text("f5"), "F5");
    assert_eq!(text("Ctrl+NumpadEnter"), "Ctrl+Enter");
    assert_eq!(text("Ctrl+numpad7"), "Ctrl+Numpad7");
    assert_eq!(text("Alt+pageup"), "Alt+PageUp");
}

#[test]
fn a_key_carries_its_virtual_key_and_modifiers() {
    let key = window_key("Ctrl+Shift+C").unwrap();
    assert_eq!(
        (key.virtual_key, key.ctrl, key.alt, key.shift),
        (0x43, true, false, true)
    );
    assert_eq!(window_key("Enter").unwrap().virtual_key, 0x0D);
    assert_eq!(window_key("F24").unwrap().virtual_key, 0x87);
    assert_eq!(window_key("Ctrl+Quote").unwrap().virtual_key, 0xDE);
    assert_eq!(window_key("Ctrl+Numpad0").unwrap().virtual_key, 0x60);
}

#[test]
fn enter_and_function_keys_may_stand_alone() {
    for typed in ["Enter", "Shift+Enter", "F2", "Shift+F7", "Insert", "Pause"] {
        assert!(window_key(typed).is_ok(), "{typed}");
    }
}

#[test]
fn a_key_that_types_needs_ctrl_or_alt() {
    for typed in [
        "C",
        "Shift+C",
        "5",
        "Space",
        "Shift+Comma",
        "Numpad3",
        "NumpadAdd",
    ] {
        assert!(
            refused(typed).contains("types in the search box"),
            "{typed}"
        );
    }
    for typed in [
        "Ctrl+K",
        "Alt+K",
        "Ctrl+Alt+K",
        "Ctrl+Shift+Period",
        "Ctrl+Space",
        "Alt+5",
    ] {
        assert!(window_key(typed).is_ok(), "{typed}");
    }
}

#[test]
fn a_key_that_moves_in_the_box_needs_alt() {
    for typed in [
        "Left",
        "Ctrl+Right",
        "Shift+Home",
        "Ctrl+Shift+End",
        "Backspace",
        "Ctrl+Delete",
        "Up",
        "PageDown",
    ] {
        assert!(
            refused(typed).contains("moves in the search box"),
            "{typed}"
        );
    }
    for typed in [
        "Alt+Left",
        "Alt+Shift+Up",
        "Ctrl+Alt+PageDown",
        "Alt+Backspace",
    ] {
        assert!(window_key(typed).is_ok(), "{typed}");
    }
}

#[test]
fn tab_needs_ctrl_and_never_alt() {
    assert!(refused("Tab").contains("accepts a suggestion"));
    assert!(refused("Shift+Tab").contains("accepts a suggestion"));
    assert!(refused("Alt+Tab").contains(&format!("{SYSTEM} takes")));
    assert!(refused("Ctrl+Alt+Tab").contains(&format!("{SYSTEM} takes")));
    assert!(window_key("Ctrl+Tab").is_ok());
    assert!(window_key("Ctrl+Shift+Tab").is_ok());
}

#[test]
fn the_box_editing_settings_and_windows_combinations_are_refused() {
    for typed in [
        "Ctrl+A",
        "Ctrl+C",
        "Ctrl+V",
        "Ctrl+X",
        "Ctrl+Y",
        "Ctrl+Z",
        "Ctrl+Shift+Z",
        "Ctrl+Shift+V",
        "Ctrl+Insert",
        "Shift+Insert",
    ] {
        assert!(refused(typed).contains("edits text"), "{typed}");
    }
    assert!(refused("Ctrl+Comma").contains("opens Settings"));
    for typed in [
        "Alt+Space",
        "Alt+Shift+Space",
        "Alt+F4",
        "Ctrl+Alt+Delete",
        "PrintScreen",
        "Ctrl+PrintScreen",
    ] {
        assert!(
            refused(typed).contains(&format!("{SYSTEM} takes")),
            "{typed}"
        );
    }
    assert!(refused("F12").contains("debuggers"));
    assert!(refused("Ctrl+F12").contains("debuggers"));
    assert!(refused("Alt+Numpad4").contains("by its code"));
    assert!(refused("Ctrl+Pause").contains("as Break"));
    assert!(refused("Ctrl+Alt+Pause").contains("as Break"));
    assert!(refused("Win+K").contains(WIN_KEY));
    for typed in [
        "Ctrl+Shift+A",
        "Ctrl+Alt+C",
        "Alt+Comma",
        "Ctrl+Shift+Comma",
        "Alt+F5",
        "Ctrl+Alt+Numpad4",
        "Ctrl+Numpad4",
        "Pause",
        "Alt+Shift+Pause",
    ] {
        assert!(window_key(typed).is_ok(), "{typed}");
    }
}

#[test]
fn text_that_is_not_one_key_is_refused_by_name() {
    assert!(refused("Ctrl+Foo").contains("Foo is not a key"));
    assert!(refused("Ctrl+").contains("not a key combination"));
    assert!(refused("Ctrl+Shift").contains("no key"));
    assert!(refused("Ctrl+A+B").contains("more than one key"));
    assert!(refused("F25").contains("F25 is not a key"));
    assert!(refused("Numpad10").contains("is not a key"));
    assert!(refused("Ctrl+,").contains(", is not a key"));
}

#[test]
fn a_duplicate_is_two_names_for_the_same_chord() {
    let enter = window_key("Ctrl+Enter").unwrap();
    let numpad = window_key("Ctrl+NumpadEnter").unwrap();
    let other = window_key("Ctrl+Shift+C").unwrap();
    assert_eq!(
        duplicate(&[
            ("open", &other),
            ("open_folder", &enter),
            ("copy_path", &numpad)
        ]),
        Some(("open_folder", "copy_path", "Ctrl+Enter".into()))
    );
    assert_eq!(
        duplicate(&[("open", &other), ("open_folder", &enter)]),
        None
    );
}
