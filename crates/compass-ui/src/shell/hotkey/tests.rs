use super::*;
use tauri_plugin_global_shortcut::{Code, Modifiers};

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
