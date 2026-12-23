use super::scope::path_eq;
use super::watch::{Report, Trouble, WatchSignal};
use crate::log;
use compass_windows::volume_root;
use notify::{RecommendedWatcher, Watcher};
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Register_Notification, CM_Unregister_Notification, CM_NOTIFY_ACTION,
    CM_NOTIFY_ACTION_DEVICEQUERYREMOVE, CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED,
    CM_NOTIFY_ACTION_DEVICEREMOVECOMPLETE, CM_NOTIFY_ACTION_DEVICEREMOVEPENDING,
    CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER, CM_NOTIFY_FILTER_TYPE_DEVICEHANDLE, CONFIGRET,
    CR_SUCCESS, HCMNOTIFICATION,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_FILE_INVALID, ERROR_NOT_READY, ERROR_SUCCESS, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetFinalPathNameByHandleW, GetVolumeNameForVolumeMountPointW,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING, VOLUME_NAME_GUID,
};

pub(super) const RELEASE_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    Active,
    Leaving,
    Gone,
    Stayed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Arm {
    Ready,
    Busy,
    Leaving,
}

pub(super) struct Pin {
    handle: Handle,
    path: PathBuf,
    #[cfg(test)]
    released: Arc<std::sync::atomic::AtomicBool>,
}

impl Pin {
    pub(super) fn of(root: &Path) -> Option<Self> {
        let handle = open_root(root).ok()?;
        let path = PathBuf::from(final_path_of(&handle).ok()?);
        Some(Self {
            handle,
            path,
            #[cfg(test)]
            released: Arc::default(),
        })
    }

    fn lost(&self) -> Option<&'static str> {
        match final_path_of(&self.handle) {
            Ok(now) if path_eq(Path::new(&now), &self.path) => None,
            Ok(_) => Some("its folder was renamed or moved"),
            Err(err) => dismounted(&err).then_some("its volume was dismounted"),
        }
    }

    #[cfg(test)]
    pub(super) fn released(&self) -> Arc<std::sync::atomic::AtomicBool> {
        Arc::clone(&self.released)
    }
}

