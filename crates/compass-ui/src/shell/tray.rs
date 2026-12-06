use super::commands::Bar;
use super::window::{hide_window, show, toggle};
use super::{notify, SettingsFile};
use crate::settings::{self, Settings};
use crate::update::Updates;
use compass_core::condition::code;
use compass_core::Severity;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};
use tauri_plugin_opener::OpenerExt;

pub(super) fn register_hotkey(app: &AppHandle, configured: &str) -> (Option<String>, Vec<String>) {
    let mut failures = Vec::new();
    for candidate in settings::hotkey_candidates(configured) {
        let shortcut: Shortcut = match settings::hotkey_for_parser(&candidate).parse() {
            Ok(shortcut) => shortcut,
            Err(error) => {
                failures.push(format!("{candidate}: {error}"));
                continue;
            }
        };
        let registered = app
            .global_shortcut()
            .on_shortcut(shortcut, |app, _shortcut, event| {
                if event.state == ShortcutState::Pressed {
                    toggle(app);
                }
            });
        match registered {
            Ok(()) => return (Some(candidate), failures),
            Err(error) => failures.push(format!("{candidate}: {error}")),
        }
    }
    (None, failures)
}

pub(super) fn tray(
    app: &AppHandle,
    hotkey: Option<&str>,
    settings: &Settings,
) -> tauri::Result<()> {
    let update = MenuItem::with_id(app, "update", "Check for updates", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[
            &MenuItem::with_id(app, "show", "Show", true, hotkey)?,
            &MenuItem::with_id(app, "settings", "Open settings file", true, None::<&str>)?,
            &MenuItem::with_id(
                app,
                "clear_history",
                "Clear history",
                settings.history,
                None::<&str>,
            )?,
            &update,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?,
        ],
    )?;
    app.manage(Updates::new(update, settings.updates));
    let tooltip = match hotkey {
        Some(hotkey) => format!("Compass ({hotkey})"),
        None => "Compass (no hotkey)".to_owned(),
    };
    let mut builder = TrayIconBuilder::with_id("compass")
        .tooltip(tooltip)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "show" => show(app),
            "settings" => open_settings(app),
            "clear_history" => app.state::<Bar>().clear_history(),
            "update" => Updates::choose(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show(tray.app_handle());
            }
        });
    match tray_icon() {
        Ok(icon) => builder = builder.icon(icon),
        Err(error) => {
            compass_log::warn(&format!("cannot load the tray icon: {error}"));
            if let Some(icon) = app.default_window_icon() {
                builder = builder.icon(icon.clone());
            }
        }
    }
    builder.build(app)?;
    Ok(())
}

fn tray_icon() -> tauri::Result<tauri::image::Image<'static>> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};
    const SIZES: [(i32, &[u8]); 4] = [
        (16, include_bytes!("../../icons/tray-16.png")),
        (20, include_bytes!("../../icons/tray-20.png")),
        (24, include_bytes!("../../icons/tray-24.png")),
        (32, include_bytes!("../../icons/tray-32.png")),
    ];
    // SAFETY: no arguments to uphold; 0 means failure.
    let wanted = match unsafe { GetSystemMetrics(SM_CXSMICON) } {
        size if size > 0 => size,
        _ => 16,
    };
    let bytes = SIZES
        .iter()
        .find(|(size, _)| *size >= wanted)
        .unwrap_or(&SIZES[SIZES.len() - 1])
        .1;
    tauri::image::Image::from_bytes(bytes)
}

pub(super) fn sync_autostart(settings: &Settings, notices: &mut Vec<String>) {
    let installed_in: Vec<std::path::PathBuf> = [
        std::env::var_os("ProgramFiles").map(std::path::PathBuf::from),
        std::env::var_os("LOCALAPPDATA").map(|local| std::path::Path::new(&local).join("Programs")),
    ]
    .into_iter()
    .flatten()
    .collect();
    let Ok(executable) = std::env::current_exe() else {
        return;
    };
    if !settings::is_installed(&executable, &installed_in) {
        return;
    }
    if let Err(error) = compass_service::startup::sync_current_user(&executable, settings.autostart)
    {
        notices.push(format!("cannot change autostart at login: {error:#}"));
    }
}

pub(super) fn open_settings(app: &AppHandle) {
    let file = app.state::<SettingsFile>();
    if let Some(window) = app.get_webview_window("main") {
        hide_window(&window);
    }
    if !file.path.exists() {
        if let Err(error) = settings::write(&file.path, &file.settings) {
            notify(
                app,
                Severity::Error,
                Some(code::ACTION_FAILED),
                &format!("Cannot recreate {}: {error:#}", file.path.display()),
            );
            return;
        }
    }
    if let Err(error) = app
        .opener()
        .open_path(file.path.to_string_lossy(), None::<&str>)
    {
        notify(
            app,
            Severity::Error,
            Some(code::ACTION_FAILED),
            &format!("Cannot open {}: {error}", file.path.display()),
        );
    }
}
