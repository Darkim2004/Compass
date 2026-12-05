//! Rebuild the catalog when apps come, go or change (issue #16, Phase 4).
//!
//! One thread waits on change notifications for the folders where apps
//! appear and disappear: the Start Menus, Quick Launch (with the taskbar's
//! pins), the desktops, the execution aliases, and `%LOCALAPPDATA%\Packages`,
//! which gets a folder for each package registered for the user. A file or
//! folder created, deleted or renamed counts, and so does a file written,
//! except in `Packages`: a shortcut edited in place keeps its name and
//! changes only its content. A burst of changes (an installer at work) is
//! waited out until the folders have been quiet for a while, then a rebuild
//! is asked for, and a second one later. Saving a document on a desktop
//! asks for them too, harmlessly: a rebuild runs on the catalog's own
//! thread and replaces the catalog when done.
//!
//! Each folder is opened and read for changes (`ReadDirectoryChangesW`) on
//! that open handle, which is re-armed after each signal: Windows keeps the
//! changes made before the re-arm and reports them at once, so none is lost
//! between waits. A read that works is never replaced while its folder is
//! the one under the name: a change made while the replacement was being
//! opened would signal the old one only, and be lost (issue #114).
//!
//! Every `retry`, whatever the changes do meanwhile, each folder's name is
//! checked (issue #117): a folder that cannot be watched (not there yet) is
//! looked for again, and one whose name now holds another folder (renamed
//! away and made anew) or nothing is watched anew, since the open handle
//! follows the folder it opened, not the name. The folder watched is the
//! one the handle itself names, so the check cannot be fooled by what the
//! name held while it was being opened. Losing a folder's watch and getting
//! one count as changes, since its apps may have gone, or come while it was
//! not watched. The check runs on time, but it opens the folders, so one
//! whose drive does not answer (a desktop on a share) can hold it up.
//!
//! A read that is given up is cancelled, and its storage, handle and event
//! are kept until Windows says the read is over (`Retired`), without
//! waiting for it: a cancellation a driver leaves pending holds up nothing
//! else. Each folder has at most one such read; while it has one, the
//! folder is not watched anew a second time. Storage still in use when the
//! watcher ends is never freed.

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

/// A folder to watch, whether everything below it too, and whether files
/// written count as well as names.
#[derive(Clone, Debug)]
pub struct Watched {
    pub folder: PathBuf,
    pub subtree: bool,
    pub writes: bool,
}

/// How long the folders must stay quiet after a change before the rebuild
/// is asked for; how long after it the second rebuild comes; and how often
/// the folders' names are checked.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    pub settle: Duration,
    pub again: Duration,
    pub retry: Duration,
}

/// The Shell lists a new shortcut in its app list about 3 s after the file
/// appears (2.8 s measured on 2026-11-15), and an installer may take
/// longer: hence a second rebuild 10 s after the first. Where writes are
/// watched, Windows may report a folder's own write time a while after the
/// files written in it (up to 1.7 s measured on 2026-11-19), which usually
/// falls within the settling time; a later one is one more rebuild.
pub const TIMING: Timing = Timing {
    settle: Duration::from_secs(2),
    again: Duration::from_secs(10),
    retry: Duration::from_secs(60),
};

