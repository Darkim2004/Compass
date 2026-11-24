//! The window shell: one resident window, shown by a global hotkey over the
//! monitor under the cursor and hidden on Esc, on focus loss and after an
//! action; a tray icon; one instance; autostart at login.

use crate::actions;
use crate::catalog::discover::CatalogHandle;
use crate::completion::{self, Sources};
use crate::folders::Folders;
use crate::history::{self, History};
use crate::layout::{self, BAR_HEIGHT, MARGIN, WIDTH};
use crate::query_syntax::{self, View};
use crate::resize;
use crate::search::{self, Answer, Options, Searcher};
use crate::settings::{self, Settings};
use crate::shell_icon::Icons;
use crate::update::Updates;
use compass_core::condition::code;
use compass_core::Severity;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::window::{Effect, EffectsBuilder};
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, RunEvent, State, WebviewWindow,
    WindowEvent,
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL,
    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
};
use windows::core::Interface;

/// Given by the autostart entry: start hidden, in the tray.
const HIDDEN_ARGUMENT: &str = compass_service::startup::HIDDEN_ARGUMENT;
/// Windows 11's first build; DWM Acrylic lags while resizing before it.
const WINDOWS_11_BUILD: u32 = 22000;
/// Set (to anything) to keep the window open when it loses focus, so that a
/// test can drive the page from outside (WebView2's DevTools port) while
/// another window has the keyboard.
const STAY_OPEN_VARIABLE: &str = "COMPASS_UI_STAY_OPEN";
/// Set to a port by the window scripts: open WebView2's DevTools on it. The
/// launcher passes the port itself because WebView2 no longer honours
/// `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` beside the arguments wry always
/// gives it (issue #9).
const DEVTOOLS_PORT_VARIABLE: &str = "COMPASS_UI_DEVTOOLS_PORT";
/// The arguments wry gives WebView2 when it is given none, which an explicit
/// list replaces: no mini menu, PDF menu or SmartScreen, and autoplay.
const WRY_BROWSER_ARGUMENTS: &str =
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
     --autoplay-policy=no-user-gesture-required";
/// Draw without the GPU: a bar and a short list are cheap to draw in
/// software, and the GPU process held the largest share of the resident
/// WebView2 tree (issue #4).
const NO_GPU_ARGUMENTS: &str = "--disable-gpu";

/// How the page should look, decided once at startup.
#[derive(Clone, Copy, Serialize)]
struct Appearance {
    /// `light` or `dark` when the settings force one, else follow Windows.
    theme: Option<&'static str>,
    /// Whether the window has an Acrylic backdrop (else the page paints a
    /// solid surface).
    backdrop: bool,
}

/// What the window shows below the bar: nothing, the results, or the alert
/// for an unreachable service (issue #21). The page names it in `set_view`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WindowView {
    Bar,
    Results,
    Alert,
}

/// The window's view, and how tall the results and the alert are on the
/// monitor it was last placed on (logical px).
struct Geometry {
    view: WindowView,
    expanded_height: f64,
    alert_height: f64,
}

impl Geometry {
    fn height(&self) -> f64 {
        match self.view {
            WindowView::Bar => BAR_HEIGHT,
            WindowView::Results => self.expanded_height,
            WindowView::Alert => self.alert_height,
        }
    }
}

/// The settings file, and the settings in effect (read at startup), from
/// which "Open settings file" recreates a deleted file.
struct SettingsFile {
    path: std::path::PathBuf,
    settings: Settings,
}

/// Tell the user something: a Windows notification, since a release build
/// has no console, and the launcher's log, each line at `severity` and with
/// `code` when it is a known condition.
pub(crate) fn notify(app: &AppHandle, severity: Severity, code: Option<&str>, message: &str) {
    for line in message.lines() {
        compass_log::write(severity, code, line);
    }
    let _ = app
        .notification()
        .builder()
        .title("Compass")
        .body(message)
        .show();
}

/// Start the launcher's log: `%LOCALAPPDATA%\Compass\logs\compass-ui.log`,
/// local rather than roaming because it describes this machine. It is the
/// user's own file; it records failures, notifications and the service's
/// reachability, with paths, but never what is typed. A development build
/// also mirrors it to stderr.
fn start_log() {
    let Some(local) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let dir = std::path::Path::new(&local).join("Compass").join("logs");
    if let Err(error) = compass_log::init(&dir, "compass-ui.log", cfg!(debug_assertions)) {
        eprintln!("compass-ui: cannot open the launcher log: {error}");
    }
    compass_log::info(&format!(
        "Compass launcher starting (version {})",
        env!("CARGO_PKG_VERSION")
    ));
}

