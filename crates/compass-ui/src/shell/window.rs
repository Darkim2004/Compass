use super::change_look;
use super::preferences::{HotkeyGate, SettingsWorker};
use crate::catalog::discover::CatalogHandle;
use crate::drag;
use crate::fade;
use crate::layout::{self, BAR_HEIGHT, MARGIN, WIDTH};
use crate::resize;
use crate::update::HideClaim;
use compass_log::Recurring;
use serde::Deserialize;
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::time::Duration;
use tauri::{AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, State, WebviewWindow};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2Controller4, ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL,
    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
};
use windows::core::Interface;

const DEVTOOLS_PORT_VARIABLE: &str = "COMPASS_UI_DEVTOOLS_PORT";
const STAY_OPEN_VARIABLE: &str = "COMPASS_UI_STAY_OPEN";
// wry's default arguments, which an explicit list replaces.
const WRY_BROWSER_ARGUMENTS: &str =
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
     --autoplay-policy=no-user-gesture-required";
const NO_GPU_ARGUMENTS: &str = "--disable-gpu";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub(super) enum WindowView {
    Bar,
    Results,
    Settings,
    Alert,
}

pub(super) struct Geometry {
    pub(super) view: WindowView,
    pub(super) expanded_height: f64,
    pub(super) alert_height: f64,
}

impl Geometry {
    fn height(&self) -> f64 {
        match self.view {
            WindowView::Bar => BAR_HEIGHT,
            WindowView::Results | WindowView::Settings => self.expanded_height,
            WindowView::Alert => self.alert_height,
        }
    }
}

pub(super) fn stay_open() -> bool {
    std::env::var_os(STAY_OPEN_VARIABLE).is_some()
}

pub(super) fn create_window(app: &AppHandle) -> tauri::Result<WebviewWindow> {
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
    if let Some(problem) = problem {
        compass_log::warn(&problem);
    }
    // Without the loop's drop target and the page's, a drop on the launcher is
    // refused, the launcher's own drags included.
    let window = tauri::WebviewWindowBuilder::from_config(app, &config)?
        .drag_and_drop(false)
        .build()?;
    refuse_drops(&window);
    Ok(window)
}

fn refuse_drops(window: &WebviewWindow) {
    let _ = window.with_webview(|webview| {
        // SAFETY: COM calls on the UI thread, where `with_webview` runs.
        let result = unsafe {
            webview
                .controller()
                .cast::<ICoreWebView2Controller4>()
                .and_then(|controller| controller.SetAllowExternalDrop(false))
        };
        if let Err(error) = result {
            compass_log::warn(&format!(
                "files dropped on the window are not refused: {error}"
            ));
        }
    });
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

pub(super) fn toggle(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let shown = window.is_visible().unwrap_or(false) && window.is_focused().unwrap_or(false);
    if shown {
        hide_window(app);
    } else {
        show(app);
    }
}

pub(super) fn show(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    drag::invalidate();
    log_once(&PLACE, "cannot place the window", place(app, &window));
    set_memory_target(&window, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL);
    if let Some(catalog) = app.try_state::<CatalogHandle>() {
        catalog.refresh_if_stale();
    }
    let fade = fade::prepare(&window);
    let _ = window.show();
    let _ = window.set_focus();
    if let Some(fade) = fade {
        fade::start(app, fade);
    }
    change_look(app, |look, today| look.refresh(today));
    let _ = window.emit("compass://shown", ());
    if let Some(worker) = app.try_state::<SettingsWorker>() {
        worker.shown();
    }
}

pub(crate) fn hide_for_install(app: &AppHandle, patience: Duration) -> Result<(), String> {
    let claim = Arc::new(HideClaim::default());
    let (done, hidden) = mpsc::sync_channel(1);
    let (handle, callback_claim) = (app.clone(), Arc::clone(&claim));
    app.run_on_main_thread(move || {
        if callback_claim.claim() {
            let _ = done.send(hide_now(&handle));
        }
    })
    .map_err(|error| format!("the window could not be reached: {error}"))?;
    await_hide(&claim, &hidden, Some(patience))
}

fn await_hide(
    claim: &HideClaim,
    hidden: &mpsc::Receiver<Result<(), String>>,
    patience: Option<Duration>,
) -> Result<(), String> {
    if let Some(answer) = patience.and_then(|patience| hidden.recv_timeout(patience).ok()) {
        return answer;
    }
    if claim.cancel() {
        return Err("the window did not respond".into());
    }
    // The UI thread claimed the hide before the cancel: it is under way.
    hidden
        .recv()
        .unwrap_or_else(|_| Err("the window did not confirm the hide".into()))
}

pub(super) fn hide_window(app: &AppHandle) {
    let handle = app.clone();
    // On the UI thread, so it never interleaves with a show or a fade step.
    let _ = app.run_on_main_thread(move || {
        log_once(&HIDE, "cannot hide the window", hide_now(&handle));
    });
}

fn hide_now(app: &AppHandle) -> Result<(), String> {
    let window = app.get_webview_window("main").ok_or("the window is gone")?;
    fade::hide(&window).map_err(|error| error.to_string())?;
    drag::invalidate();
    app.state::<HotkeyGate>().hidden();
    if let Some(worker) = app.try_state::<SettingsWorker>() {
        worker.hidden();
    }
    set_memory_target(&window, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
    let _ = window.emit("compass://hidden", ());
    Ok(())
}

/// Hides the window after a drag, unless it was hidden or shown since: after a
/// drop always, otherwise only when another window has taken the foreground.
pub(super) fn hide_after_drag(app: &AppHandle, epoch: u64, dropped: bool) {
    let handle = app.clone();
    // On the UI thread, where every show and hide runs.
    let _ = app.run_on_main_thread(move || {
        let Some(window) = handle.get_webview_window("main") else {
            return;
        };
        let left = !stay_open() && window.hwnd().is_ok_and(|hwnd| !drag::in_foreground(hwnd.0));
        if drag::epoch() == epoch && (dropped || left) {
            log_once(&HIDE, "cannot hide the window", hide_now(&handle));
        }
    });
}

pub(super) fn allow_dragging(window: &WebviewWindow) -> Result<(), String> {
    drag::install(window.hwnd().map_err(|error| error.to_string())?.0)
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
        log_once(
            &MEMORY_TARGET,
            "cannot set the WebView2 memory target",
            result,
        );
    });
}

static PLACE: Mutex<Recurring> = Mutex::new(Recurring::new());
static HIDE: Mutex<Recurring> = Mutex::new(Recurring::new());
static MEMORY_TARGET: Mutex<Recurring> = Mutex::new(Recurring::new());

fn log_once<E: std::fmt::Display>(state: &Mutex<Recurring>, what: &str, outcome: Result<(), E>) {
    let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
    match outcome {
        Ok(()) => {
            state.recovered();
        }
        Err(error) => {
            let line = format!("{what}: {error}");
            if state.failed(&line) {
                compass_log::warn(&line);
            }
        }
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

pub(super) fn forbid_resizing(window: &WebviewWindow) -> Result<(), String> {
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
    fade::keep_layered(message, wparam, lparam);
    // SAFETY: forwarding the message unchanged to the next handler.
    let result = unsafe { DefSubclassProc(hwnd, message, wparam, lparam) };
    if message == WM_NCHITTEST && (HTLEFT as isize..=HTBOTTOMRIGHT as isize).contains(&result) {
        return HTBORDER as isize;
    }
    result
}

pub(super) fn remove_border(window: &WebviewWindow) -> Result<(), String> {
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
pub(super) fn set_view(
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

#[cfg(test)]
mod tests;
