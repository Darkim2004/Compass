mod accelerator;

use super::{desktop_files, instance};
use crate::settings::editor::{Refusal, Slot};
use accelerator::Accelerator;
use gtk::gio::{self, prelude::*, SettingsSchemaSource};
use gtk::glib;

const MEDIA_KEYS: &str = "org.gnome.settings-daemon.plugins.media-keys";
const CUSTOM: &str = "org.gnome.settings-daemon.plugins.media-keys.custom-keybinding";
const LIST: &str = "custom-keybindings";
const ENTRY: &str = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/compass/";
// Never listed, so GNOME's settings neither show nor reset it: it tells an entry that was removed
// there from one that was never added.
const MARK: &str =
    "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/compass-added/";
const NAME: &str = "Compass";
const GAPPLICATION: &str = "gapplication";

// An entry of Compass among the custom shortcuts of GNOME's settings.
pub struct Shortcut {
    command: String,
}

impl Shortcut {
    pub fn of_this_desktop() -> Option<Self> {
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        let schemas = SettingsSchemaSource::default()?;
        let has = |schema| schemas.lookup(schema, true).is_some();
        (is_gnome(&desktop) && has(MEDIA_KEYS) && has(CUSTOM)).then(|| Self { command: command() })
    }

    // The program of an entry made by a copy that was moved or removed since is gone.
    pub fn refresh_command(&self) {
        if !listed().iter().any(|path| path == ENTRY) {
            return;
        }
        mark_added();
        let entry = custom(ENTRY);
        let held = entry.string("command");
        if held != self.command && !can_run(&held, desktop_files::bus_file().is_some()) {
            if let Err(error) = entry.set_string("command", &self.command) {
                compass_log::warn(&format!("hotkey: its command cannot be updated: {error}"));
            }
        }
    }

    pub fn owner_of(&self, hotkey: &str) -> Result<Option<String>, String> {
        let wanted = Accelerator::from_hotkey(hotkey)?;
        let schemas = SettingsSchemaSource::default().ok_or("GSettings has no schemas")?;
        for path in listed().iter().filter(|path| *path != ENTRY) {
            let entry = custom(path);
            if wanted.is(&entry.string("binding")) {
                return Ok(Some(entry.string("name").into()));
            }
        }
        for id in schemas.list_schemas(true).0 {
            if !holds_shortcuts(&id) {
                continue;
            }
            let Some(schema) = schemas.lookup(&id, true) else {
                continue;
            };
            let settings = gio::Settings::new(&id);
            for key in schema.list_keys() {
                let value = settings.value(&key);
                let accelerators = value
                    .get::<Vec<String>>()
                    .or_else(|| value.get::<String>().map(|one| vec![one]));
                if accelerators.is_some_and(|all| all.iter().any(|one| wanted.is(one))) {
                    let summary = schema.key(&key).summary();
                    return Ok(Some(summary.map_or(key.into(), Into::into)));
                }
            }
        }
        Ok(None)
    }

    fn write(&self, accelerator: &Accelerator) -> Result<(), glib::BoolError> {
        let entry = custom(ENTRY);
        entry.delay();
        entry.set_string("name", NAME)?;
        entry.set_string("command", &self.command)?;
        entry.set_string("binding", &accelerator.to_string())?;
        entry.apply();
        let mut paths = listed();
        if !paths.iter().any(|path| path == ENTRY) {
            paths.push(ENTRY.to_owned());
            set_listed(&paths)?;
        }
        gio::Settings::sync();
        Ok(())
    }
}

impl Slot for Shortcut {
    fn was_added(&self) -> bool {
        custom(MARK).string("name") == NAME
    }

    fn read(&mut self) -> Result<Option<String>, String> {
        if !listed().iter().any(|path| path == ENTRY) {
            return Ok(None);
        }
        let binding = custom(ENTRY).string("binding");
        Ok(Accelerator::parse(&binding).map(|accelerator| accelerator.hotkey()))
    }

    fn replace(&mut self, hotkey: &str) -> Result<String, Refusal> {
        let accelerator = Accelerator::from_hotkey(hotkey).map_err(Refusal::Failed)?;
        if let Some(owner) = self.owner_of(hotkey).map_err(Refusal::Failed)? {
            return Err(Refusal::Taken(owner));
        }
        self.write(&accelerator)
            .map_err(|error| Refusal::Failed(error.to_string()))?;
        match self.read().map_err(Refusal::Failed)? {
            Some(held) if held == accelerator.hotkey() => {
                mark_added();
                Ok(held)
            }
            held => Err(Refusal::Failed(format!(
                "GNOME's settings hold {held:?} after the change"
            ))),
        }
    }

    fn remove(&mut self) -> Result<(), String> {
        let mut paths = listed();
        if paths.iter().any(|path| path == ENTRY) {
            paths.retain(|path| path != ENTRY);
            set_listed(&paths).map_err(|error| error.to_string())?;
        }
        let entry = custom(ENTRY);
        for key in ["binding", "command", "name"] {
            entry.reset(key);
        }
        gio::Settings::sync();
        match self.read()? {
            None => Ok(()),
            Some(held) => Err(format!("GNOME's settings still hold {held}")),
        }
    }
}

fn is_gnome(desktop: &str) -> bool {
    desktop
        .split(':')
        .any(|name| name.eq_ignore_ascii_case("GNOME"))
}

fn holds_shortcuts(schema: &str) -> bool {
    schema == MEDIA_KEYS
        || (schema.starts_with("org.gnome.") && schema.ends_with("keybindings"))
        || schema.starts_with("org.gnome.shell.extensions.")
}

fn mark_added() {
    let mark = custom(MARK);
    if mark.string("name") == NAME {
        return;
    }
    if let Err(error) = mark.set_string("name", NAME) {
        compass_log::warn(&format!(
            "hotkey: that it was added cannot be noted: {error}"
        ));
    }
    gio::Settings::sync();
}

fn custom(path: &str) -> gio::Settings {
    gio::Settings::with_path(CUSTOM, path)
}

fn listed() -> Vec<String> {
    let paths = gio::Settings::new(MEDIA_KEYS).strv(LIST);
    paths.iter().map(|path| path.to_string()).collect()
}

fn set_listed(paths: &[String]) -> Result<(), glib::BoolError> {
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    gio::Settings::new(MEDIA_KEYS).set_strv(LIST, paths.as_slice())
}

// With the package's D-Bus file GNOME reaches the launcher, or starts it, without a process of its own.
fn command() -> String {
    let program = std::env::current_exe().unwrap_or_default();
    if glib::find_program_in_path(GAPPLICATION).is_some() && desktop_files::bus_starts(&program) {
        format!(
            "{GAPPLICATION} action {} {}",
            instance::NAME,
            instance::TOGGLE
        )
    } else {
        let program = glib::shell_quote(&program);
        format!("{} --toggle", program.to_string_lossy())
    }
}

// `gapplication` stays when Compass goes: it reaches only a launcher that D-Bus can start.
fn can_run(command: &str, bus_starts_compass: bool) -> bool {
    let words = glib::shell_parse_argv(command).unwrap_or_default();
    let Some(program) = words.first() else {
        return false;
    };
    glib::find_program_in_path(program).is_some() && (program != GAPPLICATION || bus_starts_compass)
}

#[cfg(test)]
mod tests;