#[cfg(test)]
impl Drop for Pin {
    fn drop(&mut self) {
        self.released
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

fn dismounted(err: &std::io::Error) -> bool {
    err.raw_os_error().is_some_and(|code| {
        [ERROR_NOT_READY, ERROR_FILE_INVALID]
            .map(|code| code as i32)
            .contains(&code)
    })
}

struct Watching {
    pin: Option<Pin>,
    watcher: RecommendedWatcher,
}

struct Current {
    generation: u64,
    watching: Watching,
    trouble: Arc<Trouble>,
}

struct CellState {
    epoch: u64,
    phase: Phase,
    current: Option<Current>,
    opening: Option<u64>,
    closing: usize,
}

impl CellState {
    fn busy(&self) -> bool {
        self.opening.is_some() || self.closing > 0
    }
}

pub(super) struct Cell {
    root: PathBuf,
    sender: mpsc::Sender<WatchSignal>,
    state: Mutex<CellState>,
    idle: Condvar,
}

impl Cell {
    pub(super) fn new(root: &Path, sender: mpsc::Sender<WatchSignal>) -> Arc<Self> {
        Arc::new(Self {
            root: root.to_path_buf(),
            sender,
            state: Mutex::new(CellState {
                epoch: 0,
                phase: Phase::Active,
                current: None,
                opening: None,
                closing: 0,
            }),
            idle: Condvar::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, CellState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn busy(&self) -> bool {
        self.lock().busy()
    }

    pub(super) fn phase(&self) -> Phase {
        self.lock().phase
    }

    pub(super) fn epoch(&self) -> u64 {
        self.lock().epoch
    }

    pub(super) fn begin_arm(&self, generation: u64) -> Arm {
        let mut state = self.lock();
        if state.phase != Phase::Active {
            return Arm::Leaving;
        }
        if state.current.is_some() || state.busy() {
            return Arm::Busy;
        }
        state.opening = Some(generation);
        Arm::Ready
    }

    pub(super) fn abort_arm(&self, generation: u64, pin: Option<Pin>) {
        // Before the arm ends, so that a removal waiting for it finds no handle open.
        drop(pin);
        let mut state = self.lock();
        if state.opening == Some(generation) {
            state.opening = None;
            self.idle.notify_all();
        }
    }

    pub(super) fn finish_arm(
        self: &Arc<Self>,
        generation: u64,
        watcher: RecommendedWatcher,
        pin: Option<Pin>,
        trouble: Arc<Trouble>,
    ) -> bool {
        let watching = Watching { pin, watcher };
        let mut state = self.lock();
        let ours = state.opening == Some(generation);
        if ours {
            state.opening = None;
        }
        if ours && state.phase == Phase::Active && state.current.is_none() {
            state.current = Some(Current {
                generation,
                watching,
                trouble,
            });
            self.idle.notify_all();
            return true;
        }
        state.closing += 1;
        drop(state);
        Cell::close(self, watching);
        false
    }

    pub(super) fn verify(&self) {
        let state = self.lock();
        let Some(current) = &state.current else {
            return;
        };
        if let Some(reason) = current.watching.pin.as_ref().and_then(Pin::lost) {
            current.trouble.report(Report::Ended, reason.into());
        }
    }

    pub(super) fn retire(self: &Arc<Self>, generation: u64) {
        let state = self.lock();
        if state
            .current
            .as_ref()
            .is_some_and(|current| current.generation == generation)
        {
            self.retire_locked(state);
        } else {
            drop(state);
        }
    }

    pub(super) fn retire_current(self: &Arc<Self>) {
        let state = self.lock();
        self.retire_locked(state);
    }

    fn retire_locked(self: &Arc<Self>, mut state: MutexGuard<'_, CellState>) {
        if let Some(current) = state.current.take() {
            state.closing += 1;
            drop(state);
            Cell::close(self, current.watching);
        }
    }

    fn close(cell: &Arc<Self>, watching: Watching) {
        let slot = Arc::new(Mutex::new(Some(watching)));
        let (closer, held) = (Arc::clone(cell), Arc::clone(&slot));
        let spawned = std::thread::Builder::new()
            .name("compass-watch-close".into())
            .spawn(move || {
                let taken = held.lock().unwrap_or_else(PoisonError::into_inner).take();
                if let Some(watching) = taken {
                    closer.closed(watching);
                }
            });
        if let Err(err) = spawned {
            log::warn(&format!(
                "cannot start a thread to close the watch of {}: {err}; it is closed in place",
                cell.root.display()
            ));
            let taken = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(watching) = taken {
                cell.closed(watching);
            }
        }
    }

    fn closed(&self, watching: Watching) {
        let Watching { pin, mut watcher } = watching;
        // First, so that a watcher that never finishes closing strands no second handle.
        drop(pin);
        // An error means notify had ended the watch already: nothing is left to close.
        let _ = watcher.unwatch(&self.root);
        drop(watcher);
        self.done_closing();
    }

    fn done_closing(&self) {
        let mut state = self.lock();
        state.closing = state.closing.saturating_sub(1);
        let idle = !state.busy();
        self.idle.notify_all();
        drop(state);
        if idle {
            let _ = self.sender.send(WatchSignal::Idle);
        }
    }

    #[cfg(test)]
    pub(super) fn mark_leaving(&self) {
        self.lock().phase = Phase::Leaving;
    }

    fn enroll(&self, epoch: u64) {
        let mut state = self.lock();
        state.epoch = epoch;
        state.phase = Phase::Active;
    }

    fn discharge(&self, epoch: u64) {
        let mut state = self.lock();
        if state.epoch == epoch {
            state.epoch = 0;
            state.phase = Phase::Active;
        }
    }

    fn leave(&self, epoch: u64, gone: bool) -> Option<Option<Watching>> {
        let mut state = self.lock();
        if epoch == 0 || state.epoch != epoch {
            return None;
        }
        state.phase = match (gone, state.phase) {
            (true, _) | (_, Phase::Gone) => Phase::Gone,
            _ => Phase::Leaving,
        };
        let watching = state.current.take().map(|current| {
            current
                .trouble
                .report(Report::Ended, "its drive is being removed".into());
            current.watching
        });
        if watching.is_some() {
            state.closing += 1;
        }
        Some(watching)
    }

    fn stay(&self, epoch: u64) -> bool {
        let mut state = self.lock();
        if epoch != 0 && state.epoch == epoch && state.phase == Phase::Leaving {
            state.phase = Phase::Stayed;
            return true;
        }
        false
    }

    pub(super) fn wait_idle(&self, deadline: Instant) -> bool {
        let mut state = self.lock();
        while state.busy() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            state = self
                .idle
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }
}

struct Handle(HANDLE);

// SAFETY: a file handle may be used and closed from any thread.
unsafe impl Send for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is open and owned here alone.
        unsafe { CloseHandle(self.0) };
    }
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

#[derive(Debug)]
pub(super) enum Unguarded {
    Open(std::io::Error),
    OtherVolume,
    Refused(CONFIGRET),
}

impl std::fmt::Display for Unguarded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unguarded::Open(err) => write!(f, "it cannot be opened: {err}"),
            Unguarded::OtherVolume => f.write_str("it is not a folder of its own drive's volume"),
            Unguarded::Refused(code) => {
                write!(f, "the device notification was refused (CONFIGRET {code})")
            }
        }
    }
}

fn open_root(root: &Path) -> std::io::Result<Handle> {
    let name = wide(root);
    // SAFETY: `name` is a NUL-terminated wide string that outlives the call.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    Ok(Handle(handle))
}

pub(super) fn final_path(root: &Path) -> Option<String> {
    final_path_of(&open_root(root).ok()?).ok()
}

fn final_path_of(handle: &Handle) -> std::io::Result<String> {
    let mut opened = vec![0u16; 1024];
    loop {
        // SAFETY: the buffer is as long as the length given.
        let length = unsafe {
            GetFinalPathNameByHandleW(
                handle.0,
                opened.as_mut_ptr(),
                opened.len() as u32,
                VOLUME_NAME_GUID,
            )
        } as usize;
        if length == 0 {
            return Err(std::io::Error::last_os_error());
        }
        if length < opened.len() {
            return Ok(String::from_utf16_lossy(&opened[..length]));
        }
        opened.resize(length + 1, 0);
    }
}

fn on_its_own_volume(root: &Path, handle: &Handle) -> bool {
    let Ok(letter) = volume_root(root) else {
        return false;
    };
    let Ok(opened) = final_path_of(handle) else {
        return false;
    };
    let mut mounted = [0u16; 64];
    let name = wide(&letter);
    // SAFETY: `name` is NUL-terminated and the buffer as long as the length
    // given (a volume GUID path is 49 characters and its NUL).
    let found = unsafe {
        GetVolumeNameForVolumeMountPointW(name.as_ptr(), mounted.as_mut_ptr(), mounted.len() as u32)
    };
    if found == 0 {
        return false;
    }
    let end = mounted
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(mounted.len());
    let volume = String::from_utf16_lossy(&mounted[..end]).to_lowercase();
    !volume.is_empty() && opened.to_lowercase().starts_with(&volume)
}

struct Context {
    cell: Arc<Cell>,
    epoch: u64,
    registration: Mutex<Option<Handle>>,
    wait: Duration,
    #[cfg(test)]
    freed: Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(test)]
impl Drop for Context {
    fn drop(&mut self) {
        self.freed.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Context {
    fn on_action(&self, action: CM_NOTIFY_ACTION) {
        let gone = action == CM_NOTIFY_ACTION_DEVICEREMOVECOMPLETE;
        if action == CM_NOTIFY_ACTION_DEVICEQUERYREMOVE
            || action == CM_NOTIFY_ACTION_DEVICEREMOVEPENDING
            || gone
        {
            let deadline = Instant::now() + self.wait;
            let Some(watching) = self.cell.leave(self.epoch, gone) else {
                return;
            };
            drop(
                self.registration
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take(),
            );
            if let Some(watching) = watching {
                Cell::close(&self.cell, watching);
            }
            if !self.cell.wait_idle(deadline) {
                log::warn(&format!(
                    "the watch of {} did not close within {:?}; removing its drive may be refused",
                    self.cell.root.display(),
                    self.wait
                ));
            }
            self.signal();
        } else if action == CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED && self.cell.stay(self.epoch) {
            self.signal();
        }
    }

    fn signal(&self) {
        let _ = self
            .cell
            .sender
            .send(WatchSignal::Removal(self.cell.root.clone(), self.epoch));
    }
}

unsafe extern "system" fn notified(
    _notification: HCMNOTIFICATION,
    context: *const c_void,
    action: CM_NOTIFY_ACTION,
    _data: *const CM_NOTIFY_EVENT_DATA,
    _size: u32,
) -> u32 {
    // SAFETY: `context` is the `Context` the guard registered, which stays
    // allocated until its notification is unregistered (or for good, if
    // that fails).
    let context = unsafe { &*context.cast::<Context>() };
    // A panic must not unwind into the system's thread pool.
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        context.on_action(action);
    }));
    ERROR_SUCCESS
}

