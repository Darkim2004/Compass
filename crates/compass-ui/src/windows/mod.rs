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
mod resize;
pub mod settings_pages;
pub mod tray;
pub mod update;
pub mod watch;
pub mod window;

use tauri::{AppHandle, Builder, Wry};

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