pub fn run() {
    start_log();
    let hidden = std::env::args().any(|argument| argument == HIDDEN_ARGUMENT);
    let stay_open = std::env::var_os(STAY_OPEN_VARIABLE).is_some();
    let icons = Arc::new(Icons::new());
    let app = tauri::Builder::default()
        // First, so a second launch only shows this one's window.
        .plugin(tauri_plugin_single_instance::init(
            |app, _arguments, _cwd| show(app),
        ))
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        // Used from Rust only (`update.rs`): the page keeps `core:default`.
        .plugin(tauri_plugin_updater::Builder::new().build())
        // Asynchronous: on Windows a synchronous handler runs on the UI
        // thread, where a slow shell extension would freeze typing.
        .register_asynchronous_uri_scheme_protocol("icon", move |_context, request, responder| {
            icons.handle(request, responder)
        })
        .invoke_handler(tauri::generate_handler![
            hide,
            appearance,
            search,
            probe,
            parse,
            set_view,
            open,
            reveal,
            copy_path,
            open_settings_file
        ])
        .on_window_event(move |window, event| match event {
            WindowEvent::Focused(false) if !stay_open => hide_window(window),
            // Alt+F4 would destroy the resident window.
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                hide_window(window);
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
    compass_log::info(&format!("settings read from {}", file.display()));
    let mut notices: Vec<String> = settings_problem.into_iter().collect();
    app.manage(SettingsFile {
        path: file,
        settings: settings.clone(),
    });

    app.manage(Mutex::new(Geometry {
        view: WindowView::Bar,
        expanded_height: layout::expanded_height(layout::MAX_ROWS),
        alert_height: layout::ALERT_HEIGHT,
    }));
    let options = Options {
        limit: settings.limit,
        fuzzy: settings.fuzzy,
    };
    app.manage(Bar::start(options, settings.history, &mut notices));

    let window = create_window(app, &mut notices)?;
    // The applications of the Start menu, built in the background (issue
    // #16) and merged into the results. Without it the launcher searches
    // files as before, so no notice.
    let catalog = match CatalogHandle::start() {
        Ok(catalog) => {
            app.manage(catalog.clone());
            Some(catalog)
        }
        Err(error) => {
            compass_log::warn(&format!("the app catalog cannot start: {error}"));
            None
        }
    };
    let page = window.clone();
    match Searcher::start(
        options,
        move || {
            catalog
                .as_ref()
                .map(CatalogHandle::current)
                .unwrap_or_default()
        },
        move |answer| {
            let _ = match answer {
                Answer::Search(reply) => page.emit("compass://results", reply),
                Answer::Service(reply) => page.emit("compass://service", reply),
            };
        },
    ) {
        Ok(searcher) => {
            app.manage(searcher);
        }
        Err(error) => notices.push(format!("searching is unavailable: {error}")),
    }
    let subclassed = forbid_resizing(&window);
    if let Err(error) = &subclassed {
        notices.push(format!(
            "the window's edges may still resize it, and Alt may swallow the next key: {error}"
        ));
    }
    // Growing over a page laid out ahead needs the subclass (`holds_size`).
    resize::install(&window, subclassed.is_ok());
    let backdrop = windows_version::OsVersion::current().build >= WINDOWS_11_BUILD;
    if backdrop {
        window.set_effects(EffectsBuilder::new().effect(Effect::Acrylic).build())?;
        if let Err(error) = remove_border(&window) {
            compass_log::warn(&format!("cannot remove the window border: {error}"));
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
    if let Some(active) = &active {
        compass_log::info(&format!("hotkey {active} registered"));
    }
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
    tray(app, active.as_deref(), &settings)?;
    sync_autostart(&settings, &mut notices);
    Updates::start(app);

    // The launcher works, with something less than asked for.
    if !notices.is_empty() {
        notify(app, Severity::Warning, None, &notices.join("\n"));
    }
    if !hidden {
        show(app);
    }
    Ok(())
}

/// Create the main window from `tauri.conf.json` (`"create": false` there, so
/// that the browser arguments can be chosen): see `browser_arguments`.
fn create_window(app: &AppHandle, notices: &mut Vec<String>) -> tauri::Result<WebviewWindow> {
    let mut config = app
        .config()
        .app
        .windows
        .iter()
        .find(|window| window.label == "main")
        .expect("tauri.conf.json defines the main window")
        .clone();
    let devtools = std::env::var_os(DEVTOOLS_PORT_VARIABLE);
    let (arguments, problem) = browser_arguments(
        devtools
            .as_deref()
            .map(|port| port.to_string_lossy())
            .as_deref(),
    );
    config.additional_browser_args = Some(arguments);
    notices.extend(problem);
    tauri::WebviewWindowBuilder::from_config(app, &config)?.build()
}

/// The arguments WebView2 starts with: wry's own, no GPU, and DevTools on the
/// port `devtools` names (`COMPASS_UI_DEVTOOLS_PORT`), with the problem to
/// report when it names none.
fn browser_arguments(devtools: Option<&str>) -> (String, Option<String>) {
    let mut arguments = format!("{WRY_BROWSER_ARGUMENTS} {NO_GPU_ARGUMENTS}");
    let mut problem = None;
    if let Some(value) = devtools {
        match value.trim().parse::<u16>() {
            Ok(port) if port != 0 => {
                arguments.push_str(&format!(" --remote-debugging-port={port}"))
            }
            _ => {
                problem = Some(format!(
                    "{DEVTOOLS_PORT_VARIABLE} is not a port ({value:?}); DevTools stay closed."
                ))
            }
        }
    }
    (arguments, problem)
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

fn tray(app: &AppHandle, hotkey: Option<&str>, settings: &Settings) -> tauri::Result<()> {
    // Its text and state follow the update (`update.rs`).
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

/// Start at login when the settings say so, for this user only (an `HKCU`
/// entry, even when the launcher runs elevated), and only for an installed
/// copy (under `%ProgramFiles%` or `%LOCALAPPDATA%\Programs`): a build run
/// from `target` would otherwise register itself at every start. An entry
/// the user switched off in Task Manager stays off.
fn sync_autostart(settings: &Settings, notices: &mut Vec<String>) {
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

/// Open the settings file in its default editor, recreating it from the
/// settings in effect if it was deleted since startup.
fn open_settings(app: &AppHandle) {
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

fn toggle(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let shown = window.is_visible().unwrap_or(false) && window.is_focused().unwrap_or(false);
    if shown {
        hide_window(&window);
    } else {
        show(app);
    }
}

fn show(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    if let Err(error) = place(app, &window) {
        compass_log::warn(&format!("cannot place the window: {error}"));
    }
    set_memory_target(&window, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL);
    if let Some(catalog) = app.try_state::<CatalogHandle>() {
        catalog.refresh_if_stale();
    }
    let _ = window.show();
    let _ = window.set_focus();
    let _ = window.emit("compass://shown", ());
}

/// Hide the window and tell the page, which then stops retrying and drops
/// what it was waiting to do. Takes the window as commands
/// (`WebviewWindow`) and as window events (`Window`) give it.
fn hide_window(window: &(impl Hide + Emitter<tauri::Wry> + Manager<tauri::Wry>)) {
    window.hide_it();
    if let Some(main) = window.get_webview_window("main") {
        set_memory_target(&main, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
    }
    let _ = window.emit("compass://hidden", ());
}

/// Ask WebView2 to keep little memory while the window is hidden (issue #4):
/// the page stays loaded and running, so showing stays instant. Best effort:
/// a runtime without `ICoreWebView2_19` keeps its usual footprint, which is
/// not worth a notification.
fn set_memory_target(window: &WebviewWindow, level: COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL) {
    let _ = window.with_webview(move |webview| {
        // SAFETY: COM calls on the UI thread, where `with_webview` runs.
        let result = unsafe {
            webview
                .controller()
                .CoreWebView2()
                .and_then(|core| core.cast::<ICoreWebView2_19>())
                .and_then(|core| core.SetMemoryUsageTargetLevel(level))
        };
        if let Err(error) = result {
            compass_log::warn(&format!("cannot set the WebView2 memory target: {error}"));
        }
    });
}

trait Hide {
    fn hide_it(&self);
}

impl Hide for WebviewWindow {
    fn hide_it(&self) {
        let _ = self.hide();
    }
}

impl Hide for tauri::Window {
    fn hide_it(&self) {
        let _ = self.hide();
    }
}

/// Put the window on the monitor under the cursor, centred horizontally.
///
/// It is positioned from the taller of its expanded and alert heights, the
/// expanded one with as many rows as that monitor's work area allows, and
/// sized for what it shows now (`WindowView`). So the bar is at the same
/// place in every view, and no view pushes the window off the screen.
fn place(app: &AppHandle, window: &WebviewWindow) -> tauri::Result<()> {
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
    let area_height = f64::from(area.size.height) / scale;
    let expanded_height = layout::expanded_height(layout::fitted_rows(area_height));
    let alert_height = layout::alert_height(area_height);
    let (x, y) = layout::window_position(
        area.position.x,
        area.position.y,
        area.size.width,
        area.size.height,
        physical(WIDTH),
        physical(layout::placement_height(area_height)),
        physical(MARGIN),
    );
    let height = {
        let geometry = app.state::<Mutex<Geometry>>();
        let mut geometry = geometry.lock().unwrap_or_else(|lock| lock.into_inner());
        geometry.expanded_height = expanded_height;
        geometry.alert_height = alert_height;
        geometry.height()
    };
    window.set_position(PhysicalPosition::new(x, y))?;
    // After the move, so the size follows the new monitor's scale; at once,
    // stopping a growth that was under way when the window was hidden.
    resize::set_now(window, height, set_fixed_size)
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
/// The same subclass keeps the window out of menu mode (`opens_menu`).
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
        if SetWindowSubclass(hwnd, Some(window_messages), WINDOW_SUBCLASS, 0) == 0 {
            return Err("SetWindowSubclass failed".into());
        }
    }
    Ok(())
}

/// The id of `window_messages` among the window's subclasses.
const WINDOW_SUBCLASS: usize = 0x436f_6d70; // "Comp"

/// Whether a message would put the window in menu mode: `SC_KEYMENU`, which
/// `DefWindowProc` sends when Alt is pressed and released alone in the window
/// (or with a mnemonic key). The window has no menu, so menu mode only
/// swallowed the next key: an Alt press that reached the shown window, during
/// the Alt+Space hotkey for instance, lost the first character typed (#44).
/// The low four bits of `wparam` are used by the system and ignored.
fn opens_menu(message: u32, wparam: usize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SC_KEYMENU, WM_SYSCOMMAND};
    message == WM_SYSCOMMAND && wparam & 0xFFF0 == SC_KEYMENU as usize
}

/// Answer `HTBORDER` wherever the window would offer to be sized, drop what
/// would enter menu mode, and hold back `WM_SIZE` from wry while the window
/// changes height over a page laid out once (`resize`). This subclass is
/// installed after wry's, so it sees each message first.
unsafe extern "system" fn window_messages(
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
    // Handled: WM_SYSCOMMAND and WM_SIZE handlers return zero.
    if opens_menu(message, wparam) || resize::holds_size(message) {
        return 0;
    }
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
    hide_window(&window);
}

/// Search for what was typed. The answer is the event `compass://results`
/// carrying the same `seq`; a request overtaken by a newer one before it
/// started is never answered.
#[tauri::command]
fn search(searcher: State<'_, Searcher>, text: String, seq: u64, settled: Option<bool>) {
    searcher.submit(seq, text, settled.unwrap_or(false));
}

/// Ask whether the service answers (issue #21). The answer is the event
/// `compass://service` carrying the same `seq`: `{ seq, state: "ok" }`, or
/// `{ seq, state: "down", severity, code, message }`. A probe overtaken by
/// a newer one before it started is never answered, and a waiting search
/// goes first.
#[tauri::command]
fn probe(searcher: State<'_, Searcher>, seq: u64) {
    searcher.probe(seq);
}

/// How long a parse waits for a parent folder's listing it does not have
/// yet; past it the bar has no folder suggestion until the listing arrives.
const FOLDER_WAIT: std::time::Duration = std::time::Duration::from_millis(100);

/// What the bar's parse, completion and history need (issues #60, #62,
/// #63).
struct Bar {
    options: Options,
    home: Option<String>,
    /// `None` when the `history` setting is off: nothing is read or
    /// recorded.
    history: Option<Mutex<History>>,
    /// `None` when its thread cannot start: no folder suggestions.
    folders: Option<Folders>,
}

impl Bar {
    fn start(options: Options, history_on: bool, notices: &mut Vec<String>) -> Self {
        let history = history_on.then(|| match history::default_path() {
            Some(path) => {
                let (history, problem) = History::load(path);
                notices.extend(problem);
                history
            }
            None => {
                compass_log::warn("LOCALAPPDATA is not set: the history is kept in memory only");
                History::empty()
            }
        });
        let folders = Folders::start()
            .inspect_err(|error| {
                compass_log::warn(&format!("folder suggestions are unavailable: {error}"));
            })
            .ok();
        Self {
            options,
            home: search::home(),
            history: history.map(Mutex::new),
            folders,
        }
    }

    /// Record the values a search used, once an action ran on one of its
    /// results (issue #63). Nothing typed is logged, so neither is a failure
    /// to save, beyond the fact.
    fn remember(&self, text: &str) {
        let Some(history) = &self.history else {
            return;
        };
        let context = self.options.context(self.home.as_deref());
        let uses = query_syntax::used_values(&query_syntax::parse(text, &context, false));
        if uses.is_empty() {
            return;
        }
        let mut history = history.lock().unwrap_or_else(|lock| lock.into_inner());
        if let Err(error) = history.record(&uses, unix_now()) {
            compass_log::warn(&format!("cannot save the history: {error}"));
        }
    }

    fn clear_history(&self) {
        if let Some(history) = &self.history {
            let mut history = history.lock().unwrap_or_else(|lock| lock.into_inner());
            match history.clear() {
                Ok(()) => compass_log::info("history cleared"),
                Err(error) => compass_log::warn(&format!("cannot delete the history: {error}")),
            }
        }
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

impl Sources for Bar {
    fn recent(&self, key: &str) -> Vec<String> {
        match &self.history {
            Some(history) => history
                .lock()
                .unwrap_or_else(|lock| lock.into_inner())
                .ranked(key, unix_now()),
            None => Vec::new(),
        }
    }

    fn subfolders(&self, parent: &str) -> Option<Vec<String>> {
        self.folders.as_ref()?.subfolders(parent, FOLDER_WAIT)
    }
}

/// Read the flags out of what is typed (`query_syntax`), with the
/// completion of its last word. Asynchronous: listing a folder for `:in`
/// may wait up to `FOLDER_WAIT`, never on the UI thread.
#[tauri::command]
async fn parse(bar: State<'_, Bar>, text: String, settled: bool) -> Result<View, String> {
    let context = bar.options.context(bar.home.as_deref());
    let parsed = query_syntax::parse(&text, &context, settled);
    let completion = completion::complete(&text, bar.home.as_deref(), bar.inner());
    Ok(View::new(&text, parsed, completion))
}

/// Show the results or the alert below the bar, or the bar alone. The top
/// stays where `place` put it, and the window grows or shrinks to the view
/// (`resize`).
#[tauri::command]
fn set_view(
    window: WebviewWindow,
    geometry: State<'_, Mutex<Geometry>>,
    view: WindowView,
) -> Result<(), String> {
    let height = {
        let mut geometry = geometry.lock().unwrap_or_else(|lock| lock.into_inner());
        if geometry.view == view {
            return Ok(());
        }
        geometry.view = view;
        geometry.height()
    };
    resize::set_height(&window, height, set_fixed_size).map_err(|error| error.to_string())
}

/// Run an action on a result: hide the window when it worked, else give
/// the page the reason to show. The action runs on a blocking thread: the
/// shell can be slow, and "Open with" is a dialog that stays open.
async fn act(
    window: WebviewWindow,
    action: fn(&str) -> anyhow::Result<()>,
    path: String,
    query: Option<String>,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || action(&path))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| {
            let message = format!("{error:#}");
            compass_log::write(Severity::Error, Some(code::ACTION_FAILED), &message);
            message
        })?;
    hide_window(&window);
    // The values the search used, for completion (issue #63).
    if let Some(query) = query {
        let app = window.app_handle().clone();
        tauri::async_runtime::spawn_blocking(move || app.state::<Bar>().remember(&query));
    }
    Ok(())
}

#[tauri::command]
async fn open(window: WebviewWindow, path: String, query: Option<String>) -> Result<(), String> {
    act(window, actions::open, path, query).await
}

#[tauri::command]
async fn reveal(window: WebviewWindow, path: String, query: Option<String>) -> Result<(), String> {
    let path = match app_program(&window, &path) {
        AppProgram::NotAnApp => path,
        AppProgram::Program(program) => program,
        AppProgram::None(name) => {
            return Err(format!(
                "{name} is an app from the Microsoft Store or Windows: it has no folder to show."
            ))
        }
        AppProgram::Unknown => {
            return Err("This app is no longer in the Start menu.".into());
        }
    };
    act(window, actions::reveal, path, query).await
}

#[tauri::command]
async fn copy_path(
    window: WebviewWindow,
    path: String,
    query: Option<String>,
) -> Result<(), String> {
    // A packaged app's path is the one it is started by.
    let path = match app_program(&window, &path) {
        AppProgram::Program(program) => program,
        _ => path,
    };
    act(window, actions::copy_path, path, query).await
}

/// What an app row's "Open folder" and "Copy path" act on.
enum AppProgram {
    /// A file's row: its own path.
    NotAnApp,
    /// A desktop app's program.
    Program(String),
    /// A packaged app, by name: no file to show.
    None(String),
    /// Not in the catalog any more.
    Unknown,
}

fn app_program(window: &WebviewWindow, path: &str) -> AppProgram {
    if !actions::is_app(path) {
        return AppProgram::NotAnApp;
    }
    let Some(catalog) = window.try_state::<CatalogHandle>() else {
        return AppProgram::Unknown;
    };
    let catalog = catalog.current();
    let launch_name = &path[crate::search::APPS_FOLDER.len()..];
    match catalog.by_launch_name(launch_name) {
        Some(app) => match app.program() {
            Some(program) => AppProgram::Program(program.to_owned()),
            None => AppProgram::None(app.name.clone()),
        },
        None => AppProgram::Unknown,
    }
}

/// The footer's gear: settings have no window of their own yet.
#[tauri::command(rename = "open_settings")]
fn open_settings_file(app: AppHandle) {
    open_settings(&app);
}

#[tauri::command]
fn appearance(appearance: tauri::State<'_, Appearance>) -> Appearance {
    *appearance
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULT: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
         --autoplay-policy=no-user-gesture-required --disable-gpu";

    #[test]
    fn wry_arguments_are_kept_and_the_gpu_is_off() {
        assert_eq!(browser_arguments(None), (DEFAULT.to_string(), None));
    }

    #[test]
    fn a_devtools_port_is_added() {
        assert_eq!(
            browser_arguments(Some(" 9333 ")),
            (format!("{DEFAULT} --remote-debugging-port=9333"), None)
        );
    }

    #[test]
    fn only_the_key_menu_command_is_dropped() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SC_CLOSE, SC_KEYMENU, SC_MOVE, WM_KEYUP, WM_SYSCOMMAND, WM_SYSKEYUP,
        };
        let key_menu = SC_KEYMENU as usize;
        // The system's low bits, as in a real lone Alt tap, change nothing.
        assert!(opens_menu(WM_SYSCOMMAND, key_menu));
        assert!(opens_menu(WM_SYSCOMMAND, key_menu | 0x2));
        // Alt+F4 and the other commands keep working.
        assert!(!opens_menu(WM_SYSCOMMAND, SC_CLOSE as usize));
        assert!(!opens_menu(WM_SYSCOMMAND, SC_MOVE as usize | 0x2));
        // The keys themselves still reach the page.
        assert!(!opens_menu(WM_SYSKEYUP, key_menu));
        assert!(!opens_menu(WM_KEYUP, key_menu));
    }

    #[test]
    fn a_devtools_port_must_be_a_port() {
        for value in ["", "0", "65536", "-1", "port"] {
            let (arguments, problem) = browser_arguments(Some(value));
            assert_eq!(arguments, DEFAULT, "{value:?}");
            assert!(problem.is_some(), "{value:?}");
        }
    }

    /// The service removes the launcher's startup entry, executable and
    /// WebView2 data by these names, the installer's shortcut carries the
    /// identifier as the AppUserModelID that notifications are attributed to,
    /// and the CLI finds the setup program's Installed apps entry by the
    /// product name.
    #[test]
    fn the_shared_names_are_the_launchers() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(
            config["productName"].as_str(),
            Some(compass_service::SETUP_PRODUCT_NAME)
        );
        assert_eq!(
            config["identifier"].as_str(),
            Some(compass_service::startup::LAUNCHER_ID)
        );
        assert_eq!(
            config["mainBinaryName"]
                .as_str()
                .map(|name| format!("{name}.exe")),
            Some(compass_service::startup::LAUNCHER_EXECUTABLE.to_owned())
        );
    }
}