type Unregister = unsafe extern "system" fn(HCMNOTIFICATION) -> CONFIGRET;

pub(super) struct Guard {
    context: *const Context,
    notification: HCMNOTIFICATION,
    unregister: Unregister,
}

// SAFETY: the notification handle and the context may be used from any
// thread; the context is only read through shared references, and all it
// holds that changes is behind locks.
unsafe impl Send for Guard {}
// SAFETY: as for `Send`; `&Guard` gives only shared access to the context.
unsafe impl Sync for Guard {}

impl Guard {
    pub(super) fn new(cell: &Arc<Cell>, epoch: u64) -> Result<Self, Unguarded> {
        Self::with(cell, epoch, RELEASE_WAIT, CM_Unregister_Notification)
    }

    fn with(
        cell: &Arc<Cell>,
        epoch: u64,
        wait: Duration,
        unregister: Unregister,
    ) -> Result<Self, Unguarded> {
        let handle = open_root(&cell.root).map_err(Unguarded::Open)?;
        if !on_its_own_volume(&cell.root, &handle) {
            return Err(Unguarded::OtherVolume);
        }
        // SAFETY: an all-zero filter is valid; its fields are set below.
        let mut filter: CM_NOTIFY_FILTER = unsafe { std::mem::zeroed() };
        filter.cbSize = std::mem::size_of::<CM_NOTIFY_FILTER>() as u32;
        filter.FilterType = CM_NOTIFY_FILTER_TYPE_DEVICEHANDLE;
        filter.u.DeviceHandle.hTarget = handle.0;
        let context = Box::into_raw(Box::new(Context {
            cell: Arc::clone(cell),
            epoch,
            registration: Mutex::new(Some(handle)),
            wait,
            #[cfg(test)]
            freed: Arc::default(),
        }));
        // Enrolled before the callback can run, which may be before the registration returns.
        cell.enroll(epoch);
        let mut notification: HCMNOTIFICATION = std::ptr::null_mut();
        // SAFETY: the filter and the out pointer are valid for the call;
        // the context stays allocated until the notification is
        // unregistered.
        let result = unsafe {
            CM_Register_Notification(
                &filter,
                context.cast::<c_void>(),
                Some(notified),
                &mut notification,
            )
        };
        if result != CR_SUCCESS {
            cell.discharge(epoch);
            // SAFETY: nothing was registered, so no callback holds it.
            drop(unsafe { Box::from_raw(context) });
            return Err(Unguarded::Refused(result));
        }
        Ok(Self {
            context,
            notification,
            unregister,
        })
    }

