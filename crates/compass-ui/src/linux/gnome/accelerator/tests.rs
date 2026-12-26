use super::*;
use crate::shell::parse_shortcut;

fn gtk(hotkey: &str) -> String {
    Accelerator::from_hotkey(hotkey).unwrap().to_string()
}

#[test]
fn a_hotkey_is_written_as_gtk_writes_it_and_read_back_the_same() {
    for (hotkey, accelerator) in [
        ("Super+Alt+Space", "<Super><Alt>space"),
        ("Super+Ctrl+Alt+Shift+K", "<Super><Control><Alt><Shift>k"),
        ("Ctrl+Alt+7", "<Control><Alt>7"),
        ("Alt+F9", "<Alt>F9"),
        ("Ctrl+PageUp", "<Control>Page_Up"),
        ("Ctrl+Backquote", "<Control>grave"),
        ("Ctrl+NumpadEnter", "<Control>KP_Enter"),
        ("Ctrl+Numpad4", "<Control>KP_4"),
        ("Super+Comma", "<Super>comma"),
    ] {
        assert_eq!(gtk(hotkey), accelerator);
        assert_eq!(Accelerator::parse(accelerator).unwrap().hotkey(), hotkey);
        assert!(parse_shortcut(hotkey).is_ok(), "{hotkey}");
    }
}

#[test]
fn the_other_ways_to_write_a_hotkey_are_the_same_one() {
    assert_eq!(gtk("Win + Alt + Space"), "<Super><Alt>space");
    assert_eq!(gtk("alt+KeyK"), "<Alt>k");
    let wanted = Accelerator::from_hotkey("Ctrl+Alt+K").unwrap();
    for same in ["<Primary><Alt>k", "<Mod1><Ctrl>K", "<Control><Alt>k"] {
        assert!(wanted.is(same), "{same}");
    }
    for other in [
        "<Alt>k",
        "<Control><Alt><Shift>k",
        "<Control><Alt>j",
        "",
        "disabled",
    ] {
        assert!(!wanted.is(other), "{other}");
    }
}

#[test]
fn what_is_not_a_combination_is_refused_and_an_unknown_key_is_shown_as_it_is() {
    for wrong in ["Ctrl+", "Ctrl+Alt", "Ctrl+A+B", "Alt+F25", "Alt+Nothing"] {
        assert!(Accelerator::from_hotkey(wrong).is_err(), "{wrong}");
    }
    for path in ["", "disabled", "<Hyper>a", "<Super>"] {
        assert_eq!(Accelerator::parse(path), None, "{path}");
    }
    let search = Accelerator::parse("<Super>XF86Search").unwrap();
    assert_eq!(search.hotkey(), "Super+XF86Search");
}
