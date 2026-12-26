use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::thread;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_IO_INCOMPLETE, ERROR_NOTIFY_ENUM_DIR,
    ERROR_PATH_NOT_FOUND, HANDLE, WAIT_EVENT, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FileIdInfo, GetFileInformationByHandleEx, ReadDirectoryChangesW,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_ID_INFO, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE, FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
    FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Threading::{
    CreateEventW, ResetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

#[derive(Clone, Debug)]
pub struct Watched {
    pub folder: PathBuf,
    pub subtree: bool,
    pub writes: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Timing {
    pub settle: Duration,
    pub again: Duration,
    pub retry: Duration,
}

pub const TIMING: Timing = Timing {
    settle: Duration::from_secs(2),
    again: Duration::from_secs(10),
    retry: Duration::from_secs(60),
};

const SETTINGS_TIMING: Timing = Timing {
    settle: Duration::from_millis(300),
    again: Duration::from_secs(10),
    retry: Duration::from_secs(60),
};

pub fn settings_file(
    file: &Path,
    changed: impl Fn() + Clone + Send + 'static,
) -> std::io::Result<()> {
    let Some(folder) = file.parent().map(PathBuf::from) else {
        return Ok(());
    };
    let watched = vec![Watched {
        folder,
        subtree: false,
        writes: true,
    }];
    let opened = changed.clone();
    // A save made between the start's read and the watch's opening left no notification.
    let opened = move || {
        opened();
        false
    };
    spawn(
        "compass-settings-watch",
        watched,
        SETTINGS_TIMING,
        changed,
        opened,
    )
}

pub fn spawn(
    name: &str,
    folders: Vec<Watched>,
    timing: Timing,
    changed: impl Fn() + Send + 'static,
    opened: impl FnOnce() -> bool + Send + 'static,
) -> std::io::Result<()> {
    thread::Builder::new().name(name.into()).spawn(move || {
        let mut watching = Notifications::open(&folders);
        let late = opened();
        let mut schedule = Schedule::new(Instant::now(), timing);
        if late {
            schedule.opened_late(Instant::now());
        }
        loop {
            let due = schedule.due(Instant::now());
            if due.check {
                watching.look_again(&folders);
            }
            if due.rebuild {
                changed();
            }
            let limit = schedule.limit(Instant::now());
            if let Waited::Changed = watching.wait(limit) {
                schedule.changed(Instant::now());
            }
        }
    })?;
    Ok(())
}

struct Schedule {
    timing: Timing,
    settled_at: Option<Instant>,
    second_at: Option<Instant>,
    catch_up_at: Option<Instant>,
    next_check: Instant,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Due {
    check: bool,
    rebuild: bool,
}

impl Schedule {
    fn new(now: Instant, timing: Timing) -> Self {
        Self {
            timing,
            settled_at: None,
            second_at: None,
            catch_up_at: None,
            next_check: now + timing.retry,
        }
    }

    fn opened_late(&mut self, now: Instant) {
        self.catch_up_at = Some(now + self.timing.again);
    }

    fn changed(&mut self, now: Instant) {
        self.settled_at = Some(now + self.timing.settle);
        self.second_at = None;
    }

    fn rebuilt(&mut self, now: Instant) {
        self.settled_at = None;
        self.second_at = Some(now + self.timing.again);
    }

    fn due(&mut self, now: Instant) -> Due {
        let mut due = Due::default();
        if now >= self.next_check {
            due.check = true;
            self.next_check = now + self.timing.retry;
        }
        if self.settled_at.is_some_and(|at| now >= at) {
            due.rebuild = true;
            self.rebuilt(now);
        } else if self.second_at.is_some_and(|at| now >= at) {
            due.rebuild = true;
            self.second_at = None;
        }
        if self.catch_up_at.is_some_and(|at| now >= at) {
            due.rebuild = true;
            self.catch_up_at = None;
        }
        due
    }

    fn limit(&self, now: Instant) -> Duration {
        [
            Some(self.next_check),
            self.settled_at,
            self.second_at,
            self.catch_up_at,
        ]
        .into_iter()
        .flatten()
        .min()
        .map_or(self.timing.retry, |at| at.saturating_duration_since(now))
    }
}

enum Waited {
    Changed,
    Quiet,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Identity {
    volume: u64,
    file: [u8; 16],
}

#[derive(PartialEq, Eq, Debug)]
enum Named {
    Folder(Identity),
    Nothing,
    Unknown,
}

const BUFFER_WORDS: usize = 256;
const MAX_WATCHED_FOLDERS: usize = 64;

#[repr(C)]
struct Io {
    overlapped: OVERLAPPED,
    buffer: [u32; BUFFER_WORDS],
}

struct Request {
    io: NonNull<Io>,
    directory: HANDLE,
    event: HANDLE,
    subtree: bool,
    filter: FILE_NOTIFY_CHANGE,
    pending: bool,
    #[cfg(test)]
    held: bool,
    #[cfg(test)]
    unarmable: bool,
    #[cfg(test)]
    wait_on: Option<HANDLE>,
}

impl Request {
    fn open(watched: &Watched) -> Option<Owned> {
        let name = wide(&watched.folder);
        // SAFETY: `name` is NUL-terminated and outlives the call.
        let directory = unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                None,
            )
        }
        .ok()?;
        // SAFETY: no pointer arguments.
        let event = match unsafe { CreateEventW(None, true, false, PCWSTR::null()) } {
            Ok(event) => event,
            Err(_) => {
                // SAFETY: just opened, closed once.
                let _ = unsafe { CloseHandle(directory) };
                return None;
            }
        };
        let mut filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME;
        if watched.writes {
            filter |= FILE_NOTIFY_CHANGE_LAST_WRITE;
        }
        let io = Box::new(Io {
            overlapped: OVERLAPPED::default(),
            buffer: [0; BUFFER_WORDS],
        });
        let mut owned = Owned(Some(Request {
            io: Box::into_non_null(io),
            directory,
            event,
            subtree: watched.subtree,
            filter,
            pending: false,
            #[cfg(test)]
            held: false,
            #[cfg(test)]
            unarmable: false,
            #[cfg(test)]
            wait_on: None,
        }));
        owned.request().arm().then_some(owned)
    }

    fn overlapped(&self) -> *mut OVERLAPPED {
        // SAFETY: `io` is live until freed by `Owned`; a raw place, no
        // reference formed.
        unsafe { std::ptr::addr_of_mut!((*self.io.as_ptr()).overlapped) }
    }

    fn arm(&mut self) -> bool {
        debug_assert!(!self.pending);
        #[cfg(test)]
        if std::mem::take(&mut self.unarmable) {
            return false;
        }
        // SAFETY: our event.
        let _ = unsafe { ResetEvent(self.event) };
        let overlapped = self.overlapped();
        // SAFETY: no read is in flight, so Windows is not using `io`; a
        // raw write of a fresh OVERLAPPED that signals our event, then a
        // read given raw pointers into `io`, which stays allocated until
        // the read is over (`Owned`).
        let started = unsafe {
            overlapped.write(OVERLAPPED {
                hEvent: self.event,
                ..OVERLAPPED::default()
            });
            let buffer = std::ptr::addr_of_mut!((*self.io.as_ptr()).buffer);
            ReadDirectoryChangesW(
                self.directory,
                buffer.cast(),
                std::mem::size_of::<[u32; BUFFER_WORDS]>() as u32,
                self.subtree,
                self.filter,
                None,
                Some(overlapped),
                None,
            )
        };
        self.pending = started.is_ok();
        self.pending
    }

    fn waited(&self) -> HANDLE {
        #[cfg(test)]
        if let Some(handle) = self.wait_on {
            return handle;
        }
        self.event
    }

    fn finished(&mut self) -> Option<bool> {
        #[cfg(test)]
        if self.held {
            return None;
        }
        if !self.pending {
            return Some(true);
        }
        let mut transferred = 0;
        // SAFETY: our handle and the raw OVERLAPPED of its read; no wait.
        let result = unsafe {
            GetOverlappedResult(self.directory, self.overlapped(), &mut transferred, false)
        };
        match result {
            Err(error) if error.code() == ERROR_IO_INCOMPLETE.to_hresult() => None,
            result => {
                self.pending = false;
                Some(
                    result.is_ok()
                        || result.is_err_and(|e| e.code() == ERROR_NOTIFY_ENUM_DIR.to_hresult()),
                )
            }
        }
    }

    fn cancel(&mut self) {
        if self.pending {
            // SAFETY: our handle and the raw OVERLAPPED of its read.
            let _ = unsafe { CancelIoEx(self.directory, Some(self.overlapped())) };
        }
    }

    fn identity(&self) -> Option<Identity> {
        identity_of(self.directory)
    }
}

struct Owned(Option<Request>);

impl Owned {
    fn request(&mut self) -> &mut Request {
        self.0.as_mut().expect("a request until dropped")
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        let Some(mut request) = self.0.take() else {
            return;
        };
        request.cancel();
        // A read still in flight keeps its storage and handles for good:
        // freeing them would let Windows write into freed memory.
        if request.finished().is_some() {
            // SAFETY: our handles, closed once, and `io` from
            // `Box::into_raw`, freed once, with no read in flight.
            unsafe {
                let _ = CloseHandle(request.directory);
                let _ = CloseHandle(request.event);
                drop(Box::from_raw(request.io.as_ptr()));
            }
        }
    }
}

#[derive(Default)]
struct Slot {
    live: Option<Owned>,
    retired: Option<Owned>,
}

impl Slot {
    fn retire(&mut self) -> bool {
        let Some(live) = self.live.as_mut() else {
            return true;
        };
        let in_flight = live.request().finished().is_none();
        if in_flight && self.retired.is_some() {
            return false;
        }
        let mut live = self.live.take().expect("checked above");
        if in_flight {
            live.request().cancel();
            if live.request().finished().is_none() {
                self.retired = Some(live);
            }
        }
        true
    }

    fn reap(&mut self) {
        if let Some(retired) = self.retired.as_mut() {
            if retired.request().finished().is_some() {
                self.retired = None;
            }
        }
    }
}

struct Notifications {
    slots: Vec<Slot>,
    got: bool,
}

impl Notifications {
    fn open(folders: &[Watched]) -> Self {
        let mut watching = Self {
            slots: (0..folders.len().min(MAX_WATCHED_FOLDERS))
                .map(|_| Slot::default())
                .collect(),
            got: false,
        };
        watching.look_again(folders);
        // The first watches are no change: the first build follows this open.
        watching.got = false;
        watching
    }

    #[cfg(test)]
    fn incomplete(&self) -> bool {
        self.slots.iter().any(|slot| slot.live.is_none())
    }

    fn look_again(&mut self, folders: &[Watched]) {
        for (slot, watched) in self.slots.iter_mut().zip(folders) {
            slot.reap();
            if let Some(live) = slot.live.as_mut() {
                let named = named(&watched.folder);
                let replaced = match (live.request().identity(), &named) {
                    (_, Named::Nothing) => true,
                    (Some(watching), Named::Folder(there)) => watching != *there,
                    _ => false,
                };
                if !replaced || !slot.retire() {
                    continue;
                }
                self.got = true;
                if named == Named::Nothing {
                    continue;
                }
            }
            slot.live = Request::open(watched);
            self.got |= slot.live.is_some();
        }
    }

    fn wait(&mut self, limit: Duration) -> Waited {
        for slot in &mut self.slots {
            slot.reap();
        }
        if std::mem::take(&mut self.got) {
            return Waited::Changed;
        }
        let (handles, owners): (Vec<HANDLE>, Vec<usize>) = self
            .slots
            .iter_mut()
            .enumerate()
            .filter_map(|(at, slot)| Some((slot.live.as_mut()?.request().waited(), at)))
            .unzip();
        if handles.is_empty() {
            thread::sleep(limit);
            return Waited::Quiet;
        }
        let milliseconds = u32::try_from(limit.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: our events, closed only once their read is over.
        let result: WAIT_EVENT = unsafe { WaitForMultipleObjects(&handles, false, milliseconds) };
        if result == WAIT_TIMEOUT {
            return Waited::Quiet;
        }
        let index = result.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
        if let Some(&at) = owners.get(index) {
            let slot = &mut self.slots[at];
            let request = slot.live.as_mut().map(Owned::request);
            let rearmed = request.is_some_and(|request| match request.finished() {
                Some(true) => request.arm(),
                Some(false) => false,
                None => true,
            });
            if !rearmed {
                slot.retire();
            }
            return Waited::Changed;
        }
        let failing: Vec<usize> = handles
            .iter()
            .zip(&owners)
            // SAFETY: as above; a zero timeout only tests the handle.
            .filter(|(&handle, _)| unsafe { WaitForSingleObject(handle, 0) } == WAIT_FAILED)
            .map(|(_, &at)| at)
            .collect();
        for at in if failing.is_empty() { owners } else { failing } {
            self.slots[at].retire();
        }
        Waited::Changed
    }
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn identity_of(handle: HANDLE) -> Option<Identity> {
    let mut info = FILE_ID_INFO::default();
    // SAFETY: `info` is the size given and outlives the call.
    unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            (&mut info as *mut FILE_ID_INFO).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    }
    .ok()?;
    Some(Identity {
        volume: info.VolumeSerialNumber,
        file: info.FileId.Identifier,
    })
}

fn named(folder: &Path) -> Named {
    let name = wide(folder);
    // SAFETY: `name` is NUL-terminated and outlives the call.
    let opened = unsafe {
        CreateFileW(
            PCWSTR(name.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    };
    match opened {
        Ok(handle) => {
            let identity = identity_of(handle);
            // SAFETY: just opened, closed once.
            let _ = unsafe { CloseHandle(handle) };
            identity.map_or(Named::Unknown, Named::Folder)
        }
        Err(error)
            if [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND]
                .iter()
                .any(|gone| error.code() == gone.to_hresult()) =>
        {
            Named::Nothing
        }
        Err(_) => Named::Unknown,
    }
}

#[cfg(test)]
mod tests;
