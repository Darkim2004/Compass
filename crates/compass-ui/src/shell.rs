//! The window shell: one resident window, shown by a global hotkey over the
//! monitor under the cursor and hidden on Esc, on focus loss and after an
//! action; a tray icon; one instance; autostart at login.

use crate::settings::{self, Settings};
use serde::Serialize;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::window::{Effect, EffectsBuilder};
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, RunEvent, WebviewWindow,
    WindowEvent,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;

/// The window's width and its collapsed height (the bar alone), logical px.
const WIDTH: f64 = 680.0;
const BAR_HEIGHT: f64 = 56.0;
/// Where the window's top sits, as a fraction of the work area's height.
const TOP: f64 = 0.22;
/// The space kept between the window and the work area's top and bottom
/// edges, logical px.
const MARGIN: f64 = 8.0;
/// Given by the autostart entry: start hidden, in the tray.
const HIDDEN_ARGUMENT: &str = "--hidden";
/// Windows 11's first build; DWM Acrylic lags while resizing before it.
const WINDOWS_11_BUILD: u32 = 22000;

/// How the page should look, decided once at startup.
#[derive(Clone, Copy, Serialize)]
struct Appearance {
    /// `light` or `dark` when the settings force one, else follow Windows.
    theme: Option<&'static str>,
    /// Whether the window has an Acrylic backdrop (else the page paints a
    /// solid surface).
    backdrop: bool,
}

/// The settings file, and the settings in effect (read at startup), from
/// which "Open settings file" recreates a deleted file.
struct SettingsFile {
    path: std::path::PathBuf,
    settings: Settings,
}

/// Tell the user something: a Windows notification, since a release build
/// has no console, and stderr for development builds.
fn notify(app: &AppHandle, message: &str) {
    eprintln!("compass-ui: {message}");
    let _ = app
        .notification()
        .builder()
        .title("Compass")
        .body(message)
        .show();
}

pub fn run() {
    let hidden = std::env::args().any(|argument| argument == HIDDEN_ARGUMENT);
    let app = tauri::Builder::default()
        // First, so a second launch only shows this one's window.
        .plugin(tauri_plugin_single_instance::init(
            |app, _arguments, _cwd| show(app),
        ))
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec![HIDDEN_ARGUMENT]),
        ))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .invoke_handler(tauri::generate_handler![hide, appearance])
        .on_window_event(|window, event| match event {
            WindowEvent::Focused(false) => {
                let _ = window.hide();
            }
            // Alt+F4 would destroy the resident window.
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                let _ = window.hide();
            }
            _ => {}
        })
        .setup(move |app| {
            setup(app.handle(), hidden)?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("the launcher could not start");
    app.run(|_app, event| {
        // Stay resident when no window is open; only Quit (an explicit exit
        // code) ends the process.
        if let RunEvent::ExitRequested { api, code, .. } = event {
            if code.is_none() {
                api.prevent_exit();
            }
        }
    });
}

fn setup(app: &AppHandle, hidden: bool) -> tauri::Result<()> {
    let app_data = std::env::var_os("APPDATA")
        .map(std::path::PathBuf::from)
        .map_or_else(|| app.path().config_dir(), Ok)?;
    let file = settings::path(&app_data);
    let (settings, settings_problem) = settings::load(&file);
    let mut notices: Vec<String> = settings_problem.into_iter().collect();
    app.manage(SettingsFile {
        path: file,
        settings: settings.clone(),
    });

    let window = app
        .get_webview_window("main")
        .expect("tauri.conf.json defines the main window");
    if let Err(error) = forbid_resizing(&window) {
        notices.push(format!("the window's edges may still resize it: {error}"));
    }
    let backdrop = windows_version::OsVersion::current().build >= WINDOWS_11_BUILD;
    if backdrop {
        window.set_effects(EffectsBuilder::new().effect(Effect::Acrylic).build())?;
        if let Err(error) = remove_border(&window) {
            eprintln!("compass-ui: cannot remove the window border: {error}");
        }
    }
    let appearance = Appearance {
        theme: settings.theme.forced(),
        backdrop,
    };
    window.set_theme(match settings.theme {
        settings::Theme::System => None,
        settings::Theme::Light => Some(tauri::Theme::Light),
        settings::Theme::Dark => Some(tauri::Theme::Dark),
    })?;
    app.manage(appearance);
    let _ = window.emit("compass://appearance", appearance);

    let (active, failures) = register_hotkey(app, &settings.hotkey);
    match &active {
        Some(active) if *active != settings.hotkey => notices.push(format!(
            "{} is not available ({}); press {active} instead.",
            settings.hotkey,
            failures.join("; ")
        )),
        Some(_) => {}
        None => notices.push(format!(
            "No hotkey could be registered ({}); open Compass from its tray icon.",
            failures.join("; ")
        )),
    }
    tray(app, active.as_deref())?;
    sync_autostart(app, &settings, &mut notices);

    if !notices.is_empty() {
        notify(app, &notices.join("\n"));
    }
    if !hidden {
        show(app);
    }
    Ok(())
}

/// Register the first hotkey that works: the configured one, then the
/// fallbacks. Returns it, and why the ones before it failed.
fn register_hotkey(app: &AppHandle, configured: &str) -> (Option<String>, Vec<String>) {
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

fn tray(app: &AppHandle, hotkey: Option<&str>) -> tauri::Result<()> {
    let menu = Menu::with_items(
        app,
        &[
            &MenuItem::with_id(app, "show", "Show", true, hotkey)?,
            &MenuItem::with_id(app, "settings", "Open settings file", true, None::<&str>)?,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?,
        ],
    )?;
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
            eprintln!("compass-ui: cannot load the tray icon: {error}");
            if let Some(icon) = app.default_window_icon() {
                builder = builder.icon(icon.clone());
            }
        }
    }
    builder.build(app)?;
    Ok(())
}

