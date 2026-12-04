//! Letting a watched drive be removed while it is watched (issue #104).
//!
//! A watch keeps its root's folder open, and Windows refuses to remove a
//! volume that has a handle open on it ("This device is currently in use").
//! So a watched root has a guard: a device notification
//! (`CM_Register_Notification`, filtered on a handle to the root itself)
//! whose callback, when the volume is about to be removed, releases the
//! root's watch and the guard's own handle before it returns, and keeps the
//! root from being watched or read again until the removal fails or the
//! volume is back.
//!
//! What a root's watch is, and what removal its guard was told of, live in
//! the root's `Cell`, which outlives its watches and guards and is changed
//! only under its one lock. A watch ends only through the cell
//! (`Cell::retire`), on a closer thread of its own, and none is armed while
//! one is still closing: a close that takes long fences every later watch of
//! the root, whatever happened to its guards meanwhile.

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
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, GetFinalPathNameByHandleW, GetVolumeNameForVolumeMountPointW,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING, VOLUME_NAME_GUID,
};

/// How long a removal's callback waits for the root's watch to close
/// before it lets the removal go on (which then fails, as it did before
/// #104). The wait is per callback: with one guard per root, a volume with
/// several watched roots may take this long for each. It is not bounded
/// when no closer thread can be started: the watch is then closed in place,
/// for as long as that takes.
pub(super) const RELEASE_WAIT: Duration = Duration::from_secs(5);

/// What the root's current guard was told of its volume's removal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    /// Nothing, or no guard: the root may be watched and read.
    Active,
    /// The volume is about to be removed (a query, or a removal pending):
    /// nothing watches or reads it until the outcome is known.
    Leaving,
    /// The volume was removed.
    Gone,
    /// The removal failed: the root is watched again once a drive probe
    /// positively finds its volume (`WatchSet::renew`).
    Stayed,
}

/// Whether a watch of the root may be armed (`Cell::begin_arm`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Arm {
    /// Go on: the root is marked opening until `finish_arm` or
    /// `abort_arm`.
    Ready,
    /// A watch is armed, opening or still closing.
    Busy,
    /// Its volume is being removed, or was.
    Leaving,
}

struct Current {
    generation: u64,
    watcher: RecommendedWatcher,
    trouble: Arc<Trouble>,
}

struct CellState {
    /// The guard registered now, 0 for none: only its callback acts.
    epoch: u64,
    /// What that guard was told.
    phase: Phase,
    current: Option<Current>,
    /// The generation of a watch being opened (on the scanner thread).
    opening: Option<u64>,
    /// Watches being closed, each on a closer thread.
    closing: usize,
}

impl CellState {
    fn busy(&self) -> bool {
        self.opening.is_some() || self.closing > 0
    }
}

/// A watched root's watch, and what its guard was told: see the module.
pub(super) struct Cell {
    root: PathBuf,
    sender: mpsc::Sender<WatchSignal>,
    state: Mutex<CellState>,
    /// Told whenever the root stops opening or closing a watch.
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

    /// A watch of the root is being opened or closed.
    pub(super) fn busy(&self) -> bool {
        self.lock().busy()
    }

    pub(super) fn phase(&self) -> Phase {
        self.lock().phase
    }

    /// The guard registered now (0: none).
    pub(super) fn epoch(&self) -> u64 {
        self.lock().epoch
    }

    /// Start arming the watch `generation`. On `Ready` the root is opening:
    /// `finish_arm` or `abort_arm` must follow.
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

    /// The watch `generation` could not be opened.
    pub(super) fn abort_arm(&self, generation: u64) {
        let mut state = self.lock();
        if state.opening == Some(generation) {
            state.opening = None;
            self.idle.notify_all();
        }
    }

