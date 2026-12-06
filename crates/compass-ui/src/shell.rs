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

const HIDDEN_ARGUMENT: &str = compass_service::startup::HIDDEN_ARGUMENT;
const WINDOWS_11_BUILD: u32 = 22000;
const STAY_OPEN_VARIABLE: &str = "COMPASS_UI_STAY_OPEN";
const DEVTOOLS_PORT_VARIABLE: &str = "COMPASS_UI_DEVTOOLS_PORT";
// wry's default arguments, which an explicit list replaces.
const WRY_BROWSER_ARGUMENTS: &str =
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
     --autoplay-policy=no-user-gesture-required";
const NO_GPU_ARGUMENTS: &str = "--disable-gpu";

#[derive(Clone, Copy, Serialize)]
struct Appearance {
    theme: Option<&'static str>,
    backdrop: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WindowView {
    Bar,
    Results,
    Alert,
}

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

struct SettingsFile {
    path: std::path::PathBuf,
    settings: Settings,
}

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
        .plugin(tauri_plugin_updater::Builder::new().build())
        // Asynchronous: a synchronous handler runs on the UI thread, where a slow
        // shell extension would freeze typing.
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

    if !notices.is_empty() {
        notify(app, Severity::Warning, None, &notices.join("\n"));
    }
    if !hidden {
        show(app);
    }
    Ok(())
}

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
    let bytes = SIZES
        .iter()
        .find(|(size, _)| *size >= wanted)
        .unwrap_or(&SIZES[SIZES.len() - 1])
        .1;
    tauri::image::Image::from_bytes(bytes)
}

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

fn hide_window(window: &(impl Hide + Emitter<tauri::Wry> + Manager<tauri::Wry>)) {
    window.hide_it();
    if let Some(main) = window.get_webview_window("main") {
        set_memory_target(&main, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
    }
    let _ = window.emit("compass://hidden", ());
}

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
    // After the move, so the size follows the new monitor's scale.
    resize::set_now(window, height, set_fixed_size)
}

fn set_fixed_size(window: &WebviewWindow, height: f64) -> tauri::Result<()> {
    let size = LogicalSize::new(WIDTH, height);
    window.set_min_size(None::<LogicalSize<f64>>)?;
    window.set_max_size(None::<LogicalSize<f64>>)?;
    window.set_size(size)?;
    window.set_min_size(Some(size))?;
    window.set_max_size(Some(size))?;
    Ok(())
}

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

const WINDOW_SUBCLASS: usize = 0x436f_6d70;

fn opens_menu(message: u32, wparam: usize) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SC_KEYMENU, WM_SYSCOMMAND};
    message == WM_SYSCOMMAND && wparam & 0xFFF0 == SC_KEYMENU as usize
}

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
    // Handled: the WM_SYSCOMMAND and WM_SIZE handlers return zero.
    if opens_menu(message, wparam) || resize::holds_size(message) {
        return 0;
    }
    // SAFETY: forwarding the message unchanged to the next handler.
    let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
    if message == WM_NCHITTEST && (HTLEFT as isize..=HTBOTTOMRIGHT as isize).contains(&result) {
        return HTBORDER as isize;
    }
    result
}

fn remove_border(window: &WebviewWindow) -> Result<(), String> {
    use windows_sys::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_COLOR_NONE,
    };
    let hwnd = window.hwnd().map_err(|error| error.to_string())?;
    let colour: u32 = DWMWA_COLOR_NONE;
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

#[tauri::command]
fn search(searcher: State<'_, Searcher>, text: String, seq: u64, settled: Option<bool>) {
    searcher.submit(seq, text, settled.unwrap_or(false));
}

#[tauri::command]
fn probe(searcher: State<'_, Searcher>, seq: u64) {
    searcher.probe(seq);
}

const FOLDER_WAIT: std::time::Duration = std::time::Duration::from_millis(100);

struct Bar {
    options: Options,
    home: Option<String>,
    history: Option<Mutex<History>>,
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

#[tauri::command]
async fn parse(bar: State<'_, Bar>, text: String, settled: bool) -> Result<View, String> {
    let context = bar.options.context(bar.home.as_deref());
    let parsed = query_syntax::parse(&text, &context, settled);
    let completion = completion::complete(&text, bar.home.as_deref(), bar.inner());
    Ok(View::new(&text, parsed, completion))
}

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
        AppProgram::NoProgram(name) => {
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
    let path = match app_program(&window, &path) {
        AppProgram::Program(program) => program,
        _ => path,
    };
    act(window, actions::copy_path, path, query).await
}

enum AppProgram {
    NotAnApp,
    Program(String),
    NoProgram(String),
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
            None => AppProgram::NoProgram(app.name.clone()),
        },
        None => AppProgram::Unknown,
    }
}

#[tauri::command(rename = "open_settings")]
fn open_settings_file(app: AppHandle) {
    open_settings(&app);
}

#[tauri::command]
fn appearance(appearance: tauri::State<'_, Appearance>) -> Appearance {
    *appearance
}

#[cfg(test)]
mod tests;
