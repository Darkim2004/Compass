use crate::log;
use crate::root_cell::{RootCell, Unguarded};
use crate::scope::path_eq;
use compass_core::native;
use compass_windows::volume_root;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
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

pub(crate) struct Pin {
    handle: Handle,
    path: PathBuf,
    #[cfg(test)]
    released: Arc<std::sync::atomic::AtomicBool>,
}

impl Pin {
    pub(crate) fn of(root: &Path) -> Option<Self> {
        let handle = open_root(root).ok()?;
        let path = PathBuf::from(final_path_of(&handle).ok()?);
        Some(Self {
            handle,
            path,
            #[cfg(test)]
            released: Arc::default(),
        })
    }

    pub(crate) fn lost(&self) -> Option<&'static str> {
        match final_path_of(&self.handle) {
            Ok(now) if path_eq(Path::new(&now), &self.path) => None,
            Ok(_) => Some("its folder was renamed or moved"),
            Err(err) => dismounted(&err).then_some("its volume was dismounted"),
        }
    }

    #[cfg(test)]
    pub(crate) fn released(&self) -> Arc<std::sync::atomic::AtomicBool> {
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
    let native = native::path(path);
    native.as_os_str().encode_wide().chain(Some(0)).collect()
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

pub(crate) fn final_path(root: &Path) -> Option<String> {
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
            opened.truncate(length);
            return Ok(native::text_of_units(opened));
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
    cell: Arc<RootCell>,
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
                RootCell::close(&self.cell, watching);
            }
            if !self.cell.wait_idle(deadline) {
                log::warn(&format!(
                    "the watch of {} did not close within {:?}; removing its drive may be refused",
                    self.cell.root().display(),
                    self.wait
                ));
            }
            self.cell.signal_removal(self.epoch);
        } else if action == CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED && self.cell.stay(self.epoch) {
            self.cell.signal_removal(self.epoch);
        }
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

pub(crate) struct Guard {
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
    pub(crate) fn new(cell: &Arc<RootCell>, epoch: u64) -> Result<Self, Unguarded> {
        Self::with(cell, epoch, RELEASE_WAIT, CM_Unregister_Notification)
    }

    fn with(
        cell: &Arc<RootCell>,
        epoch: u64,
        wait: Duration,
        unregister: Unregister,
    ) -> Result<Self, Unguarded> {
        let handle = open_root(cell.root()).map_err(Unguarded::Open)?;
        if !on_its_own_volume(cell.root(), &handle) {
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
    pub(crate) fn act(&self, action: CM_NOTIFY_ACTION) {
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
                context.cell.root().display()
            ));
        }
    }
}

#[cfg(test)]
pub(crate) fn open_alone_once(path: &Path) -> std::io::Result<()> {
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
pub(crate) fn open_alone(path: &Path) -> std::io::Result<()> {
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