    /// The watch `generation` is open: it is the root's watch, unless a
    /// removal began while it was opened. Then it is closed at once (on a
    /// closer thread) and false is returned. Both in the one step that ends
    /// `opening`, so a removal's callback never finds the root idle while
    /// this watch holds a handle.
    pub(super) fn finish_arm(
        self: &Arc<Self>,
        generation: u64,
        watcher: RecommendedWatcher,
        trouble: Arc<Trouble>,
    ) -> bool {
        let mut state = self.lock();
        let ours = state.opening == Some(generation);
        if ours {
            state.opening = None;
        }
        if ours && state.phase == Phase::Active && state.current.is_none() {
            state.current = Some(Current {
                generation,
                watcher,
                trouble,
            });
            self.idle.notify_all();
            return true;
        }
        state.closing += 1;
        drop(state);
        Cell::close(self, watcher);
        false
    }

    /// End the watch `generation`, if it is the root's watch: on a closer
    /// thread, which the root waits for before any other watch.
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

    /// End whatever watch the root has.
    pub(super) fn retire_current(self: &Arc<Self>) {
        let state = self.lock();
        self.retire_locked(state);
    }

    fn retire_locked(self: &Arc<Self>, mut state: MutexGuard<'_, CellState>) {
        if let Some(current) = state.current.take() {
            state.closing += 1;
            drop(state);
            Cell::close(self, current.watcher);
        }
    }

    /// Close `watcher`, counted in `closing` already, on a thread of its
    /// own: `unwatch` returns once its directory handle is closed, which
    /// may take long.
    fn close(cell: &Arc<Self>, watcher: RecommendedWatcher) {
        // Shared with the thread, so that it comes back if the thread
        // cannot be started.
        let slot = Arc::new(Mutex::new(Some(watcher)));
        let (closer, held) = (Arc::clone(cell), Arc::clone(&slot));
        let spawned = std::thread::Builder::new()
            .name("compass-watch-close".into())
            .spawn(move || {
                let taken = held.lock().unwrap_or_else(PoisonError::into_inner).take();
                if let Some(watcher) = taken {
                    closer.closed(watcher);
                }
            });
        if let Err(err) = spawned {
            // Closed here then, so that the root is never idle while the
            // handle may still be open.
            log::warn(&format!(
                "cannot start a thread to close the watch of {}: {err}; it is closed in place",
                cell.root.display()
            ));
            let taken = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(watcher) = taken {
                cell.closed(watcher);
            }
        }
    }

