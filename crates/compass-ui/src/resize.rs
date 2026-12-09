use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tauri::{LogicalSize, Manager, WebviewWindow};
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller;

const DURATION: Duration = Duration::from_millis(150);

static GENERATION: AtomicU64 = AtomicU64::new(0);
static HOLD: AtomicBool = AtomicBool::new(false);
static CAN_HOLD: AtomicBool = AtomicBool::new(false);

thread_local! {
    static CONTROLLER: RefCell<Option<ICoreWebView2Controller>> = const { RefCell::new(None) };
}

pub fn install(window: &WebviewWindow, can_hold: bool) {
    CAN_HOLD.store(can_hold, Ordering::SeqCst);
    let _ = window.with_webview(|webview| {
        let controller = webview.controller();
        CONTROLLER.with(|slot| *slot.borrow_mut() = Some(controller));
    });
}

pub fn holds_size(message: u32) -> bool {
    message == windows_sys::Win32::UI::WindowsAndMessaging::WM_SIZE && HOLD.load(Ordering::SeqCst)
}

pub fn set_height(
    window: &WebviewWindow,
    height: f64,
    set_fixed_size: fn(&WebviewWindow, f64) -> tauri::Result<()>,
) -> tauri::Result<()> {
    let scale = window.scale_factor()?;
    let current = f64::from(window.inner_size()?.height) / scale;
    let shown = window.is_visible().unwrap_or(false);
    if !shown || (height - current).abs() <= 0.5 || !CAN_HOLD.load(Ordering::SeqCst) {
        return set_now(window, height, set_fixed_size);
    }
    let growing = height > current;
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let width = window.inner_size()?.width as i32;
    HOLD.store(true, Ordering::SeqCst);
    window.set_min_size(None::<LogicalSize<f64>>)?;
    window.set_max_size(None::<LogicalSize<f64>>)?;
    if growing {
        // The page is laid out once, at the final height; a shrink leaves WebView2 as it is.
        size_webview(width, (height * scale).round() as i32);
    }
    let duration = if animations_enabled() {
        DURATION
    } else {
        Duration::ZERO
    };
    let app = window.app_handle().clone();
    std::thread::spawn(move || {
        use windows_sys::Win32::Graphics::Dwm::DwmFlush;
        if growing {
            // One frame for the page to paint before the window uncovers it.
            // SAFETY: no arguments; it returns at the next composition.
            unsafe { DwmFlush() };
        }
        let start = Instant::now();
        loop {
            // SAFETY: as above.
            unsafe { DwmFlush() };
            if GENERATION.load(Ordering::SeqCst) != generation {
                return;
            }
            let done = start.elapsed() >= duration;
            let step_app = app.clone();
            let _ = app.run_on_main_thread(move || {
                if GENERATION.load(Ordering::SeqCst) != generation {
                    return;
                }
                let Some(window) = step_app.get_webview_window("main") else {
                    return;
                };
                if done {
                    let _ = set_now(&window, height, set_fixed_size);
                } else {
                    let t = start.elapsed().as_secs_f64() / duration.as_secs_f64();
                    let step = current + (height - current) * ease(t.min(1.0));
                    let _ = window.set_size(LogicalSize::new(crate::layout::WIDTH, step));
                }
            });
            if done {
                return;
            }
        }
    });
    Ok(())
}

pub fn set_now(
    window: &WebviewWindow,
    height: f64,
    set_fixed_size: fn(&WebviewWindow, f64) -> tauri::Result<()>,
) -> tauri::Result<()> {
    GENERATION.fetch_add(1, Ordering::SeqCst);
    HOLD.store(false, Ordering::SeqCst);
    set_fixed_size(window, height)?;
    // An unchanged size sends no WM_SIZE, and a WebView2 grown ahead would stay taller.
    if let Ok(hwnd) = window.hwnd() {
        resend_size(hwnd.0);
    }
    Ok(())
}

fn resend_size(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClientRect, SendMessageW, SIZE_RESTORED, WM_SIZE,
    };
    let mut client = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    // SAFETY: the window's live handle, on its own thread; `WM_SIZE` takes
    // the type of resize and the client's width and height (low and high
    // words).
    unsafe {
        if GetClientRect(hwnd, &mut client) == 0 {
            return;
        }
        let size = ((client.bottom as u32 & 0xFFFF) << 16) | (client.right as u32 & 0xFFFF);
        SendMessageW(hwnd, WM_SIZE, SIZE_RESTORED as usize, size as isize);
    }
}

fn size_webview(width: i32, height: i32) {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowPos, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
    };
    CONTROLLER.with(|slot| {
        let Some(controller) = slot.borrow().clone() else {
            return;
        };
        // SAFETY: COM and window calls on the controller's own thread.
        unsafe {
            let _ = controller.SetBounds(RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            });
            let mut container = HWND::default();
            if controller.ParentWindow(&mut container).is_ok() {
                let _ = SetWindowPos(
                    container,
                    None,
                    0,
                    0,
                    width,
                    height,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    });
}

pub(crate) fn animations_enabled() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION,
    };
    let mut enabled: i32 = 1;
    // SAFETY: the action writes a BOOL to the pointer given.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&mut enabled as *mut i32).cast(),
            0,
        )
    };
    ok == 0 || enabled != 0
}

fn ease(t: f64) -> f64 {
    cubic_bezier((0.2, 0.0), (0.0, 1.0), t)
}

pub fn cubic_bezier((x1, y1): (f64, f64), (x2, y2): (f64, f64), t: f64) -> f64 {
    let bezier = |s: f64, p1: f64, p2: f64| {
        3.0 * (1.0 - s).powi(2) * s * p1 + 3.0 * (1.0 - s) * s * s * p2 + s.powi(3)
    };
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..40 {
        let middle = (low + high) / 2.0;
        if bezier(middle, x1, x2) < t {
            low = middle;
        } else {
            high = middle;
        }
    }
    bezier((low + high) / 2.0, y1, y2)
}

#[cfg(test)]
mod tests;