/// The tray icon: the dial alone, edge to edge (`icons-tray-source.svg`), at
/// the size Windows draws tray icons (its small-icon size: 16 px at 100 %
/// scaling, 20 at 125 %, 24 at 150 %, 32 at 200 %), so it is not shrunk from
/// the app icon with the app icon's margins.
fn tray_icon() -> tauri::Result<tauri::image::Image<'static>> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};
    const SIZES: [(i32, &[u8]); 4] = [
        (16, include_bytes!("../icons/tray-16.png")),
        (20, include_bytes!("../icons/tray-20.png")),
        (24, include_bytes!("../icons/tray-24.png")),
        (32, include_bytes!("../icons/tray-32.png")),
    ];
    // SAFETY: no arguments to uphold; 0 means failure.
    let wanted = match unsafe { GetSystemMetrics(SM_CXSMICON) } {
        size if size > 0 => size,
        _ => 16,
    };
    // The smallest at least as large as wanted (Windows then shrinks it, if
    // at all, slightly), else the largest.
    let bytes = SIZES
        .iter()
        .find(|(size, _)| *size >= wanted)
        .unwrap_or(&SIZES[SIZES.len() - 1])
        .1;
    tauri::image::Image::from_bytes(bytes)
}

/// Start at login when the settings say so, and only for an installed copy
/// (under `%ProgramFiles%` or `%LOCALAPPDATA%\Programs`): a build run from
/// `target` would otherwise register itself at every start.
fn sync_autostart(app: &AppHandle, settings: &Settings, notices: &mut Vec<String>) {
    let installed_in: Vec<std::path::PathBuf> = [
        std::env::var_os("ProgramFiles").map(std::path::PathBuf::from),
        std::env::var_os("LOCALAPPDATA").map(|local| std::path::Path::new(&local).join("Programs")),
    ]
    .into_iter()
    .flatten()
    .collect();
    let installed = std::env::current_exe()
        .is_ok_and(|executable| settings::is_installed(&executable, &installed_in));
    if !installed {
        return;
    }
    use tauri_plugin_autostart::ManagerExt;
    let manager = app.autolaunch();
    let result = match manager.is_enabled() {
        Ok(enabled) if enabled == settings.autostart => Ok(()),
        Ok(_) if settings.autostart => manager.enable(),
        Ok(_) => manager.disable(),
        Err(error) => Err(error),
    };
    if let Err(error) = result {
        notices.push(format!("cannot change autostart at login: {error}"));
    }
}

/// Open the settings file in its default editor, recreating it from the
/// settings in effect if it was deleted since startup.
fn open_settings(app: &AppHandle) {
    let file = app.state::<SettingsFile>();
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.hide();
    }
    if !file.path.exists() {
        if let Err(error) = settings::write(&file.path, &file.settings) {
            notify(
                app,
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
            &format!("Cannot open {}: {error}", file.path.display()),
        );
    }
}

fn toggle(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let shown = window.is_visible().unwrap_or(false) && window.is_focused().unwrap_or(false);
    if shown {
        let _ = window.hide();
    } else {
        show(app);
    }
}

