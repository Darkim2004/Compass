use super::{drag, fade, resize};
use crate::layout::Surface;
use crate::shell::log_once;
use compass_log::Recurring;
use std::sync::Mutex;
use tauri::utils::config::WindowConfig;
use tauri::window::{Effect, EffectsBuilder};
use tauri::{AppHandle, Monitor, PhysicalPosition, PhysicalRect, WebviewWindow};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2Controller4, ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL,
    COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
};
use windows::core::Interface;

pub use super::resize::set_height;

pub fn settle(
    window: &WebviewWindow,
    place: PhysicalPosition<i32>,
    _area: &PhysicalRect<i32, u32>,
    _tallest: f64,
    height: f64,
    set_fixed_size: fn(&WebviewWindow, f64) -> tauri::Result<()>,
) -> tauri::Result<()> {
    window.set_position(place)?;
    // After the move, so the size follows the new monitor's scale.
    resize::set_now(window, height, set_fixed_size)
}

// Only Linux keeps the window taller than the page shows.

pub fn presented() {}

pub fn surface() -> Surface {
    Surface {
        tall: false,
        side: 0.0,
        top: 0.0,
        height: 0.0,
        animate: false,
        serial: 0,
    }
}

pub fn surface_painted(_serial: u32, _sequence: u32, _height: f64) {}

const DEVTOOLS_PORT_VARIABLE: &str = "COMPASS_UI_DEVTOOLS_PORT";
// wry's default arguments, which an explicit list replaces.
const WRY_BROWSER_ARGUMENTS: &str =
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
     --autoplay-policy=no-user-gesture-required";
const NO_GPU_ARGUMENTS: &str = "--disable-gpu";

const WINDOWS_11_BUILD: u32 = 22000;

static MEMORY_TARGET: Mutex<Recurring> = Mutex::new(Recurring::new());

pub fn create(app: &AppHandle, mut config: WindowConfig) -> tauri::Result<WebviewWindow> {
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

pub fn install(window: &WebviewWindow) -> tauri::Result<bool> {
    let subclassed = forbid_resizing(window);
    if let Err(error) = &subclassed {
        compass_log::warn(&format!(
            "the window's edges may still resize it, and Alt may swallow the next key: {error}"
        ));
    }
    resize::install(window, subclassed.is_ok());
    if subclassed.is_ok() {
        fade::install();
    }
    if let Err(error) = allow_dragging(window) {
        compass_log::warn(&format!("results cannot be dragged: {error}"));
    }
    let backdrop = windows_version::OsVersion::current().build >= WINDOWS_11_BUILD;
    if backdrop {
        window.set_effects(EffectsBuilder::new().effect(Effect::Acrylic).build())?;
        if let Err(error) = remove_border(window) {
            compass_log::warn(&format!("cannot remove the window border: {error}"));
        }
    }
    Ok(backdrop)
}

pub fn monitor(app: &AppHandle, window: &WebviewWindow) -> tauri::Result<Option<Monitor>> {
    let cursor = app.cursor_position()?;
    match app.monitor_from_point(cursor.x, cursor.y)? {
        Some(monitor) => Ok(Some(monitor)),
        None => window.primary_monitor(),
    }
}

pub fn work_area(monitor: &Monitor) -> PhysicalRect<i32, u32> {
    *monitor.work_area()
}

pub fn scale(monitor: &Monitor) -> f64 {
    monitor.scale_factor()
}

pub fn left_behind(focused: bool) -> bool {
    !focused
}

pub fn present(app: &AppHandle, window: &WebviewWindow) {
    set_memory_target(window, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL);
    let fade = fade::prepare(window);
    let _ = window.show();
    let _ = window.set_focus();
    if let Some(fade) = fade {
        fade::start(app, fade);
    }
}

pub fn hide(window: &WebviewWindow) -> tauri::Result<()> {
    fade::hide(window)?;
    set_memory_target(window, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
    Ok(())
}

pub fn is_in_use(window: &WebviewWindow) -> bool {
    window.is_focused().unwrap_or(false)
}

pub fn left_foreground(window: &WebviewWindow) -> bool {
    window.hwnd().is_ok_and(|hwnd| !drag::in_foreground(hwnd.0))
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

fn allow_dragging(window: &WebviewWindow) -> Result<(), String> {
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
    fade::keep_layered(message, wparam, lparam);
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

#[cfg(test)]
mod tests;
