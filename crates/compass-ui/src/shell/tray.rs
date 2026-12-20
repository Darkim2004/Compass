use super::commands;
use super::preferences::{on_hotkey, parse_shortcut, HotkeyGate, SettingsWorker, TrayItems};
use super::window::{hide_window, show};
use super::{notify, probe, SettingsFile};
use crate::settings::editor::Refusal;
use crate::settings::{self, Settings};
use crate::update::Updates;
use compass_core::condition::code;
use compass_core::Severity;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};
use tauri_plugin_global_shortcut::GlobalShortcutExt;
use tauri_plugin_opener::OpenerExt;

pub(super) fn register_hotkey(
    app: &AppHandle,
    configured: &str,
) -> (Option<String>, Option<Refusal>) {
    let mut configured_refusal = None;
    for (index, candidate) in settings::hotkey_candidates(configured)
        .into_iter()
        .enumerate()
    {
        let registered = parse_shortcut(&candidate)
            .map_err(Refusal::Failed)
            .and_then(|shortcut| {
                app.global_shortcut()
                    .on_shortcut(shortcut, on_hotkey)
                    .map(|()| shortcut)
                    .map_err(|error| probe::refusal(&error))
            });
        match registered {
            Ok(shortcut) => {
                app.state::<HotkeyGate>().accept(shortcut.id(), &candidate);
                return (Some(candidate), configured_refusal);
            }
            Err(refusal) => {
                compass_log::warn(&format!(
                    "hotkey {candidate} cannot be registered: {}",
                    refusal.detail()
                ));
                if index == 0 {
                    configured_refusal = Some(refusal);
                }
            }
        }
    }
    (None, configured_refusal)
}

pub(super) fn tray(
    app: &AppHandle,
    hotkey: Option<&str>,
    settings: &Settings,
) -> tauri::Result<()> {
    let update = MenuItem::with_id(app, "update", "Check for updates", true, None::<&str>)?;
    let show_item = MenuItem::with_id(app, "show", "Show", true, hotkey)?;
    let clear_history = MenuItem::with_id(
        app,
        "clear_history",
        "Clear history",
        settings.history,
        None::<&str>,
    )?;
    let menu = Menu::with_items(
        app,
        &[
            &show_item,
            &MenuItem::with_id(app, "settings", "Open settings file", true, None::<&str>)?,
            &clear_history,
            &update,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?,
        ],
    )?;
    app.manage(TrayItems {
        show: show_item,
        clear_history,
    });
    app.manage(Updates::new(app, update, settings.updates));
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
            "clear_history" => {
                let app = app.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    // A failure is logged; the tray has nowhere to show it.
                    let _ = commands::clear_history(&app);
                });
            }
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

fn installed_executable() -> Option<std::path::PathBuf> {
    let installed_in: Vec<std::path::PathBuf> = [
        std::env::var_os("ProgramFiles").map(std::path::PathBuf::from),
        std::env::var_os("LOCALAPPDATA").map(|local| std::path::Path::new(&local).join("Programs")),
    ]
    .into_iter()
    .flatten()
    .collect();
    let executable = std::env::current_exe().ok()?;
    settings::is_installed(&executable, &installed_in).then_some(executable)
}

pub(super) fn is_installed_copy() -> bool {
    installed_executable().is_some()
}

pub(super) fn autostart(on: bool) -> Result<(), String> {
    let Some(executable) = installed_executable() else {
        return Ok(());
    };
    compass_service::startup::sync_current_user(&executable, on)
        .map(|_| ())
        .map_err(|error| format!("cannot change autostart at login: {error:#}"))
}

pub(super) fn sync_autostart(settings: &Settings) -> Option<String> {
    autostart(settings.autostart).err()
}

pub(super) fn open_settings(app: &AppHandle) {
    hide_window(app);
    if let Some(worker) = app.try_state::<SettingsWorker>() {
        worker.open_file();
        return;
    }
    let file = app.state::<SettingsFile>();
    if !file.path.exists() {
        let saved = file.saved();
        if let Err(error) = settings::write(&file.path, &saved) {
            notify(
                app,
                Severity::Error,
                Some(code::ACTION_FAILED),
                &format!("Cannot recreate {}: {error:#}", file.path.display()),
            );
            return;
        }
    }
    open_settings_path(app, &file.path);
}

pub(super) fn open_settings_path(app: &AppHandle, path: &std::path::Path) {
    if let Err(error) = app.opener().open_path(path.to_string_lossy(), None::<&str>) {
        notify(
            app,
            Severity::Error,
            Some(code::ACTION_FAILED),
            &format!("Cannot open {}: {error}", path.display()),
        );
    }
}
