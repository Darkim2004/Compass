use super::*;

const DEFAULT: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
         --autoplay-policy=no-user-gesture-required --disable-gpu";

#[test]
fn wry_arguments_are_kept_and_the_gpu_is_off() {
    assert_eq!(browser_arguments(None), (DEFAULT.to_string(), None));
}

#[test]
fn a_devtools_port_is_added() {
    assert_eq!(
        browser_arguments(Some(" 9333 ")),
        (format!("{DEFAULT} --remote-debugging-port=9333"), None)
    );
}

#[test]
fn only_the_key_menu_command_is_dropped() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SC_CLOSE, SC_KEYMENU, SC_MOVE, WM_KEYUP, WM_SYSCOMMAND, WM_SYSKEYUP,
    };
    let key_menu = SC_KEYMENU as usize;
    // The system's low bits, as in a real lone Alt tap, change nothing.
    assert!(opens_menu(WM_SYSCOMMAND, key_menu));
    assert!(opens_menu(WM_SYSCOMMAND, key_menu | 0x2));
    // Alt+F4 and the other commands keep working.
    assert!(!opens_menu(WM_SYSCOMMAND, SC_CLOSE as usize));
    assert!(!opens_menu(WM_SYSCOMMAND, SC_MOVE as usize | 0x2));
    // The keys themselves still reach the page.
    assert!(!opens_menu(WM_SYSKEYUP, key_menu));
    assert!(!opens_menu(WM_KEYUP, key_menu));
}

#[test]
fn a_devtools_port_must_be_a_port() {
    for value in ["", "0", "65536", "-1", "port"] {
        let (arguments, problem) = browser_arguments(Some(value));
        assert_eq!(arguments, DEFAULT, "{value:?}");
        assert!(problem.is_some(), "{value:?}");
    }
}

/// The service removes the launcher's startup entry, executable and
/// WebView2 data by these names, the installer's shortcut carries the
/// identifier as the AppUserModelID that notifications are attributed to,
/// and the CLI finds the setup program's Installed apps entry by the
/// product name.
#[test]
fn the_shared_names_are_the_launchers() {
    let config: serde_json::Value =
        serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
    assert_eq!(
        config["productName"].as_str(),
        Some(compass_service::SETUP_PRODUCT_NAME)
    );
    assert_eq!(
        config["identifier"].as_str(),
        Some(compass_service::startup::LAUNCHER_ID)
    );
    assert_eq!(
        config["mainBinaryName"]
            .as_str()
            .map(|name| format!("{name}.exe")),
        Some(compass_service::startup::LAUNCHER_EXECUTABLE.to_owned())
    );
}
