use super::gnome::Shortcut as GnomeShortcut;
use super::window::is_wayland_session;
use crate::settings::editor::{Probe, Refusal, Slot};
use crate::shell::hotkey;
use tauri::AppHandle;
use tauri_plugin_global_shortcut::{Code, Shortcut};

pub fn slot(app: &AppHandle) -> Option<Box<dyn Slot + Send>> {
    if let Some(shortcut) = GnomeShortcut::of_this_desktop() {
        shortcut.refresh_command();
        return Some(Box::new(shortcut));
    }
    usable().ok()?;
    Some(Box::new(Grabbed {
        app: app.clone(),
        held: None,
    }))
}

// Whether the launcher takes the keys itself, as only an X11 session lets it.
pub fn usable() -> Result<(), String> {
    let has_display = std::env::var_os("DISPLAY").is_some_and(|display| !display.is_empty());
    if is_wayland_session() || !has_display || GnomeShortcut::of_this_desktop().is_some() {
        return Err("programs cannot take keys for themselves here".into());
    }
    Ok(())
}

// The keys that this copy has taken from the X server, which gives them back when it ends.
struct Grabbed {
    app: AppHandle,
    held: Option<String>,
}

impl Slot for Grabbed {
    fn outlives_the_launcher(&self) -> bool {
        false
    }

    fn read(&mut self) -> Result<Option<String>, String> {
        Ok(self.held.clone())
    }

    fn replace(&mut self, hotkey: &str) -> Result<String, Refusal> {
        hotkey::register(&self.app, hotkey)?;
        if let Err(error) = self.remove() {
            compass_log::warn(&format!("the hotkey before this one stays taken: {error}"));
        }
        self.held = Some(hotkey.to_owned());
        Ok(hotkey.to_owned())
    }

    fn remove(&mut self) -> Result<(), String> {
        match self.held.take() {
            Some(held) => hotkey::unregister(&self.app, &held),
            None => Ok(()),
        }
    }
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
