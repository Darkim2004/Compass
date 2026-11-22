//! How the window changes height (issue #69): in `DURATION`, with WebView2
//! at the taller of the two heights throughout, so that the window's bottom
//! edge only uncovers or covers a page laid out once.
//!
//! Wry sizes WebView2 to the window on every `WM_SIZE` (a subclass of the
//! window, `parent_subclass_proc` in wry 0.57), so a window resized step by
//! step re-lays out the page at every step, and the page lags the window:
//! measured, every expansion showed a band of window with no page in it for
//! most of its frames. Instead, while the window changes height, `WM_SIZE` is
//! held back from wry (`holds_size`, in shell.rs's subclass, which runs
//! before wry's). A growing window first gives WebView2 the final height and
//! waits a frame for the page to paint; a shrinking one keeps WebView2 at its
//! height, and the page keeps what it showed on screen while the edge
//! sweeps up over it (`App.tsx`). The same order fixes the instant resize
//! too, which showed the window grown and the page not yet painted in it for
//! a frame or two in most expansions. The measurements are in
//! docs/BENCHMARKS.md.
//!
//! Every step runs on the UI thread, which owns the window and the WebView2
//! controller: a worker thread only waits for DWM's frames and posts the
//! steps. So a step, a shrink and a hide never interleave, and a newer
//! resize stops an older one (`GENERATION`).

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tauri::{LogicalSize, Manager, WebviewWindow};
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller;

/// How long the window takes to grow or shrink, with
/// `cubic-bezier(0.2, 0, 0, 1)`. The page's fade of what it closes over
/// (`.collapse-out`, `LEAVE_MS` in App.tsx) is as long.
const DURATION: Duration = Duration::from_millis(150);

/// Raised by every resize; a step of an older one does nothing.
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// While set, the window's `WM_SIZE` does not reach wry (`holds_size`).
static HOLD: AtomicBool = AtomicBool::new(false);
/// Whether `WM_SIZE` can be held back at all (shell.rs's subclass is in
/// place); without it the window resizes at once.
static CAN_HOLD: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// The WebView2 controller, on the UI thread that owns it.
    static CONTROLLER: RefCell<Option<ICoreWebView2Controller>> = const { RefCell::new(None) };
}

/// At setup, on the UI thread: keep the WebView2 controller. `can_hold`
/// says whether the window's subclass, which calls `holds_size`, is in place.
pub fn install(window: &WebviewWindow, can_hold: bool) {
    CAN_HOLD.store(can_hold, Ordering::SeqCst);
    let _ = window.with_webview(|webview| {
        let controller = webview.controller();
        CONTROLLER.with(|slot| *slot.borrow_mut() = Some(controller));
    });
}

/// Whether the window's subclass should swallow this message: a `WM_SIZE`
/// while the window changes height over a WebView2 at the taller height.
pub fn holds_size(message: u32) -> bool {
    message == windows_sys::Win32::UI::WindowsAndMessaging::WM_SIZE && HOLD.load(Ordering::SeqCst)
}

/// Give the window `height` logical px: over `DURATION` when it is shown,
/// else at once. UI thread only.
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
        // The page is laid out once, at the height it grows to. Shrinking,
        // WebView2 keeps the height it has, at least the window's.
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
            // One frame for the page to paint at its new height before the
            // window uncovers any of it.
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

/// Size the window at once, stopping a resize under way, and fit WebView2
/// to it again. UI thread only.
pub fn set_now(
    window: &WebviewWindow,
    height: f64,
    set_fixed_size: fn(&WebviewWindow, f64) -> tauri::Result<()>,
) -> tauri::Result<()> {
    GENERATION.fetch_add(1, Ordering::SeqCst);
    HOLD.store(false, Ordering::SeqCst);
    set_fixed_size(window, height)?;
    // An unchanged size sends no `WM_SIZE`, and a WebView2 grown ahead of
    // the window would stay taller than it: tell everyone the size again.
    if let Ok(hwnd) = window.hwnd() {
        resend_size(hwnd.0);
    }
    Ok(())
}

/// Send the window its own client size as a `WM_SIZE`, which wry answers by
/// fitting WebView2 to it.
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

/// Size WebView2 and the container window wry puts it in, as wry does on
/// `WM_SIZE`, physical px. UI thread only.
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

/// Whether Windows shows animations ("Animation effects" in Settings), the
/// setting WebView2 also reports as `prefers-reduced-motion`. Without them
/// a growing window still waits for the page, then takes its height at
/// once, and a shrinking one takes it at the next frame.
fn animations_enabled() -> bool {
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

/// `cubic-bezier(0.2, 0, 0, 1)` at `t` in 0..=1: the curve the page's own
/// motion uses for things that move with some weight.
fn ease(t: f64) -> f64 {
    let bezier = |s: f64, p1: f64, p2: f64| {
        3.0 * (1.0 - s).powi(2) * s * p1 + 3.0 * (1.0 - s) * s * s * p2 + s.powi(3)
    };
    // x(s) rises monotonically: find s for x = t, then return y(s).
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..40 {
        let middle = (low + high) / 2.0;
        if bezier(middle, 0.2, 0.0) < t {
            low = middle;
        } else {
            high = middle;
        }
    }
    bezier((low + high) / 2.0, 0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::ease;

    #[test]
    fn the_curve_starts_at_zero_ends_at_one_and_never_goes_back() {
        assert!(ease(0.0).abs() < 1e-6);
        assert!((ease(1.0) - 1.0).abs() < 1e-6);
        let mut last = 0.0;
        for i in 1..=100 {
            let value = ease(f64::from(i) / 100.0);
            assert!(value >= last, "{i}: {value} after {last}");
            last = value;
        }
        // Front-loaded, as an ease-out is: past half way at a third of the time.
        assert!(ease(1.0 / 3.0) > 0.5);
    }
}
