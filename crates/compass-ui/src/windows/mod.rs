pub mod actions;
pub mod apps;
pub mod autostart;
pub mod drag;
pub mod drive_names;
mod event_bell;
mod fade;
pub mod folders;
pub mod hotkeys;
pub mod icons;
pub mod region;
mod resize;
pub mod settings_pages;
mod tray;
pub mod update;
pub mod watch;
pub mod window;

use tauri::{AppHandle, Builder, Wry};
use tauri_plugin_notification::NotificationExt;

pub use tray::{history_switched, hotkey_changed, start as finish_setup};

pub struct Entry {
    pub hidden: bool,
}

pub fn enter() -> Option<Entry> {
    let hidden =
        std::env::args().any(|argument| argument == compass_service::startup::HIDDEN_ARGUMENT);
    Some(Entry { hidden })
}

pub fn page_ready(_app: &AppHandle) {}

pub fn has_tray() -> bool {
    true
}

pub fn notify(app: &AppHandle, message: &str) {
    let _ = app
        .notification()
        .builder()
        .title("Compass")
        .body(message)
        .show();
}

pub fn with_plugins(builder: Builder<Wry>, again: fn(&AppHandle)) -> Builder<Wry> {
    builder
        // First, so a second launch only shows this one's window.
        .plugin(tauri_plugin_single_instance::init(
            move |app, _arguments, _cwd| again(app),
        ))
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
}