/// Watch `folders` on a thread of its own, forever. Once a burst of
/// changes is over, call `changed`, and again `timing.again` later unless
/// another change comes first (which starts over). The folders are watched
/// all the while, so no change is missed between rebuilds. Call `opened`
/// once the watches are first open: changes are followed from then. It asks
/// for the build the open was waited for, and returns whether the open came
/// late, after that build had begun: a change made just before the open
/// may then be missing from it, and from the Shell's list for a while, so
/// a catch-up rebuild comes `timing.again` later, whatever changes come
/// meanwhile.
pub fn spawn(
    folders: Vec<Watched>,
    timing: Timing,
    changed: impl Fn() + Send + 'static,
    opened: impl FnOnce() -> bool + Send + 'static,
) -> std::io::Result<()> {
    thread::Builder::new()
        .name("compass-catalog-watch".into())
        .spawn(move || {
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

/// When the watcher has something to do: ask for a rebuild once a burst
/// is over and for the second one later, catch up after a late open, and
/// check the folders every `retry`. The check and the catch-up keep clocks
/// of their own, which no stream of changes puts off.
struct Schedule {
    timing: Timing,
    /// A burst under way: the rebuild is due once quiet until then.
    settled_at: Option<Instant>,
    /// The second rebuild, unless a change comes first.
    second_at: Option<Instant>,
    /// The rebuild after a late open, whatever changes come meanwhile.
    catch_up_at: Option<Instant>,
    next_check: Instant,
}

/// What is due now.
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

    /// The watches opened after the first build began: a rebuild `again`
    /// later, once the Shell lists what was made just before the open.
    fn opened_late(&mut self, now: Instant) {
        self.catch_up_at = Some(now + self.timing.again);
    }

    /// A change: the burst goes on, and any second rebuild is the next
    /// burst's.
    fn changed(&mut self, now: Instant) {
        self.settled_at = Some(now + self.timing.settle);
        self.second_at = None;
    }

    /// A rebuild was asked for: the second one comes `again` later.
    fn rebuilt(&mut self, now: Instant) {
        self.settled_at = None;
        self.second_at = Some(now + self.timing.again);
    }

    /// What is due at `now`, each counted done.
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

    /// How long to wait for a change before something is due.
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
    /// A change, a folder's watch lost, or one got.
    Changed,
    /// The time ran out with no change.
    Quiet,
}

/// What a folder holds: who it is (`FileIdInfo`: 128-bit IDs, unique on
/// ReFS too).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Identity {
    volume: u64,
    file: [u8; 16],
}

/// What is under a folder's name now.
#[derive(PartialEq, Eq, Debug)]
enum Named {
    Folder(Identity),
    Nothing,
    /// It could not be told (access denied, a share not answering ...):
    /// no evidence either way.
    Unknown,
}

/// The size of a read's buffer. Its contents are never parsed: a read that
/// completes, even one that overflowed it, is a change.
const BUFFER_WORDS: usize = 256;

/// What Windows writes into while a read is in flight. Allocated on its
/// own and reached only through the raw pointer `Request::io`: no Rust
/// reference to it is formed, so none exists while Windows writes.
#[repr(C)]
struct Io {
    overlapped: OVERLAPPED,
    /// DWORD-aligned, as `ReadDirectoryChangesW` requires.
    buffer: [u32; BUFFER_WORDS],
}

/// A folder opened for reading its changes, and the read in flight on it.
struct Request {
    /// From `Box::into_raw`; freed only once no read is in flight on it.
    io: NonNull<Io>,
    directory: HANDLE,
    /// The read's manual-reset event, which the wait waits on.
    event: HANDLE,
    subtree: bool,
    filter: FILE_NOTIFY_CHANGE,
    /// A read is in flight: `io` is Windows' until it is over.
    pending: bool,
    /// Tests hold a read's end back, as a driver may.
    #[cfg(test)]
    held: bool,
    /// Tests have the next re-arm fail.
    #[cfg(test)]
    unarmable: bool,
    /// Tests have the wait wait on this instead of `event`.
    #[cfg(test)]
    wait_on: Option<HANDLE>,
}

impl Request {
    /// The folder of `watched` opened and read, if it can be.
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
        // Not armed: dropped at once, nothing in flight.
        owned.request().arm().then_some(owned)
    }

    fn overlapped(&self) -> *mut OVERLAPPED {
        // SAFETY: `io` is live until freed by `Owned`; a raw place, no
        // reference formed.
        unsafe { std::ptr::addr_of_mut!((*self.io.as_ptr()).overlapped) }
    }

    /// Start a read. False if it cannot be started (the folder deleted).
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

    /// The handle the wait waits on for this read.
    fn waited(&self) -> HANDLE {
        #[cfg(test)]
        if let Some(handle) = self.wait_on {
            return handle;
        }
        self.event
    }

    /// Whether the read is over (or none is in flight), without waiting.
    /// Its outcome is `Some(true)` if the read ended as a read does (some
    /// changes, or too many to list), `Some(false)` if it failed.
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

    /// Ask Windows to end the read in flight, if any.
    fn cancel(&mut self) {
        if self.pending {
            // SAFETY: our handle and the raw OVERLAPPED of its read.
            let _ = unsafe { CancelIoEx(self.directory, Some(self.overlapped())) };
        }
    }

    /// Who the folder this request reads is.
    fn identity(&self) -> Option<Identity> {
        identity_of(self.directory)
    }
}

