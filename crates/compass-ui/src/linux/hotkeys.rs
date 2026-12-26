use super::gnome::Shortcut as GnomeShortcut;
use super::portal;
use super::window::is_wayland_session;
use crate::settings::editor::{DesktopHotkey, Probe, Refusal, Slot};
use crate::shell::hotkey;
use tauri::AppHandle;
use tauri_plugin_global_shortcut::{Code, Shortcut};

pub fn slot(app: &AppHandle) -> Option<Box<dyn Slot + Send>> {
    if let Some(shortcut) = GnomeShortcut::of_this_desktop() {
        shortcut.refresh_command();
        return Some(Box::new(shortcut));
    }
    if usable().is_err() {
        portal::ask();
        return None;
    }
    Some(Box::new(Grabbed {
        app: app.clone(),
        held: None,
    }))
}

pub fn of_desktop() -> Option<DesktopHotkey> {
    portal::hotkey()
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
        let is_held = self
            .held
            .as_deref()
            .is_some_and(|held| is_same(held, hotkey));
        if !is_held {
            hotkey::register(&self.app, hotkey)?;
            if let Err(error) = self.remove() {
                if let Err(left) = hotkey::unregister(&self.app, hotkey) {
                    compass_log::warn(&format!("hotkey {hotkey} stays taken: {left}"));
                }
                return Err(Refusal::Failed(error));
            }
        }
        self.held = Some(hotkey.to_owned());
        Ok(hotkey.to_owned())
    }

    fn remove(&mut self) -> Result<(), String> {
        if let Some(held) = &self.held {
            hotkey::unregister(&self.app, held)?;
        }
        self.held = None;
        Ok(())
    }
}

fn is_same(left: &str, right: &str) -> bool {
    let id = |text| hotkey::parse_shortcut(text).map(|shortcut| shortcut.id());
    id(left).is_ok_and(|left| id(right) == Ok(left))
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
