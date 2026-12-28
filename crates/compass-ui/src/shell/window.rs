use super::change_look;
use super::hotkey::HotkeyGate;
use super::preferences::SettingsWorker;
use crate::catalog::CatalogHandle;
use crate::layout::{self, Surface, WindowView, BAR_HEIGHT, MARGIN, WIDTH};
use crate::platform::{self, drag};
use compass_log::Recurring;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use tauri::{AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, State, WebviewWindow};

const STAY_OPEN_VARIABLE: &str = "COMPASS_UI_STAY_OPEN";

static SHOWINGS: AtomicU64 = AtomicU64::new(0);

// One stay of the bar on the screen, or its absence: an action leaves alone those that began after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Showing(u64);

impl Showing {
    pub(crate) fn current() -> Self {
        Self(SHOWINGS.load(Ordering::SeqCst))
    }

    pub(crate) fn is_current(self) -> bool {
        self == Self::current()
    }

    fn end() {
        SHOWINGS.fetch_add(1, Ordering::SeqCst);
    }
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
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|window| window.label == "main")
        .expect("tauri.conf.json defines the main window")
        .clone();
    platform::window::create(app, config)
}

pub(super) fn toggle(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let shown = window.is_visible().unwrap_or(false) && platform::window::is_in_use(&window);
    if shown {
        hide_window(app);
    } else {
        show(app);
    }
}

pub(crate) fn show(app: &AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    Showing::end();
    drag::invalidate();
    log_once(&PLACE, "cannot place the window", place(app, &window));
    if let Some(catalog) = app.try_state::<CatalogHandle>() {
        catalog.refresh_if_stale();
    }
    platform::window::present(app, &window);
    platform::window::presented();
    change_look(app, |look, today| look.refresh(today));
    let _ = window.emit("compass://shown", ());
    if let Some(worker) = app.try_state::<SettingsWorker>() {
        worker.shown();
    }
}

pub(crate) fn close_when_left(app: &AppHandle) {
    if !stay_open() && !drag::carrying() {
        hide_window(app);
    }
}

pub(super) fn hide_window(app: &AppHandle) {
    let handle = app.clone();
    // On the UI thread, so it never interleaves with a show or a fade step.
    let _ = app.run_on_main_thread(move || {
        log_once(&HIDE, "cannot hide the window", hide_now(&handle));
    });
}

pub(crate) fn hide_now(app: &AppHandle) -> Result<(), String> {
    let window = app.get_webview_window("main").ok_or("the window is gone")?;
    platform::window::hide(&window).map_err(|error| error.to_string())?;
    Showing::end();
    drag::invalidate();
    app.state::<HotkeyGate>().hidden();
    if let Some(worker) = app.try_state::<SettingsWorker>() {
        worker.hidden();
    }
    let _ = window.emit("compass://hidden", ());
    Ok(())
}

pub(super) fn hide_showing(app: &AppHandle, showing: Showing) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if showing.is_current() {
            log_once(&HIDE, "cannot hide the window", hide_now(&handle));
        }
    });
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
        let left = !stay_open() && platform::window::left_foreground(&window);
        if drag::epoch() == epoch && (dropped || left) {
            log_once(&HIDE, "cannot hide the window", hide_now(&handle));
        }
    });
}

static PLACE: Mutex<Recurring> = Mutex::new(Recurring::new());
static HIDE: Mutex<Recurring> = Mutex::new(Recurring::new());

pub(crate) fn log_once<E: std::fmt::Display>(
    state: &Mutex<Recurring>,
    what: &str,
    outcome: Result<(), E>,
) {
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
    let Some(monitor) = platform::window::monitor(app, window)? else {
        return Ok(());
    };
    let area = platform::window::work_area(&monitor);
    let scale = platform::window::scale(&monitor);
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
    platform::window::reserve(layout::placement_height(area_height));
    // After the move, so the size follows the new monitor's scale.
    platform::window::set_now(window, height, set_fixed_size)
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
    platform::window::set_height(&window, height, set_fixed_size).map_err(|error| error.to_string())
}

#[tauri::command]
pub(super) fn surface() -> Surface {
    platform::window::surface()
}

#[tauri::command]
pub(super) fn surface_painted(serial: u32, sequence: u32, height: f64) {
    platform::window::surface_painted(serial, sequence, height);
}

#[cfg(test)]
mod tests;
