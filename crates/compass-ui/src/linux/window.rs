use gdkx11::X11Window;
use gtk::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::utils::config::WindowConfig;
use tauri::{AppHandle, Monitor, WebviewWindow};

type SetFixedSize = fn(&WebviewWindow, f64) -> tauri::Result<()>;

// Whether this showing of the bar has had the focus: only then can it lose it.
static FOCUSED: AtomicBool = AtomicBool::new(false);

pub fn create(app: &AppHandle, mut config: WindowConfig) -> tauri::Result<WebviewWindow> {
    // GTK never gives the keyboard to a window that was made not to take it.
    config.focus = true;
    let window = tauri::WebviewWindowBuilder::from_config(app, &config)?
        .disable_drag_drop_handler()
        .build()?;
    // The launcher takes no drops: WebKit would open a file dropped on the page.
    window.with_webview(|webview| webview.inner().drag_dest_unset())?;
    Ok(window)
}

pub fn install(window: &WebviewWindow) -> tauri::Result<bool> {
    if !window.gtk_window()?.display().is::<gdkx11::X11Display>() {
        compass_log::warn(
            "window: this is no X11 display, so the desktop decides where the bar opens and whether it gets the keyboard",
        );
    }
    Ok(false)
}

// On Wayland the pointer is known only while it is over an X11 window.
pub fn monitor(app: &AppHandle, window: &WebviewWindow) -> tauri::Result<Option<Monitor>> {
    if is_wayland_session() && window.available_monitors()?.len() > 1 {
        if let Some(primary) = window.primary_monitor()? {
            return Ok(Some(primary));
        }
    }
    let cursor = app.cursor_position()?;
    match app.monitor_from_point(cursor.x, cursor.y)? {
        Some(monitor) => Ok(Some(monitor)),
        None => window.primary_monitor(),
    }
}

fn is_wayland_session() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|display| !display.is_empty())
}

pub fn left_behind(focused: bool) -> bool {
    if focused {
        FOCUSED.store(true, Ordering::SeqCst);
        false
    } else {
        FOCUSED.swap(false, Ordering::SeqCst)
    }
}

pub fn present(_app: &AppHandle, window: &WebviewWindow) {
    FOCUSED.store(window.is_focused().unwrap_or(false), Ordering::SeqCst);
    let Ok(gtk_window) = window.gtk_window() else {
        return;
    };
    gtk_window.set_focus_on_map(true);
    gtk_window.realize();
    // Without the time of a user's action the window manager may keep the focus from it.
    let now = gtk_window
        .window()
        .and_then(|window| window.downcast::<X11Window>().ok())
        .map_or(gtk::gdk::ffi::GDK_CURRENT_TIME as u32, |window| {
            let now = gdkx11::functions::x11_get_server_time(&window);
            window.set_user_time(now);
            now
        });
    gtk_window.show_all();
    gtk_window.present_with_time(now);
}

pub fn hide(window: &WebviewWindow) -> tauri::Result<()> {
    FOCUSED.store(false, Ordering::SeqCst);
    window.hide()
}

pub fn left_foreground(window: &WebviewWindow) -> bool {
    !window.is_focused().unwrap_or(true)
}

pub fn set_height(
    window: &WebviewWindow,
    height: f64,
    set_fixed_size: SetFixedSize,
) -> tauri::Result<()> {
    set_fixed_size(window, height)
}

pub fn set_now(
    window: &WebviewWindow,
    height: f64,
    set_fixed_size: SetFixedSize,
) -> tauri::Result<()> {
    set_fixed_size(window, height)
}
