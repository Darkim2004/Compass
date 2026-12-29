use super::update::Updates;
use crate::settings::Settings;
use crate::shell::{self, open_settings, show};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Wry};

struct TrayItems {
    show: MenuItem<Wry>,
    clear_history: MenuItem<Wry>,
}

pub fn start(app: &AppHandle, hotkey: Option<&str>, settings: &Settings) -> tauri::Result<()> {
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
                    if let Err(message) = shell::clear_history(&app) {
                        super::notify(&app, &message);
                    }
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

pub fn hotkey_changed(app: &AppHandle, hotkey: &str) {
    let _ = app.state::<TrayItems>().show.set_accelerator(Some(hotkey));
    if let Some(tray) = app.tray_by_id("compass") {
        let _ = tray.set_tooltip(Some(format!("Compass ({hotkey})")));
    }
}

pub fn history_switched(app: &AppHandle, on: bool) {
    let _ = app.state::<TrayItems>().clear_history.set_enabled(on);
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
