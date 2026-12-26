use super::resize;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tauri::{AppHandle, WebviewWindow};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrW, SetLayeredWindowAttributes, SetWindowLongPtrW, GWL_EXSTYLE, LWA_ALPHA,
    STYLESTRUCT, WM_STYLECHANGING, WS_EX_LAYERED,
};

const DURATION: Duration = Duration::from_millis(150);
const NATIVE_EXIT_DURATION: Duration = Duration::from_millis(150);

static AVAILABLE: AtomicBool = AtomicBool::new(false);
static LAYERED: AtomicBool = AtomicBool::new(false);
static GENERATION: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static NATIVE_EXIT: Cell<Option<Instant>> = const { Cell::new(None) };
}

#[derive(Clone, Copy)]
pub struct Fade {
    hwnd: isize,
    generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Exit {
    AlreadyHidden,
    Instant,
    Native,
}

pub fn install() {
    AVAILABLE.store(true, Ordering::SeqCst);
}

pub fn keep_layered(message: u32, wparam: usize, lparam: isize) {
    if message != WM_STYLECHANGING
        || wparam as i32 != GWL_EXSTYLE
        || !LAYERED.load(Ordering::SeqCst)
    {
        return;
    }
    // SAFETY: the `lParam` of `WM_STYLECHANGING` points to the styles about to
    // be set, which the window procedure may change before they are.
    let change = unsafe { &mut *(lparam as *mut STYLESTRUCT) };
    change.styleNew |= WS_EX_LAYERED;
}

pub fn prepare(window: &WebviewWindow) -> Option<Fade> {
    if !AVAILABLE.load(Ordering::SeqCst) || window.is_visible().unwrap_or(true) {
        return None;
    }
    if !fades_in(NATIVE_EXIT.take().map(|at| at.elapsed())) {
        return None;
    }
    let hwnd = window.hwnd().ok()?.0;
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    LAYERED.store(true, Ordering::SeqCst);
    set_layered(hwnd, true);
    if !set_alpha(hwnd, 0) {
        end_layering(hwnd);
        return None;
    }
    Some(Fade {
        hwnd: hwnd as isize,
        generation,
    })
}

fn fades_in(since_native_exit: Option<Duration>) -> bool {
    // A show while Windows still fades the window out comes back at once, as the window still shows.
    since_native_exit.is_none_or(|elapsed| elapsed >= NATIVE_EXIT_DURATION)
}

pub fn start(app: &AppHandle, fade: Fade) {
    let app = app.clone();
    std::thread::spawn(move || {
        use windows_sys::Win32::Graphics::Dwm::DwmFlush;
        let start = Instant::now();
        loop {
            // SAFETY: no arguments; it returns at the next composition.
            unsafe { DwmFlush() };
            if GENERATION.load(Ordering::SeqCst) != fade.generation {
                return;
            }
            let done = start.elapsed() >= DURATION;
            let _ = app.run_on_main_thread(move || step(fade, start));
            if done {
                return;
            }
        }
    });
}

pub fn hide(window: &WebviewWindow) -> tauri::Result<()> {
    let exit = exit(
        window.is_visible()?,
        LAYERED.load(Ordering::SeqCst),
        windows_animates_windows(),
    );
    if exit == Exit::AlreadyHidden {
        return Ok(());
    }
    GENERATION.fetch_add(1, Ordering::SeqCst);
    NATIVE_EXIT.set((exit == Exit::Native).then(Instant::now));
    let hidden = window.hide();
    if LAYERED.load(Ordering::SeqCst) {
        if let Ok(hwnd) = window.hwnd() {
            end_layering(hwnd.0);
        }
    }
    hidden
}

fn exit(visible: bool, layered: bool, animates: bool) -> Exit {
    if !visible {
        Exit::AlreadyHidden
    } else if layered || !animates {
        // Windows does not animate a layered window as it hides.
        Exit::Instant
    } else {
        Exit::Native
    }
}

fn step(fade: Fade, start: Instant) {
    if GENERATION.load(Ordering::SeqCst) != fade.generation {
        return;
    }
    let hwnd = fade.hwnd as HWND;
    let progress = start.elapsed().as_secs_f64() / DURATION.as_secs_f64();
    set_alpha(hwnd, alpha(progress));
    if progress >= 1.0 {
        GENERATION.fetch_add(1, Ordering::SeqCst);
        end_layering(hwnd);
    }
}

fn end_layering(hwnd: HWND) {
    LAYERED.store(false, Ordering::SeqCst);
    set_layered(hwnd, false);
}

fn set_layered(hwnd: HWND, layered: bool) {
    // SAFETY: the window's live handle, on its own thread.
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let wanted = if layered {
            style | WS_EX_LAYERED as isize
        } else {
            style & !(WS_EX_LAYERED as isize)
        };
        if wanted != style {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, wanted);
        }
    }
}

fn set_alpha(hwnd: HWND, alpha: u8) -> bool {
    // SAFETY: the window's live handle; the window is never destroyed.
    unsafe { SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA) != 0 }
}

fn windows_animates_windows() -> bool {
    // Either may be what stops the fade-out on hide; a wrong guess here only skips a fade-in.
    animates_minimizing() || resize::animations_enabled()
}

fn animates_minimizing() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, ANIMATIONINFO, SPI_GETANIMATION,
    };
    let size = std::mem::size_of::<ANIMATIONINFO>() as u32;
    let mut info = ANIMATIONINFO {
        cbSize: size,
        iMinAnimate: 1,
    };
    // SAFETY: the action fills the ANIMATIONINFO given, whose size it is told.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETANIMATION,
            size,
            (&mut info as *mut ANIMATIONINFO).cast(),
            0,
        )
    };
    ok == 0 || info.iMinAnimate != 0
}

fn alpha(progress: f64) -> u8 {
    let eased = resize::cubic_bezier((0.0, 0.0), (0.58, 1.0), progress.clamp(0.0, 1.0));
    (eased * f64::from(u8::MAX))
        .round()
        .clamp(0.0, f64::from(u8::MAX)) as u8
}

#[cfg(test)]
mod tests;
