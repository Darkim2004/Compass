use crate::settings::editor::{Probe, Refusal};
use tauri_plugin_global_shortcut::{Code, Error as ShortcutError, Modifiers, Shortcut};
use windows_sys::Win32::Foundation::{GetLastError, ERROR_HOTKEY_ALREADY_REGISTERED};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN,
};

const PROBE_ID: i32 = 0xB155;
const ALREADY_REGISTERED: &str = "HotKey already registered: ";

pub(super) fn refusal(error: &ShortcutError) -> Refusal {
    let detail = error.to_string();
    match error {
        // The plugin passes global-hotkey's AlreadyRegistered on as its text only.
        ShortcutError::GlobalHotkey(text) if text.starts_with(ALREADY_REGISTERED) => {
            Refusal::Taken(detail)
        }
        _ => Refusal::Failed(detail),
    }
}

pub(super) fn same_chord(left: &Shortcut, right: &Shortcut) -> bool {
    modifier_flags(left.mods) == modifier_flags(right.mods) && same_key(left.key, right.key)
}

pub(super) fn probe(shortcut: &Shortcut, virtual_key: u32) -> Probe {
    let modifiers = modifier_flags(shortcut.mods) | MOD_NOREPEAT;
    // SAFETY: a hotkey of this thread, with no window; released below before anything else runs here.
    if unsafe { RegisterHotKey(std::ptr::null_mut(), PROBE_ID, modifiers, virtual_key) } != 0 {
        // SAFETY: the registration just made on this thread.
        unsafe { UnregisterHotKey(std::ptr::null_mut(), PROBE_ID) };
        return Probe::Free;
    }
    // SAFETY: read at once after the failed call on this thread.
    let error = unsafe { GetLastError() };
    if error == ERROR_HOTKEY_ALREADY_REGISTERED {
        Probe::Taken
    } else {
        Probe::Failed(std::io::Error::from_raw_os_error(error as i32).to_string())
    }
}

pub(super) fn modifier_flags(modifiers: Modifiers) -> HOT_KEY_MODIFIERS {
    [
        (Modifiers::SHIFT, MOD_SHIFT),
        (Modifiers::SUPER | Modifiers::META, MOD_WIN),
        (Modifiers::ALT, MOD_ALT),
        (Modifiers::CONTROL, MOD_CONTROL),
    ]
    .into_iter()
    .filter(|(held, _)| modifiers.intersects(*held))
    .fold(0, |flags, (_, flag)| flags | flag)
}

pub(super) fn same_key(left: Code, right: Code) -> bool {
    one_virtual_key(left) == one_virtual_key(right)
}

fn one_virtual_key(code: Code) -> Code {
    match code {
        Code::NumpadEnter => Code::Enter,
        Code::NumpadEqual => Code::KeyE,
        Code::MediaPause => Code::Pause,
        other => other,
    }
}

#[cfg(test)]
mod tests;
