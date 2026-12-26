use super::{scope, ui_thread};
use gdkx11::X11Window;
use gtk::gdk::ModifierType;
use gtk::glib::Propagation;
use gtk::prelude::*;
use gtk::ApplicationWindow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tauri::utils::config::WindowConfig;
use tauri::{AppHandle, Emitter, Monitor, WebviewWindow};

const NOW_UNKNOWN: u32 = 0;

// GNOME leaves behind a program whose start is older than the closing of the bar, which
// it takes for something newer that the user did.
const CLOSING: Duration = Duration::from_millis(50);

thread_local! {
    static BAR: RefCell<Option<ApplicationWindow>> = const { RefCell::new(None) };
}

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
    let bar = window.gtk_window()?;
    let is_x11 = bar.display().is::<gdkx11::X11Display>();
    tell_super(window, &bar);
    BAR.with(|slot| *slot.borrow_mut() = Some(bar));
    if !is_x11 {
        compass_log::warn(
            "window: this is no X11 display, so the desktop decides where the bar opens and whether it gets the keyboard",
        );
    }
    Ok(false)
}

// Told before GTK hands the key itself to the page, which cannot see that Super is held.
fn tell_super(window: &WebviewWindow, bar: &ApplicationWindow) {
    let held = Rc::new(Cell::new(false));
    let tell = {
        let window = window.clone();
        move |state: ModifierType| {
            let now = state.intersects(ModifierType::SUPER_MASK | ModifierType::MOD4_MASK);
            if held.replace(now) != now {
                let _ = window.emit("compass://super", now);
            }
            Propagation::Proceed
        }
    };
    let tell_release = tell.clone();
    bar.connect_key_press_event(move |_, key| tell(key.state()));
    bar.connect_key_release_event(move |_, key| tell_release(key.state()));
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
    bring_up();
}

fn bar() -> Option<ApplicationWindow> {
    BAR.with(|slot| slot.borrow().clone())
}

fn bring_up() {
    let Some(bar) = bar() else {
        return;
    };
    bar.set_focus_on_map(true);
    bar.realize();
    let now = match x11_window(&bar) {
        Some(own) => {
            let now = gdkx11::functions::x11_get_server_time(&own);
            // Without the time of a user's action the window manager may keep the focus from it.
            own.set_user_time(now);
            now
        }
        None => NOW_UNKNOWN,
    };
    bar.show_all();
    bar.present_with_time(now);
}

fn x11_window(bar: &ApplicationWindow) -> Option<X11Window> {
    bar.window()?.downcast().ok()
}

// For a worker thread. The page is not told that the bar is closed until what was started has
// started: when it did not, the bar is back as it was and says why.
pub fn aside<T>(start: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    let place = ui_thread::ask(|| {
        FOCUSED.store(false, Ordering::SeqCst);
        let bar = bar()?;
        let place = bar.position();
        bar.hide();
        Some(place)
    })
    .map_err(anyhow::Error::msg)?;
    std::thread::sleep(CLOSING);
    let started = start();
    if started.is_err() {
        let _ = ui_thread::ask(move || {
            if let (Some(bar), Some((left, top))) = (bar(), place) {
                bar.move_(left, top);
            }
            bring_up();
        });
    }
    started
}

// What a program started now needs to come to the front. On the UI thread only.
pub fn launch_context() -> Option<gtk::gdk::AppLaunchContext> {
    let bar = bar()?;
    let context = bar.display().app_launch_context()?;
    let now = x11_window(&bar).map_or(NOW_UNKNOWN, |own| {
        gdkx11::functions::x11_get_server_time(&own)
    });
    context.set_timestamp(now);
    scope::give_to_launched(&context);
    Some(context)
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
