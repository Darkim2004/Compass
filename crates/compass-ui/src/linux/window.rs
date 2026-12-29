use super::surface::{Cut, Room};
use super::{blur, drag, environment, focus, kwin, memory, scope, ui_thread};
use crate::layout::{Surface, WIDTH};
use crate::shell::{self, Showing};
use gdkx11::X11Window;
use gtk::cairo::Region;
use gtk::gdk::keys::Key;
use gtk::gdk::{EventKey, Keymap, ModifierType, Rectangle, Screen};
use gtk::glib::{self, ControlFlow, Propagation};
use gtk::prelude::*;
use gtk::ApplicationWindow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tauri::utils::config::WindowConfig;
use tauri::{
    AppHandle, Emitter, Manager, Monitor, PhysicalPosition, PhysicalRect, PhysicalSize,
    WebviewWindow,
};

const NOW_UNKNOWN: u32 = 0;

// GNOME leaves behind a program whose start is older than the closing of the bar, which
// it takes for something newer that the user did.
const CLOSING: Duration = Duration::from_millis(50);

const FOCUS_CHECK: Duration = Duration::from_millis(100);

const UNSCALED_DPI: f64 = 96.0;

thread_local! {
    static BAR: RefCell<Option<Bar>> = const { RefCell::new(None) };
    static ASIDE: Cell<bool> = const { Cell::new(false) };
    static CUT: RefCell<Cut> = const { RefCell::new(Cut::new()) };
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
    // Tauri lets the edges of a resizable window without a frame be dragged.
    config.resizable = false;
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
    if is_x11 {
        blur::ask_for(&bar);
    }
    let app = window.app_handle().clone();
    BAR.with(|slot| *slot.borrow_mut() = Some(Bar { app, window: bar }));
    if !is_x11 {
        compass_log::warn(
            "window: this is no X11 display, so the desktop decides where the bar opens and whether it gets the keyboard",
        );
    }
    // Opaque until a blur is known to be there.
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
    if is_wayland_session() {
        let mut monitors = window.available_monitors()?;
        if monitors.len() > 1 {
            let names = monitors.iter().map(|monitor| monitor.name());
            if let Some(index) = position_of(kwin::active_output().as_ref(), names) {
                return Ok(Some(monitors.swap_remove(index)));
            }
            if let Some(primary) = window.primary_monitor()? {
                return Ok(Some(primary));
            }
        }
    }
    let cursor = app.cursor_position()?;
    match app.monitor_from_point(cursor.x, cursor.y)? {
        Some(monitor) => Ok(Some(monitor)),
        None => window.primary_monitor(),
    }
}

fn position_of<'a>(
    active: Option<&String>,
    mut names: impl Iterator<Item = Option<&'a String>>,
) -> Option<usize> {
    let active = active?;
    names.position(|name| name == Some(active))
}

pub fn work_area(monitor: &Monitor) -> PhysicalRect<i32, u32> {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    if is_wayland_session() && is_plasma(&desktop) {
        let whole = PhysicalRect {
            position: *monitor.position(),
            size: *monitor.size(),
        };
        return as_wide_as(whole, *monitor.work_area());
    }
    *monitor.work_area()
}

// After a change of scale KWin goes on telling X11 programs a work area measured with the old one.
// Its width would put the bar off centre; its height still keeps the rows clear of the panels.
fn as_wide_as(
    monitor: PhysicalRect<i32, u32>,
    area: PhysicalRect<i32, u32>,
) -> PhysicalRect<i32, u32> {
    let bottom =
        |rect: &PhysicalRect<i32, u32>| rect.position.y.saturating_add_unsigned(rect.size.height);
    let top = area.position.y.max(monitor.position.y);
    let height = bottom(&area).min(bottom(&monitor)).saturating_sub(top);
    match u32::try_from(height) {
        Ok(height) if height > 0 => PhysicalRect {
            position: PhysicalPosition::new(monitor.position.x, top),
            size: PhysicalSize::new(monitor.size.width, height),
        },
        _ => monitor,
    }
}

pub fn is_plasma(desktop: &str) -> bool {
    desktop.split(':').any(|name| name == "KDE")
}

pub fn scale(monitor: &Monitor) -> f64 {
    monitor.scale_factor() * page_zoom()
}

// WebKit zooms the page by the DPI of the text, which is how a desktop has X11 programs scale
// themselves by a fraction. GTK's own scale is whole, and is not in it.
pub fn page_zoom() -> f64 {
    gtk::gdk::Screen::default().map_or(1.0, |screen| zoom_at(screen.resolution()))
}

