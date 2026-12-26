use super::gnome::Shortcut as GnomeShortcut;
use crate::settings::editor::{Probe, Slot};
use tauri_plugin_global_shortcut::{Code, Shortcut};

pub fn slot() -> Option<Box<dyn Slot + Send>> {
    let shortcut = GnomeShortcut::of_this_desktop()?;
    shortcut.refresh_command();
    Some(Box::new(shortcut))
}

pub fn usable() -> Result<(), String> {
    Err("this desktop's shortcuts are not supported yet".into())
}

pub fn same_chord(left: &Shortcut, right: &Shortcut) -> bool {
    left.mods == right.mods && same_key(left.key, right.key)
}

pub fn same_key(left: Code, right: Code) -> bool {
    one_key(left) == one_key(right)
}

fn one_key(code: Code) -> Code {
    match code {
        Code::NumpadEnter => Code::Enter,
        other => other,
    }
}

pub fn probe(hotkey: &str, _shortcut: &Shortcut, _virtual_key: u32) -> Probe {
    let Some(shortcut) = GnomeShortcut::of_this_desktop() else {
        return Probe::Failed("this desktop does not tell which shortcuts it has".into());
    };
    match shortcut.owner_of(hotkey) {
        Ok(None) => Probe::Free,
        Ok(Some(_)) => Probe::Taken,
        Err(error) => Probe::Failed(error),
    }
}