/// A request, its handles closed and `io` freed only once no read is in
/// flight on it. One still pending when dropped is cancelled and kept for
/// good, handles and all: freeing it would let Windows write into freed
/// memory.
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
        if request.finished().is_some() {
            // SAFETY: our handles, closed once, and `io` from
            // `Box::into_raw`, freed once, with no read in flight.
            unsafe {
                let _ = CloseHandle(request.directory);
                let _ = CloseHandle(request.event);
                drop(Box::from_raw(request.io.as_ptr()));
            }
        }
        // Otherwise `io` and the handles are left as they are, for good.
    }
}

/// One folder's watch: its read, and a read given up that Windows has yet
/// to end.
#[derive(Default)]
struct Slot {
    live: Option<Owned>,
    retired: Option<Owned>,
}

impl Slot {
    /// Give the live read up. A read with nothing in flight (over, or never
    /// re-armed) is freed at once; one in flight is cancelled and kept until
    /// it ends, at most one per folder: False, leaving it, if a read given
    /// up before is still in flight.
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

    /// Free the read given up, if Windows has ended it.
    fn reap(&mut self) {
        if let Some(retired) = self.retired.as_mut() {
            if retired.request().finished().is_some() {
                self.retired = None;
            }
        }
    }
}

/// The folders' watches; what is still in flight is kept (`Owned`).
struct Notifications {
    /// One for each of the first 64 folders (the limit of a wait): its
    /// read, or none while the folder cannot be watched (not there yet, or
    /// deleted).
    slots: Vec<Slot>,
    /// A folder got its watch, or lost it, since the last wait.
    got: bool,
}

impl Notifications {
    /// A watch for each folder that can be watched.
    fn open(folders: &[Watched]) -> Self {
        let mut watching = Self {
            slots: (0..folders.len().min(64))
                .map(|_| Slot::default())
                .collect(),
            got: false,
        };
        watching.look_again(folders);
        // Watching starts here: the first watches are no change. What came
        // before is the first build's (`CatalogHandle::start` waits for
        // this open).
        watching.got = false;
        watching
    }

    /// Whether some folder is not watched.
    #[cfg(test)]
    fn incomplete(&self) -> bool {
        self.slots.iter().any(|slot| slot.live.is_none())
    }

    /// Watch the folders not watched, and anew those whose name holds
    /// another folder now, or nothing. The others stay as they are, with
    /// any change they hold.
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

    /// Wait for a change, at most `limit`, and re-arm the read that
    /// signalled it. A read that fails or cannot be re-armed is given up,
    /// and that is a change too.
    fn wait(&mut self, limit: Duration) -> Waited {
        for slot in &mut self.slots {
            slot.reap();
        }
        // What a folder holds may have changed while it was not watched.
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
            // Nothing to wait on: let the time pass all the same, so that
            // the rebuilds and the next check keep their times.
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
            // A read that ended as reads do is re-armed; one that failed
            // (its folder deleted, say) or cannot be re-armed is given up.
            let rearmed = request.is_some_and(|request| match request.finished() {
                Some(true) => request.arm(),
                Some(false) => false,
                // Signalled but not over: wait again.
                None => true,
            });
            if !rearmed {
                slot.retire();
            }
            return Waited::Changed;
        }
        // The wait failed: give up the reads whose events fail on their
        // own, or all of them if none does, rather than fail again forever.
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

/// `path` as a NUL-terminated wide string.
fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// Who the file or folder open on `handle` is.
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

/// What is under the name `folder` now.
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
