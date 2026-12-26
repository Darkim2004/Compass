use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent, INFINITE};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MsgWaitForMultipleObjectsEx, PeekMessageW, TranslateMessage, MSG,
    MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT,
};

// An event rather than a thread message: a modal loop nested in this thread
// would take the message and drop it.
pub struct EventBell(HANDLE);

// SAFETY: an event handle may be set and waited on from any thread.
unsafe impl Send for EventBell {}
// SAFETY: as above; both operations are thread-safe in the kernel.
unsafe impl Sync for EventBell {}

impl EventBell {
    pub fn new() -> Result<Self, String> {
        // SAFETY: an anonymous auto-reset event, initially unset, with
        // default security; closed on drop.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(Self(event))
    }

    pub fn signal(&self) -> bool {
        // SAFETY: a live event handle.
        unsafe { SetEvent(self.0) != 0 }
    }

    // Dispatches the thread's window messages meanwhile, as a single-threaded
    // apartment needs. False when the wait itself failed.
    pub fn pump_until_signalled(&self) -> bool {
        loop {
            // SAFETY: one live handle; wakes for the event or for any
            // message, including ones already seen but not removed.
            let woke = unsafe {
                MsgWaitForMultipleObjectsEx(1, &self.0, INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
            };
            if woke == WAIT_OBJECT_0 {
                return true;
            }
            if woke != WAIT_OBJECT_0 + 1 {
                return false;
            }
            // SAFETY: MSG is plain data; every message taken from this
            // thread's queue is dispatched to its window procedure.
            unsafe {
                let mut message: MSG = std::mem::zeroed();
                while PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }
    }
}

impl Drop for EventBell {
    fn drop(&mut self) {
        // SAFETY: the event created in `new`, closed once.
        unsafe { CloseHandle(self.0) };
    }
}