    fn context(&self) -> &Context {
        // SAFETY: the context is freed only by `drop`.
        unsafe { &*self.context }
    }

    #[cfg(test)]
    pub(super) fn act(&self, action: CM_NOTIFY_ACTION) {
        self.context().on_action(action);
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // Unregistering waits for a callback in progress, so no callback may drop its guard.
        // SAFETY: the notification was registered and is unregistered once.
        let result = unsafe { (self.unregister)(self.notification) };
        let context = self.context();
        context.cell.discharge(context.epoch);
        drop(
            context
                .registration
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take(),
        );
        if result == CR_SUCCESS {
            // SAFETY: no callback can run any more, and nothing else holds
            // the context.
            drop(unsafe { Box::from_raw(self.context.cast_mut()) });
        } else {
            // A callback may still come: the context is kept for good.
            log::warn(&format!(
                "cannot unregister the device notification of {} (CONFIGRET {result})",
                context.cell.root.display()
            ));
        }
    }
}

#[cfg(test)]
pub(super) fn open_alone_once(path: &Path) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::GENERIC_READ;
    let name = wide(path);
    // SAFETY: `name` is NUL-terminated and outlives the call.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    drop(Handle(handle));
    Ok(())
}

#[cfg(test)]
pub(super) fn open_alone(path: &Path) -> std::io::Result<()> {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match open_alone_once(path) {
            Err(err)
                if err.raw_os_error() == Some(ERROR_SHARING_VIOLATION)
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests;