fn show(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if let Err(error) = place(app, &window, BAR_HEIGHT) {
        eprintln!("compass-ui: cannot place the window: {error}");
    }
    let _ = window.show();
    let _ = window.set_focus();
    let _ = window.emit("compass://shown", ());
}

/// Centre the window horizontally on the monitor under the cursor, its top
/// at `TOP` of the work area, and give it `height` logical px. The window
/// is moved up when it would not otherwise fit (see `window_position`).
fn place(app: &AppHandle, window: &WebviewWindow, height: f64) -> tauri::Result<()> {
    let cursor = app.cursor_position()?;
    let monitor = match app.monitor_from_point(cursor.x, cursor.y)? {
        Some(monitor) => monitor,
        None => match window.primary_monitor()? {
            Some(monitor) => monitor,
            None => return Ok(()),
        },
    };
    let area = monitor.work_area();
    let scale = monitor.scale_factor();
    let physical = |logical: f64| (logical * scale).round() as u32;
    let (x, y) = window_position(
        area.position.x,
        area.position.y,
        area.size.width,
        area.size.height,
        physical(WIDTH),
        physical(height),
        physical(MARGIN),
    );
    window.set_position(PhysicalPosition::new(x, y))?;
    // After the move, so the size follows the new monitor's scale.
    set_fixed_size(window, height)
}

/// The window's top-left corner, in physical px, for a work area at
/// (`area_x`, `area_y`) of `area_width` by `area_height`.
///
/// Centred horizontally (aligned to the area's left edge when wider than
/// it). The top is `TOP` of the area's height, but no lower than what keeps
/// `height + margin` inside the area's bottom and never above `margin` from
/// its top. A window taller than the area minus both margins is put at the
/// top margin and overflows the bottom: showing fewer rows is the caller's
/// job, not the placement's.
fn window_position(
    area_x: i32,
    area_y: i32,
    area_width: u32,
    area_height: u32,
    width: u32,
    height: u32,
    margin: u32,
) -> (i32, i32) {
    let x = if width >= area_width {
        i64::from(area_x)
    } else {
        i64::from(area_x) + i64::from(area_width - width) / 2
    };
    let preferred = (f64::from(area_height) * TOP).round() as i64;
    let lowest = i64::from(area_height) - i64::from(height) - i64::from(margin);
    // `max` last: when nothing fits, the top margin wins.
    let y = i64::from(area_y) + preferred.min(lowest).max(i64::from(margin));
    (x as i32, y as i32)
}

/// Give the window this size and no other. It is `resizable` in
/// tauri.conf.json because an undecorated window that is not keeps a
/// dialog frame around the page (8 px, where the Acrylic showed through
/// untinted); equal minimum and maximum sizes stop the edges from being
/// dragged instead.
fn set_fixed_size(window: &WebviewWindow, height: f64) -> tauri::Result<()> {
    let size = LogicalSize::new(WIDTH, height);
    window.set_min_size(None::<LogicalSize<f64>>)?;
    window.set_max_size(None::<LogicalSize<f64>>)?;
    window.set_size(size)?;
    window.set_min_size(Some(size))?;
    window.set_max_size(Some(size))?;
    Ok(())
}

/// Make no edge of the window a resize handle. The window is `resizable`
/// only to avoid the frame of a non-resizable undecorated window, and its
/// size is fixed by equal minimum and maximum sizes; but a drag on an edge
/// still started a native resize, which those limits fought, and the window
/// shrank from the side being dragged. Two things offered the drag:
///
/// - the child window Tauri adds to resizable undecorated windows
///   (`TAURI_DRAG_RESIZE_WINDOW`, tauri-runtime-wry's
///   `undecorated_resizing`), a strip that answers "top border" to hit
///   tests. It is destroyed here, as Tauri's own `detach_resize_handler`
///   does;
/// - the window's own sizing frame (left, right, bottom). Its hit test is
///   filtered: every sizing answer becomes `HTBORDER`, an edge that does not
///   size.
///
/// Must run on the thread that created the window (setup does).
fn forbid_resizing(window: &WebviewWindow) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::SetWindowSubclass;
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyWindow, FindWindowExW};
    let hwnd = window.hwnd().map_err(|error| error.to_string())?.0;
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (class, name) = (
        wide("TAURI_DRAG_RESIZE_BORDERS"),
        wide("TAURI_DRAG_RESIZE_WINDOW"),
    );
    // SAFETY: `hwnd` is this window's live handle and the strings are
    // NUL-terminated UTF-16; the child, if any, belongs to this thread.
    unsafe {
        let child = FindWindowExW(hwnd, std::ptr::null_mut(), class.as_ptr(), name.as_ptr());
        if !child.is_null() {
            DestroyWindow(child);
        }
        if SetWindowSubclass(hwnd, Some(no_sizing_edges), NO_SIZING_SUBCLASS, 0) == 0 {
            return Err("SetWindowSubclass failed".into());
        }
    }
    Ok(())
}

