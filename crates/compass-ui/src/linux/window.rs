use super::{drag, focus, scope, ui_thread};
use crate::shell::{self, Showing};
use gdkx11::X11Window;
use gtk::gdk::keys::Key;
use gtk::gdk::{EventKey, Keymap, ModifierType};
use gtk::glib::{self, ControlFlow, Propagation};
use gtk::prelude::*;
use gtk::ApplicationWindow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tauri::utils::config::WindowConfig;
use tauri::{AppHandle, Emitter, Manager, Monitor, WebviewWindow};

const NOW_UNKNOWN: u32 = 0;

// GNOME leaves behind a program whose start is older than the closing of the bar, which
// it takes for something newer that the user did.
const CLOSING: Duration = Duration::from_millis(50);

const FOCUS_CHECK: Duration = Duration::from_millis(100);

thread_local! {
    static BAR: RefCell<Option<Bar>> = const { RefCell::new(None) };
    static ASIDE: Cell<bool> = const { Cell::new(false) };
}

#[derive(Clone)]
struct Bar {
    app: AppHandle,
    window: ApplicationWindow,
}

const CHORD_MASK: ModifierType = ModifierType::CONTROL_MASK
    .union(ModifierType::MOD1_MASK)
    .union(ModifierType::SUPER_MASK)
    .union(ModifierType::MOD4_MASK);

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
    drag::install(&bar);
    let app = window.app_handle().clone();
    BAR.with(|slot| *slot.borrow_mut() = Some(Bar { app, window: bar }));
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
    let window = window.clone();
    let told = RefCell::new(None);
    bar.connect_key_press_event(move |bar, key| {
        if key.state().intersects(CHORD_MASK) && !key.is_modifier() {
            let types = character_of(bar, key);
            if told.replace(types.clone()) != types {
                let _ = window.emit("compass://types", types);
            }
        }
        tell(key.state())
    });
    bar.connect_key_release_event(move |_, key| tell_release(key.state()));
}

// What the key types by itself: a shortcut of the desktop goes to the key that types its character,
// wherever that is on this keyboard. Empty for a key that waits for another, such as an accent.
fn character_of(bar: &ApplicationWindow, key: &EventKey) -> Option<String> {
    let keymap = Keymap::for_display(&bar.display())?;
    let (value, ..) = keymap.translate_keyboard_state(
        key.hardware_keycode().into(),
        ModifierType::empty(),
        key.group().into(),
    )?;
    let character = Key::from(value).to_unicode();
    Some(character.map(String::from).unwrap_or_default())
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

pub fn is_wayland_session() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|display| !display.is_empty())
}

pub fn left_behind(focused: bool) -> bool {
    if focused {
        FOCUSED.store(true, Ordering::SeqCst);
        return false;
    }
    if is_on_the_bar() == Some(true) {
        watch_the_focus();
        return false;
    }
    FOCUSED.swap(false, Ordering::SeqCst)
}

// Once GTK has reported a loss that was none, it does not report the real one that may follow.
fn watch_the_focus() {
    glib::timeout_add_local(FOCUS_CHECK, || {
        let Some(Bar { app, window }) = bar() else {
            return ControlFlow::Break;
        };
        if window.is_active() || !FOCUSED.load(Ordering::SeqCst) {
            return ControlFlow::Break;
        }
        if is_on_the_bar() == Some(true) {
            return ControlFlow::Continue;
        }
        FOCUSED.store(false, Ordering::SeqCst);
        shell::close_when_left(&app);
        ControlFlow::Break
    });
}

// None on Wayland, where a held key takes the focus from nobody and GTK is right.
fn is_on_the_bar() -> Option<bool> {
    if is_wayland_session() {
        return None;
    }
    focus::is_on(&bar()?.window)
}

// During a drag the desktop may have given the keys to what is under the pointer.
pub fn is_in_use(window: &WebviewWindow) -> bool {
    drag::carrying() || is_on_the_bar().unwrap_or_else(|| window.is_focused().unwrap_or(false))
}

pub fn present(_app: &AppHandle, window: &WebviewWindow) {
    ASIDE.set(false);
    FOCUSED.store(window.is_focused().unwrap_or(false), Ordering::SeqCst);
    bring_up();
}

pub fn shown_bar() -> Option<ApplicationWindow> {
    bar().map(|bar| bar.window).filter(|bar| bar.is_visible())
}

fn bar() -> Option<Bar> {
    BAR.with(|slot| slot.borrow().clone())
}

fn bring_up() {
    let Some(Bar { window: bar, .. }) = bar() else {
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

pub fn x11_window(bar: &ApplicationWindow) -> Option<X11Window> {
    bar.window()?.downcast().ok()
}

// For a worker thread. The page is not told that the bar is closed until what was started has
// started: when it did not, the bar is back as it was and says why. A bar shown or closed
// meanwhile is another showing, and is left alone.
pub fn aside<T>(showing: Showing, start: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    let place = ui_thread::ask(move || put_aside(showing)).map_err(anyhow::Error::msg)?;
    wait_for_closing();
    let started = start();
    if let Some(place) = place {
        let has_started = started.is_ok();
        let ended = ui_thread::ask(move || end_aside(showing, place, has_started));
        if let Err(error) = ended {
            compass_log::warn(&format!("the bar is not updated after an action: {error}"));
        }
    }
    started
}

pub fn wait_for_closing() {
    std::thread::sleep(CLOSING);
}

fn put_aside(showing: Showing) -> Option<(i32, i32)> {
    let Bar { window, .. } = bar()?;
    if !showing.is_current() || !window.is_visible() {
        return None;
    }
    let place = window.position();
    FOCUSED.store(false, Ordering::SeqCst);
    ASIDE.set(true);
    drag::invalidate();
    drag::abandon();
    window.hide();
    Some(place)
}

fn end_aside(showing: Showing, (left, top): (i32, i32), has_started: bool) {
    let Some(Bar { app, window }) = bar().filter(|_| showing.is_current()) else {
        return;
    };
    if has_started {
        close(&app);
        return;
    }
    ASIDE.set(false);
    window.move_(left, top);
    bring_up();
}

// Before the bar is shown again: the page and the settings still take it for open.
pub fn close_aside(app: &AppHandle) {
    if ASIDE.get() {
        close(app);
    }
}

fn close(app: &AppHandle) {
    if let Err(error) = shell::hide_now(app) {
        compass_log::warn(&format!("cannot hide the window: {error}"));
    }
}

// What a program started now needs to come to the front. On the UI thread only.
pub fn launch_context() -> Option<gtk::gdk::AppLaunchContext> {
    let Bar { window: bar, .. } = bar()?;
    let context = bar.display().app_launch_context()?;
    let now = x11_window(&bar).map_or(NOW_UNKNOWN, |own| {
        gdkx11::functions::x11_get_server_time(&own)
    });
    context.set_timestamp(now);
    scope::give_to_launched(&context);
    Some(context)
}

// At once, as it is shown: Tauri's own hide waits in a queue and would undo a show made after it.
pub fn hide(window: &WebviewWindow) -> tauri::Result<()> {
    FOCUSED.store(false, Ordering::SeqCst);
    ASIDE.set(false);
    drag::abandon();
    match bar() {
        Some(bar) => bar.window.hide(),
        None => window.hide()?,
    }
    Ok(())
}

pub fn left_foreground(window: &WebviewWindow) -> bool {
    !is_on_the_bar().unwrap_or_else(|| window.is_focused().unwrap_or(true))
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