    fn closed(&self, mut watcher: RecommendedWatcher) {
        // An error says notify had ended the watch already (a failed
        // read): nothing is left to close.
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

    /// Mark the root as leaving, as its guard's callback would, without
    /// releasing anything.
    #[cfg(test)]
    pub(super) fn mark_leaving(&self) {
        self.lock().phase = Phase::Leaving;
    }

    /// Make `epoch` the guard registered now, with nothing told yet.
    fn enroll(&self, epoch: u64) {
        let mut state = self.lock();
        state.epoch = epoch;
        state.phase = Phase::Active;
    }

    /// The guard `epoch` is gone: nothing it was told holds any more.
    fn discharge(&self, epoch: u64) {
        let mut state = self.lock();
        if state.epoch == epoch {
            state.epoch = 0;
            state.phase = Phase::Active;
        }
    }

    /// The volume of the guard `epoch` is about to be removed, or was
    /// (`gone`): the root is marked so, its watch reported ended at once,
    /// so the gap is known before anything waits, and handed back to be
    /// closed (counted in `closing`). `None` when `epoch` is not the
    /// current guard's.
    fn leave(&self, epoch: u64, gone: bool) -> Option<Option<RecommendedWatcher>> {
        let mut state = self.lock();
        if epoch == 0 || state.epoch != epoch {
            return None;
        }
        state.phase = match (gone, state.phase) {
            (true, _) | (_, Phase::Gone) => Phase::Gone,
            _ => Phase::Leaving,
        };
        let watcher = state.current.take().map(|current| {
            current
                .trouble
                .report(Report::Ended, "its drive is being removed".into());
            current.watcher
        });
        if watcher.is_some() {
            state.closing += 1;
        }
        Some(watcher)
    }

    /// The removal the guard `epoch` was asked about failed. True when the
    /// root was leaving for it.
    fn stay(&self, epoch: u64) -> bool {
        let mut state = self.lock();
        if epoch != 0 && state.epoch == epoch && state.phase == Phase::Leaving {
            state.phase = Phase::Stayed;
            return true;
        }
        false
    }

    /// Wait until no watch of the root is opening or closing, or `deadline`.
    /// True when idle.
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

/// A handle that is closed when dropped.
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

/// Why a root has no guard.
#[derive(Debug)]
pub(super) enum Unguarded {
    /// The root cannot be opened (its watch fails as well, and says why).
    Open(std::io::Error),
    /// The root leads to another volume than its letter's (a junction or a
    /// mounted folder), or is not on a lettered volume (a share): not
    /// guarded (user decision 2026-12-01), so removing that volume is
    /// still refused while it is watched.
    OtherVolume,
    /// The system refused the notification.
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

/// Open `root` the way notify opens a watched folder (following junctions),
/// with no right to its contents.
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

/// Where `root` leads, opened as the walk and the watcher open it
/// (following junctions), named from its volume's GUID path:
/// `\\?\Volume{GUID}\Data` (`\\?\Volume{GUID}\` for a volume's root). `None`
/// when it cannot be opened or named.
pub(super) fn final_path(root: &Path) -> Option<String> {
    final_path_of(&open_root(root).ok()?)
}

/// `final_path` of the folder open on `handle`.
fn final_path_of(handle: &Handle) -> Option<String> {
    let mut opened = vec![0u16; 1024];
    // SAFETY: the buffer is as long as the length given.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            handle.0,
            opened.as_mut_ptr(),
            opened.len() as u32,
            VOLUME_NAME_GUID,
        )
    } as usize;
    (length != 0 && length < opened.len()).then(|| String::from_utf16_lossy(&opened[..length]))
}

/// Whether the folder open on `handle` is on the volume of `root`'s letter.
fn on_its_own_volume(root: &Path, handle: &Handle) -> bool {
    let Ok(letter) = volume_root(root) else {
        return false;
    };
    let Some(opened) = final_path_of(handle) else {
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

/// What a guard's callback acts on.
struct Context {
    cell: Arc<Cell>,
    epoch: u64,
    /// The handle the notification is registered on: closed when the
    /// volume is about to be removed (it would refuse the removal too) or
    /// when the guard is dropped.
    registration: Mutex<Option<Handle>>,
    wait: Duration,
    /// Set when the context is freed.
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
            let Some(watcher) = self.cell.leave(self.epoch, gone) else {
                return;
            };
            drop(
                self.registration
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .take(),
            );
            if let Some(watcher) = watcher {
                Cell::close(&self.cell, watcher);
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

/// The callback of every guard's notification.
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

/// A root's device notification (see the module). Dropping it unregisters
/// the notification, closes its handle and leaves the root's cell as if no
/// guard had been: its watch is the caller's to retire.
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
    /// Guard `cell`'s root as the guard `epoch`.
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
        // Enrolled before the callback can run, which may be before the
        // registration returns.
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

    /// Act on `action` as its callback does.
    #[cfg(test)]
    pub(super) fn act(&self, action: CM_NOTIFY_ACTION) {
        self.context().on_action(action);
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // Waits for a callback in progress; never called from one.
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
            // A callback may still come: the context is kept for good. It
            // acts on nothing (`discharge`), and holds no handle.
            log::warn(&format!(
                "cannot unregister the device notification of {} (CONFIGRET {result})",
                context.cell.root.display()
            ));
        }
    }
}

/// Open `path` with no sharing at all, once: this fails while any other
/// handle is open on it, this process's watches and guards included.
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

/// `open_alone_once`, tried again for up to 2 s while it fails with a
/// sharing violation: another process (an antivirus) may open a new folder
/// for a moment, while a handle left open here stays open.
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
mod tests {
    use super::*;
    use crate::windows::test_support::TempDir;
    use notify::RecursiveMode;
    use std::sync::atomic::Ordering;

    fn armed(cell: &Arc<Cell>, generation: u64) -> Arc<Trouble> {
        assert_eq!(cell.begin_arm(generation), Arm::Ready);
        let mut watcher =
            notify::recommended_watcher(|_: notify::Result<notify::Event>| {}).expect("a watcher");
        watcher
            .watch(cell.root(), RecursiveMode::Recursive)
            .expect("a watch");
        let trouble = Arc::new(Trouble::default());
        assert!(cell.finish_arm(generation, watcher, Arc::clone(&trouble)));
        trouble
    }

    unsafe extern "system" fn refuse_to_unregister(_: HCMNOTIFICATION) -> CONFIGRET {
        // CR_FAILURE
        13
    }

    #[test]
    fn a_folder_of_its_own_volume_is_guarded_and_released_before_the_callback_returns() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let (sender, signals) = mpsc::channel();
        let cell = Cell::new(&root, sender);
        let guard = Guard::new(&cell, 7).expect("a guard on a temporary folder");
        let trouble = armed(&cell, 1);
        assert!(open_alone_once(&root).is_err(), "watched and guarded");

        guard.act(CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
        open_alone(&root).expect("both handles closed on return");
        assert_eq!(cell.phase(), Phase::Leaving);
        assert_ne!(trouble.word(), 0, "the gap is recorded");
        assert_eq!(cell.begin_arm(2), Arm::Leaving, "nothing is armed");
        let removal = signals
            .try_iter()
            .find(|signal| matches!(signal, WatchSignal::Removal(..)));
        assert!(matches!(removal, Some(WatchSignal::Removal(_, 7))));

        // Again, as when the removal goes on: nothing more to do.
        guard.act(CM_NOTIFY_ACTION_DEVICEREMOVEPENDING);
        assert_eq!(cell.phase(), Phase::Leaving);
        guard.act(CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED);
        assert_eq!(cell.phase(), Phase::Stayed);
        guard.act(CM_NOTIFY_ACTION_DEVICEREMOVECOMPLETE);
        assert_eq!(cell.phase(), Phase::Gone);
        drop(guard);
        assert_eq!(cell.phase(), Phase::Active, "no guard, nothing told");
        assert_eq!(cell.begin_arm(3), Arm::Ready);
    }

    #[test]
    fn a_failure_without_a_query_changes_nothing_and_a_pending_removal_releases() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let (sender, _signals) = mpsc::channel();
        let cell = Cell::new(&root, sender);
        let guard = Guard::new(&cell, 1).unwrap();
        armed(&cell, 1);
        guard.act(CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED);
        assert_eq!(cell.phase(), Phase::Active);
        assert!(open_alone_once(&root).is_err());
        guard.act(CM_NOTIFY_ACTION_DEVICEREMOVEPENDING);
        assert_eq!(cell.phase(), Phase::Leaving);
        open_alone(&root).expect("no handle left open");
    }

    /// A removal that comes while a watch is being opened waits for it: the
    /// watch, once open, is closed at once, and the callback returns only
    /// then.
    #[test]
    fn a_removal_during_an_open_waits_for_the_late_watch_to_close() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let (sender, _signals) = mpsc::channel();
        let cell = Cell::new(&root, sender);
        let guard = Arc::new(Mutex::new(Some(Guard::new(&cell, 1).unwrap())));
        assert_eq!(cell.begin_arm(1), Arm::Ready);
        let callback = {
            let guard = Arc::clone(&guard);
            std::thread::spawn(move || {
                guard
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .act(CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
            })
        };
        while cell.phase() == Phase::Active {
            std::thread::sleep(Duration::from_millis(5));
        }
        // The open finishes after the removal began.
        let mut watcher =
            notify::recommended_watcher(|_: notify::Result<notify::Event>| {}).unwrap();
        watcher.watch(&root, RecursiveMode::Recursive).unwrap();
        assert!(!cell.finish_arm(1, watcher, Arc::default()));
        callback.join().unwrap();
        open_alone(&root).expect("closed before the callback returned");
        assert!(!cell.busy());
    }

    /// A close that cannot finish (notify's thread is stuck in an event)
    /// lets the callback return at its deadline, and fences every watch of
    /// the root until it is done.
    #[test]
    fn a_close_that_hangs_ends_the_wait_at_the_deadline_and_fences_new_watches() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let (sender, signals) = mpsc::channel();
        let cell = Cell::new(&root, sender);
        let guard = Guard::with(
            &cell,
            1,
            Duration::from_millis(300),
            CM_Unregister_Notification,
        )
        .unwrap();
        let (hold, held) = mpsc::channel::<()>();
        let held = Mutex::new(held);
        let (entered, inside) = mpsc::channel::<()>();
        let entered = Mutex::new(entered);
        assert_eq!(cell.begin_arm(1), Arm::Ready);
        let mut watcher = notify::recommended_watcher(move |_: notify::Result<notify::Event>| {
            let _ = entered.lock().unwrap().send(());
            let _ = held.lock().unwrap().recv();
        })
        .unwrap();
        watcher.watch(&root, RecursiveMode::Recursive).unwrap();
        assert!(cell.finish_arm(1, watcher, Arc::default()));
        std::fs::write(root.join("x.txt"), "x").unwrap();
        inside.recv_timeout(Duration::from_secs(10)).unwrap();

        let started = Instant::now();
        guard.act(CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(300) && took < Duration::from_secs(5));
        assert!(cell.busy(), "still closing");
        // Another query meanwhile does nothing more.
        guard.act(CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
        guard.act(CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED);
        drop(guard);
        assert_eq!(cell.begin_arm(2), Arm::Busy, "fenced while closing");

        drop(hold);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match signals.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(WatchSignal::Idle) => break,
                Ok(_) => {}
                Err(_) => panic!("the close never finished"),
            }
        }
        open_alone(&root).expect("no handle left open");
        assert_eq!(cell.begin_arm(2), Arm::Ready);
    }

