pub mod actions;
pub mod apps;
pub mod autostart;
mod bell;
mod blur;
mod desktop_files;
pub mod drag;
pub mod drive_names;
mod environment;
mod focus;
pub mod folders;
mod gnome;
pub mod hotkeys;
pub mod icons;
mod instance;
mod kde_modules;
mod kwin;
mod memory;
mod package;
mod portal;
mod quit;
pub mod region;
mod scope;
pub mod settings_pages;
mod surface;
mod tray;
mod ui_thread;
pub mod update;
pub mod watch;
pub mod window;

use crate::settings::Settings;
use instance::Claim;
use tauri::{AppHandle, Builder, Manager, Wry};
use update::Updates;

pub struct Entry {
    pub hidden: bool,
}

// The bar is shown by the command that started this copy, once the page can draw it.
pub fn enter() -> Option<Entry> {
    environment::prepare();
    // A native Wayland window can neither choose its place nor stay above the others.
    gtk::gdk::set_allowed_backends("x11,*");
    match instance::claim(std::env::args().skip(1)) {
        Ok(Claim::First) => Some(Entry { hidden: true }),
        Ok(Claim::PassedOn) => None,
        Err(error) => {
            eprintln!("compass-ui: {error:#}");
            std::process::exit(1);
        }
    }
}

pub fn with_plugins(builder: Builder<Wry>, _again: fn(&AppHandle)) -> Builder<Wry> {
    let builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    if hotkeys::usable().is_ok() {
        builder.plugin(tauri_plugin_global_shortcut::Builder::new().build())
    } else {
        builder
    }
}

pub fn finish_setup(
    app: &AppHandle,
    hotkey: Option<&str>,
    settings: &Settings,
) -> tauri::Result<()> {
    app.manage(Updates::new(app, settings.updates));
    // None may also be keys that the desktop assigned, which the tray knows by now.
    if let Some(hotkey) = hotkey {
        tray::set_hotkey(Some(hotkey.to_owned()));
    }
    tray::set_history(settings.history);
    tray::start(app);
    if window::is_on_x11() {
        blur::watch(app);
    }
    Ok(())
}

pub fn page_ready(app: &AppHandle) {
    instance::open(app);
}

pub fn hotkey_changed(_app: &AppHandle, hotkey: &str) {
    tray::set_hotkey((!hotkey.is_empty()).then(|| hotkey.to_owned()));
}

pub fn history_switched(_app: &AppHandle, on: bool) {
    tray::set_history(on);
}

pub fn has_tray() -> bool {
    tray::is_there()
}

pub fn notify(_app: &AppHandle, message: &str) {
    instance::notify(message);
}