// GDK says -1 when it knows none.
fn zoom_at(dpi: f64) -> f64 {
    if dpi > 0.0 {
        dpi / UNSCALED_DPI
    } else {
        1.0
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

pub fn present(app: &AppHandle, window: &WebviewWindow) {
    close_aside(app);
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
    memory::bar_shown();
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

pub fn is_on_x11() -> bool {
    bar().is_some_and(|bar| x11_window(&bar.window).is_some())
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
    let place = bar_place(&window);
    FOCUSED.store(false, Ordering::SeqCst);
    ASIDE.set(true);
    drag::invalidate();
    drag::abandon();
    window.hide();
    Some(place)
}

fn end_aside(showing: Showing, place: (i32, i32), has_started: bool) {
    let Some(Bar { app, window }) = bar().filter(|_| showing.is_current()) else {
        return;
    };
    if has_started {
        close(&app);
        return;
    }
    ASIDE.set(false);
    put_bar_at(&window, place);
    bring_up();
    // What the page reported while the bar was away was dropped.
    presented();
}

// The page and the settings still take it for open.
fn close_aside(app: &AppHandle) {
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
    environment::give_to_launched(&context);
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
    memory::bar_hidden();
    Ok(())
}

pub fn left_foreground(window: &WebviewWindow) -> bool {
    !is_on_the_bar().unwrap_or_else(|| window.is_focused().unwrap_or(true))
}

pub fn set_height(
    window: &WebviewWindow,
    height: f64,
    _set_fixed_size: SetFixedSize,
) -> tauri::Result<()> {
    let is_shown = window.is_visible().unwrap_or(false);
    change(height, is_shown);
    Ok(())
}

pub fn settle(
    window: &WebviewWindow,
    place: PhysicalPosition<i32>,
    area: &PhysicalRect<i32, u32>,
    tallest: f64,
    height: f64,
    _set_fixed_size: SetFixedSize,
) -> tauri::Result<()> {
    let Some(Bar { window: own, .. }) = bar() else {
        return Ok(());
    };
    let scale = own.scale_factor();
    let zoom = page_zoom();
    let (bar_width, bar_height) = size_at(zoom, tallest);
    let bar = Rectangle::new(place.x / scale, place.y / scale, bar_width, bar_height);
    let area = Rectangle::new(
        area.position.x / scale,
        area.position.y / scale,
        area.size.width as i32 / scale,
        area.size.height as i32 / scale,
    );
    let room = Room::around(&bar, &area, zoom);
    CUT.with_borrow_mut(|cut| cut.reserve(tallest, room));
    change(height, false);
    let (side, above) = bar_offset();
    // It waits in a queue until the bar is shown: a window manager may put a window that opens
    // where its own work area ends, and leaves one that is moved.
    window.set_position(PhysicalPosition::new(
        place.x - side * scale,
        place.y - above * scale,
    ))
}

// The window begins where its shadow does.
fn bar_place(window: &ApplicationWindow) -> (i32, i32) {
    let (left, top) = window.position();
    let (side, above) = bar_offset();
    (left + side, top + above)
}

fn put_bar_at(window: &ApplicationWindow, (left, top): (i32, i32)) {
    let (side, above) = bar_offset();
    window.move_(left - side, top - above);
}

fn bar_offset() -> (i32, i32) {
    offset_at(page_zoom(), CUT.with_borrow(Cut::room))
}

// The page is told again: it could not report a height painted while the bar was not on the screen.
pub fn presented() {
    change(CUT.with_borrow(Cut::height), false);
}

pub fn surface() -> Surface {
    CUT.with_borrow(|cut| cut.surface(false))
}

pub fn surface_painted(serial: u32, sequence: u32, height: f64) {
    if shown_bar().is_none() {
        return;
    }
    if CUT.with_borrow_mut(|cut| cut.painted(serial, sequence, height)) {
        cut_window();
    }
}

pub fn blur_height() -> Option<f64> {
    CUT.with_borrow(Cut::blur_height)
}

// Without a compositor the rest of a taller window would not be transparent.
pub fn composited_changed() {
    let Some(Bar { window, .. }) = bar() else {
        return;
    };
    if can_be_tall(&window) != CUT.with_borrow(Cut::is_tall) {
        let place = bar_place(&window);
        change(CUT.with_borrow(Cut::height), false);
        put_bar_at(&window, place);
    }
}

fn can_be_tall(bar: &ApplicationWindow) -> bool {
    x11_window(bar).is_some() && Screen::default().is_some_and(|screen| screen.is_composited())
}

fn change(height: f64, animate: bool) {
    let Some(Bar { app, window }) = bar() else {
        return;
    };
    let tall = can_be_tall(&window);
    let told = CUT.with_borrow_mut(|cut| cut.change(tall, height, animate));
    if let Err(error) = app.emit("compass://surface", told) {
        compass_log::warn(&format!("window: the page is not told its height: {error}"));
    }
    // A window that cannot be resized takes the size it requests.
    let (width, height) =
        CUT.with_borrow(|cut| window_size_at(page_zoom(), cut.window_height(), cut.room()));
    window.set_size_request(width, height);
    cut_window();
}

// The clicks below what is shown go to what is under the window.
pub fn cut_window() {
    let Some(Bar { window, .. }) = bar() else {
        return;
    };
    let region = CUT
        .with_borrow(Cut::input_height)
        .map(|height| Region::create_rectangle(shown_part(&window, height).as_ref()));
    window.input_shape_combine_region(region.as_ref());
    blur::fit(&window);
}

// Of a tall window. As wide as the page, which fills the width that the window really has: after a
// change of scale that is not the one it asked for.
pub fn shown_part(bar: &ApplicationWindow, height: f64) -> Rectangle {
    let room = CUT.with_borrow(Cut::room);
    part_at(page_zoom(), bar.allocated_width(), height, room)
}

fn part_at(zoom: f64, window_width: i32, height: f64, room: Room) -> Rectangle {
    let (side, above) = offset_at(zoom, room);
    let (_, height) = size_at(zoom, height);
    Rectangle::new(side, above, (window_width - 2 * side).max(0), height)
}

fn window_size_at(zoom: f64, height: f64, room: Room) -> (i32, i32) {
    let (side, above) = offset_at(zoom, room);
    let below = (room.bottom * zoom).round() as i32;
    let (width, height) = size_at(zoom, height);
    (width + 2 * side, height + above + below)
}

fn offset_at(zoom: f64, room: Room) -> (i32, i32) {
    let pixels = |length: f64| (length * zoom).round() as i32;
    (pixels(room.side), pixels(room.top))
}

fn size_at(zoom: f64, height: f64) -> (i32, i32) {
    let zoomed = |length: f64| (length * zoom).ceil() as i32;
    (zoomed(WIDTH), zoomed(height))
}

#[cfg(test)]
mod tests;