    /// A guard replaced by another is inert: what its callback is told
    /// later changes nothing of the root's new watch.
    #[test]
    fn a_replaced_guard_acts_on_nothing() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let (sender, _signals) = mpsc::channel();
        let cell = Cell::new(&root, sender);
        let mut old = Guard::new(&cell, 1).unwrap();
        let context = old.context;
        // As if its unregistration had failed: the context stays.
        old.unregister = refuse_to_unregister;
        let freed = Arc::clone(&old.context().freed);
        drop(old);
        assert!(!freed.load(Ordering::SeqCst), "kept for a late callback");
        let new = Guard::new(&cell, 2).unwrap();
        armed(&cell, 1);

        // SAFETY: the context was kept (above).
        unsafe { &*context }.on_action(CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
        assert_eq!(cell.phase(), Phase::Active);
        assert_eq!(cell.begin_arm(2), Arm::Busy, "the new watch is untouched");
        drop(new);
        cell.retire_current();
        assert!(cell.wait_idle(Instant::now() + Duration::from_secs(10)));
        open_alone(&root).expect("the kept context holds no handle");
    }

    #[test]
    fn a_folder_that_leads_to_no_volume_of_its_own_is_not_guarded() {
        let (sender, _signals) = mpsc::channel();
        let missing = Cell::new(Path::new("C:\\no\\such\\folder\\here"), sender.clone());
        assert!(matches!(Guard::new(&missing, 1), Err(Unguarded::Open(_))));
        // A share is on no lettered volume.
        let share = Cell::new(Path::new("\\\\localhost\\C$\\Windows"), sender);
        assert!(matches!(
            Guard::new(&share, 1),
            Err(Unguarded::OtherVolume) | Err(Unguarded::Open(_))
        ));
    }
}