/// The id of `no_sizing_edges` among the window's subclasses.
const NO_SIZING_SUBCLASS: usize = 0x436f_6d70; // "Comp"

/// Answer `HTBORDER` wherever the window would offer to be sized.
unsafe extern "system" fn no_sizing_edges(
    hwnd: windows_sys::Win32::Foundation::HWND,
    message: u32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
    _id: usize,
    _data: usize,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::UI::Shell::DefSubclassProc;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HTBORDER, HTBOTTOMRIGHT, HTLEFT, WM_NCHITTEST,
    };
    // SAFETY: forwarding the message unchanged to the next handler.
    let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
    // HTLEFT (10) to HTBOTTOMRIGHT (17) are the sizing edges and corners.
    if message == WM_NCHITTEST && (HTLEFT as isize..=HTBOTTOMRIGHT as isize).contains(&result) {
        return HTBORDER as isize;
    }
    result
}

/// Draw no border around the window. Windows 11 otherwise draws one, in
/// the accent colour while the window is active when the user shows the
/// accent on title bars and borders. Only Windows 11 has the attribute.
fn remove_border(window: &WebviewWindow) -> Result<(), String> {
    use windows_sys::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_COLOR_NONE,
    };
    let hwnd = window.hwnd().map_err(|error| error.to_string())?;
    let colour: u32 = DWMWA_COLOR_NONE;
    // The caption too: the one-pixel strip of frame kept above the page for
    // the shadow is drawn in the caption colour, the accent again.
    for (attribute, name) in [
        (DWMWA_BORDER_COLOR, "border"),
        (DWMWA_CAPTION_COLOR, "caption"),
    ] {
        // SAFETY: `hwnd` is this window's live handle, and both attributes
        // take a COLORREF (4 bytes), which `colour` is.
        let result = unsafe {
            DwmSetWindowAttribute(
                hwnd.0,
                attribute as u32,
                (&colour as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            )
        };
        if result < 0 {
            return Err(format!(
                "{name} colour: DwmSetWindowAttribute failed: 0x{result:08X}"
            ));
        }
    }
    Ok(())
}

#[tauri::command]
fn hide(window: WebviewWindow) {
    let _ = window.hide();
}

#[tauri::command]
fn appearance(appearance: tauri::State<'_, Appearance>) -> Appearance {
    *appearance
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_window_sits_centred_at_the_preferred_top() {
        // 1080p at 100 %: a 680x56 bar in a 1920x1040 work area.
        assert_eq!(window_position(0, 0, 1920, 1040, 680, 56, 8), (620, 229));
    }

    #[test]
    fn a_tall_window_is_raised_to_stay_inside_the_area() {
        // 1080p at 200 %: a 960x516 logical work area is 1920x1032 physical,
        // and the 680x460 window is 1360x920 with a 16 px margin.
        let (x, y) = window_position(0, 0, 1920, 1032, 1360, 920, 16);
        assert_eq!(x, 280);
        assert_eq!(y, 96);
        assert!(y + 920 + 16 <= 1032);
    }

    #[test]
    fn a_window_taller_than_the_area_sits_at_the_top_margin() {
        assert_eq!(window_position(0, 40, 1920, 1000, 680, 1200, 8), (620, 48));
    }

    #[test]
    fn the_area_origin_is_added_whatever_its_sign() {
        // A second monitor to the right, and one to the left and above.
        assert_eq!(
            window_position(1920, 0, 1920, 1040, 680, 56, 8),
            (1920 + 620, 229)
        );
        assert_eq!(
            window_position(-1920, -200, 1920, 1040, 680, 56, 8),
            (-1920 + 620, -200 + 229)
        );
    }

    #[test]
    fn a_window_wider_than_the_area_aligns_to_its_left_edge() {
        assert_eq!(window_position(-800, 0, 640, 480, 680, 56, 8), (-800, 106));
        assert_eq!(window_position(0, 0, 680, 480, 680, 56, 8), (0, 106));
    }
}
