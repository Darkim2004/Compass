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
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// An empty folder of this test's own, removed first if left over.
    fn scratch(name: &str) -> PathBuf {
        let folder = std::env::temp_dir().join(format!(
            "compass-ui-watch-{name}-{}-{:?}",
            std::process::id(),
            thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// Its names, everything below it included.
    fn names(folder: PathBuf) -> Watched {
        Watched {
            folder,
            subtree: true,
            writes: false,
        }
    }

    fn changed(watching: &mut Notifications, limit: Duration) -> bool {
        matches!(watching.wait(limit), Waited::Changed)
    }

    /// The event of slot `at`'s live read.
    fn event(watching: &mut Notifications, at: usize) -> HANDLE {
        watching.slots[at]
            .live
            .as_mut()
            .expect("the folder is watched")
            .request()
            .event
    }

    /// Who the folder slot `at`'s live read watches is. (Handle values say
    /// nothing: Windows reuses them.)
    fn watches(watching: &mut Notifications, at: usize) -> Option<Identity> {
        watching.slots[at].live.as_mut()?.request().identity()
    }

    /// Who is under the name `folder` now.
    fn there(folder: &Path) -> Option<Identity> {
        match named(folder) {
            Named::Folder(identity) => Some(identity),
            _ => None,
        }
    }

    /// A watcher of `folders`, once its watches are open, and the times of
    /// its rebuilds.
    fn watcher(folders: Vec<Watched>, timing: Timing) -> mpsc::Receiver<Instant> {
        let (sender, changes) = mpsc::channel();
        let (opened, open) = mpsc::channel();
        spawn(
            folders,
            timing,
            move || {
                let _ = sender.send(Instant::now());
            },
            move || {
                let _ = opened.send(());
                false
            },
        )
        .unwrap();
        open.recv_timeout(Duration::from_secs(10))
            .expect("the watches are open");
        changes
    }

    #[test]
    fn a_change_is_kept_while_a_missing_folder_is_looked_for_again() {
        let root = scratch("kept");
        let watched = root.join("watched");
        std::fs::create_dir(&watched).unwrap();
        let folders = [names(watched.clone()), names(root.join("missing"))];
        let mut watching = Notifications::open(&folders);
        assert!(watching.incomplete());
        std::fs::write(watched.join("app.lnk"), b"x").unwrap();
        // Signalled, and not yet seen by a wait.
        let handle = event(&mut watching, 0);
        // SAFETY: a valid event of `watching`.
        assert_eq!(
            unsafe { WaitForSingleObject(handle, 10_000) },
            WAIT_OBJECT_0
        );
        watching.look_again(&folders);
        assert!(
            changed(&mut watching, Duration::ZERO),
            "the change survives the look"
        );
        drop(watching);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_folder_watched_late_is_a_change_and_is_then_watched() {
        let root = scratch("late");
        let early = root.join("early");
        let late = root.join("late");
        std::fs::create_dir(&early).unwrap();
        // Siblings: a change in `late` cannot wake the watch of `early`.
        let folders = [names(early), names(late.clone())];
        let mut watching = Notifications::open(&folders);
        assert!(watching.slots[1].live.is_none(), "not there yet");
        std::fs::create_dir(&late).unwrap();
        std::fs::write(late.join("app.lnk"), b"x").unwrap();
        watching.look_again(&folders);
        assert!(!watching.incomplete());
        // The shortcut came while the folder was not watched.
        assert!(
            changed(&mut watching, Duration::ZERO),
            "a change to catch up"
        );
        assert!(!changed(&mut watching, Duration::ZERO), "only one");
        std::fs::write(late.join("other.lnk"), b"x").unwrap();
        assert!(
            changed(&mut watching, Duration::from_secs(10)),
            "a change in it"
        );
        drop(watching);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_watched_folder_deleted_is_a_change_and_is_looked_for_again() {
        let root = scratch("deleted");
        let folder = root.join("Programs");
        std::fs::create_dir(&folder).unwrap();
        let folders = [names(folder.clone())];
        let mut watching = Notifications::open(&folders);
        std::fs::remove_dir(&folder).unwrap();
        assert!(changed(&mut watching, Duration::from_secs(10)));
        assert!(watching.incomplete(), "its watch is given up");
        // Nothing to wait on: the time passes all the same.
        let before = Instant::now();
        assert!(!changed(&mut watching, Duration::from_millis(100)));
        assert!(before.elapsed() >= Duration::from_millis(100));
        std::fs::create_dir(&folder).unwrap();
        watching.look_again(&folders);
        assert!(!watching.incomplete());
        assert!(changed(&mut watching, Duration::ZERO), "watched again");
        drop(watching);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A folder renamed away, left in place, and made anew under its name
    /// is watched anew at the next check, and that is a change (issue
    /// #117); a folder beside it keeps its watch and the change it holds.
    #[test]
    fn a_folder_replaced_under_its_name_is_watched_anew() {
        let root = scratch("replaced");
        let (programs, desktop) = (root.join("Programs"), root.join("Desktop"));
        std::fs::create_dir(&programs).unwrap();
        std::fs::create_dir(&desktop).unwrap();
        let folders = [names(programs.clone()), names(desktop.clone())];
        let mut watching = Notifications::open(&folders);
        let old = there(&programs);
        assert_eq!(watches(&mut watching, 0), old);

        std::fs::rename(&programs, root.join("Programs.old")).unwrap();
        std::fs::create_dir(&programs).unwrap();
        // A change beside it, not yet seen by a wait.
        std::fs::write(desktop.join("doc.txt"), b"x").unwrap();
        let beside = event(&mut watching, 1);
        // SAFETY: a valid event of `watching`.
        assert_eq!(
            unsafe { WaitForSingleObject(beside, 10_000) },
            WAIT_OBJECT_0
        );
        assert_eq!(watches(&mut watching, 0), old, "the handle follows it");
        watching.look_again(&folders);
        assert_eq!(watches(&mut watching, 0), there(&programs));
        assert_ne!(watches(&mut watching, 0), old);
        assert!(std::mem::take(&mut watching.got), "a change");
        // The folder beside keeps its read, and the change it holds.
        let beside = event(&mut watching, 1);
        // SAFETY: as above; a zero timeout only tests it.
        assert_eq!(unsafe { WaitForSingleObject(beside, 0) }, WAIT_OBJECT_0);
        while changed(&mut watching, Duration::ZERO) {}

        std::fs::write(programs.join("app.lnk"), b"x").unwrap();
        assert!(
            changed(&mut watching, Duration::from_secs(10)),
            "the new folder is the one watched"
        );

        // Renamed away and not made anew: no longer watched.
        std::fs::rename(&programs, root.join("Programs.older")).unwrap();
        watching.look_again(&folders);
        assert!(watching.slots[0].live.is_none());
        assert!(changed(&mut watching, Duration::ZERO), "a watch lost");
        drop(watching);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A read given up that Windows has yet to end holds up neither the
    /// other folders nor a later watch of its own folder; only replacing
    /// that folder a second time waits for it (issue #117).
    #[test]
    fn a_read_given_up_and_still_in_flight_holds_up_nothing_else() {
        let root = scratch("retired");
        let (programs, desktop) = (root.join("Programs"), root.join("Desktop"));
        std::fs::create_dir(&programs).unwrap();
        std::fs::create_dir(&desktop).unwrap();
        let folders = [names(programs.clone()), names(desktop.clone())];
        let mut watching = Notifications::open(&folders);
        // Its read will not seem to end: as a driver may leave it.
        watching.slots[0].live.as_mut().unwrap().request().held = true;
        let replace = |name: &str| {
            std::fs::rename(&programs, root.join(name)).unwrap();
            std::fs::create_dir(&programs).unwrap();
        };

        replace("Programs.old");
        watching.look_again(&folders);
        assert!(watching.slots[0].retired.is_some(), "kept until it ends");
        let second = there(&programs);
        assert_eq!(watches(&mut watching, 0), second, "watched anew");
        while changed(&mut watching, Duration::ZERO) {}

        // A change beside it is followed.
        std::fs::write(desktop.join("app.lnk"), b"x").unwrap();
        assert!(changed(&mut watching, Duration::from_secs(10)));
        // So is one in the new folder.
        std::fs::write(programs.join("app.lnk"), b"x").unwrap();
        assert!(changed(&mut watching, Duration::from_secs(10)));

        // Replaced again: the second read waits for the first to end.
        replace("Programs.older");
        watching.look_again(&folders);
        assert_eq!(watches(&mut watching, 0), second, "not replaced yet");
        // Replacing the folder beside it still works meanwhile.
        std::fs::rename(&desktop, root.join("Desktop.old")).unwrap();
        std::fs::create_dir(&desktop).unwrap();
        watching.look_again(&folders);
        assert_eq!(
            watches(&mut watching, 1),
            there(&desktop),
            "the other folder rebinds"
        );

        // Once the first read ends, the folder is watched anew.
        watching.slots[0].retired.as_mut().unwrap().request().held = false;
        watching.look_again(&folders);
        assert_eq!(watches(&mut watching, 0), there(&programs));
        assert_ne!(watches(&mut watching, 0), second);
        drop(watching);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_failed_wait_gives_up_the_failing_read_and_keeps_the_others() {
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        let root = scratch("failed");
        let other = root.join("other");
        std::fs::create_dir(&other).unwrap();
        let folders = [names(root.clone()), names(other)];
        let mut watching = Notifications::open(&folders);
        // Without SYNCHRONIZE access, waiting on it fails.
        // SAFETY: no pointer arguments; closed below.
        let unwaitable =
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, std::process::id()) }
                .unwrap();
        // The wait waits on it in place of the read's event.
        watching.slots[1].live.as_mut().unwrap().request().wait_on = Some(unwaitable);
        assert!(changed(&mut watching, Duration::ZERO), "a lost watch");
        assert!(
            watching.slots[1].live.is_none(),
            "the failing one is given up"
        );
        assert!(watching.slots[0].live.is_some(), "the other is kept");
        std::fs::write(root.join("app.lnk"), b"x").unwrap();
        assert!(changed(&mut watching, Duration::from_secs(10)), "and works");
        drop(watching);
        // SAFETY: ours, closed once; no read uses it.
        let _ = unsafe { CloseHandle(unwaitable) };
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A read that cannot be re-armed is given up even while its folder
    /// has a read given up before still in flight, since nothing of it is
    /// in flight: the folder is then watched anew, not left dormant.
    #[test]
    fn a_read_that_cannot_be_rearmed_is_replaced_whatever_is_still_in_flight() {
        let root = scratch("unarmable");
        let programs = root.join("Programs");
        std::fs::create_dir(&programs).unwrap();
        let folders = [names(programs.clone())];
        let mut watching = Notifications::open(&folders);
        watching.slots[0].live.as_mut().unwrap().request().held = true;
        std::fs::rename(&programs, root.join("Programs.old")).unwrap();
        std::fs::create_dir(&programs).unwrap();
        watching.look_again(&folders);
        assert!(watching.slots[0].retired.is_some());
        while changed(&mut watching, Duration::ZERO) {}

        // The new read ends, and its re-arm fails.
        watching.slots[0].live.as_mut().unwrap().request().unarmable = true;
        std::fs::write(programs.join("app.lnk"), b"x").unwrap();
        assert!(changed(&mut watching, Duration::from_secs(10)));
        assert!(watching.slots[0].live.is_none(), "given up");
        assert!(
            watching.slots[0].retired.is_some(),
            "the old one still ends"
        );
        watching.look_again(&folders);
        assert_eq!(watches(&mut watching, 0), there(&programs));
        while changed(&mut watching, Duration::ZERO) {}
        std::fs::write(programs.join("other.lnk"), b"x").unwrap();
        assert!(changed(&mut watching, Duration::from_secs(10)), "watched");
        watching.slots[0].retired.as_mut().unwrap().request().held = false;
        drop(watching);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The check comes every `retry` even while changes never stop: a
    /// folder replaced under its name is not left unwatched by a busy
    /// sibling (issue #117).
    #[test]
    fn the_check_is_never_put_off_by_changes() {
        let timing = Timing {
            settle: Duration::from_millis(300),
            again: Duration::from_millis(1000),
            retry: Duration::from_millis(500),
        };
        let start = Instant::now();
        let mut schedule = Schedule::new(start, timing);
        let mut checks = Vec::new();
        let mut rebuilds = 0;
        let mut now = start;
        while now < start + Duration::from_secs(3) {
            let due = schedule.due(now);
            if due.check {
                checks.push(now - start);
            }
            rebuilds += usize::from(due.rebuild);
            assert!(schedule.limit(now) <= timing.retry);
            // A change every 50 ms, under the settling time.
            schedule.changed(now);
            now += Duration::from_millis(50);
        }
        assert_eq!(rebuilds, 0, "the burst is not over");
        assert_eq!(checks.len(), 5, "{checks:?}");
        for (check, next) in checks.iter().zip(&checks[1..]) {
            assert!(*next - *check <= timing.retry + Duration::from_millis(50));
        }
    }

    #[test]
    fn a_burst_then_quiet_asks_for_a_rebuild_and_the_second_one() {
        let timing = Timing {
            settle: Duration::from_millis(300),
            again: Duration::from_millis(1000),
            retry: Duration::from_secs(60),
        };
        let start = Instant::now();
        let mut schedule = Schedule::new(start, timing);
        schedule.changed(start);
        assert_eq!(schedule.limit(start), timing.settle);
        let settled = start + timing.settle;
        assert!(schedule.due(settled).rebuild);
        assert_eq!(schedule.limit(settled), timing.again);
        assert!(!schedule.due(settled).rebuild, "once");
        assert!(schedule.due(settled + timing.again).rebuild, "the second");
        assert_eq!(
            schedule.limit(settled + timing.again),
            start + timing.retry - (settled + timing.again),
            "then only the check"
        );
        // A late open: the catch-up comes `again` later.
        let mut late = Schedule::new(start, timing);
        late.opened_late(start);
        assert!(!late.due(start + timing.again / 2).rebuild);
        assert!(late.due(start + timing.again).rebuild);
        assert!(!late.due(start + timing.again).rebuild, "once");
    }

    /// The catch-up after a late open comes on time even while changes
    /// never let a burst settle (a document saved on a desktop every
    /// second), since what was made before the open has no change of its
    /// own (issue #117).
    #[test]
    fn the_catch_up_after_a_late_open_is_never_put_off_by_changes() {
        let start = Instant::now();
        let mut schedule = Schedule::new(start, TIMING);
        schedule.opened_late(start);
        let mut rebuilds = Vec::new();
        let mut now = start;
        while now < start + Duration::from_secs(30) {
            if schedule.due(now).rebuild {
                rebuilds.push(now - start);
            }
            if (now - start).as_millis().is_multiple_of(1000) {
                schedule.changed(now);
            }
            now += Duration::from_millis(100);
        }
        assert_eq!(rebuilds, [TIMING.again]);
    }

    #[test]
    fn a_watched_folder_deleted_or_back_asks_for_both_rebuilds() {
        let root = scratch("rebuilds");
        let folder = root.join("Programs");
        std::fs::create_dir(&folder).unwrap();
        let timing = Timing {
            settle: Duration::from_millis(300),
            again: Duration::from_millis(1500),
            retry: Duration::from_millis(50),
        };
        let changes = watcher(vec![names(folder.clone())], timing);
        let wait = Duration::from_secs(10);
        // The receiver may run late: the times are the callbacks' own. A
        // timed wait may end a timer tick early.
        let apart = timing.again - Duration::from_millis(50);
        std::fs::remove_dir(&folder).unwrap();
        let first = changes.recv_timeout(wait).expect("a rebuild once deleted");
        let second = changes.recv_timeout(wait).expect("the second rebuild");
        assert!(second - first >= apart, "{:?} apart", second - first);
        assert!(
            changes.recv_timeout(Duration::from_millis(500)).is_err(),
            "and no third while it is missing"
        );
        // Back with a shortcut already in it, found by the next look.
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("app.lnk"), b"x").unwrap();
        let third = changes.recv_timeout(wait).expect("a rebuild once back");
        let fourth = changes.recv_timeout(wait).expect("its second rebuild");
        assert!(fourth - third >= apart, "{:?} apart", fourth - third);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_burst_of_changes_asks_for_a_rebuild_and_a_second_one_later() {
        let folder = std::env::temp_dir().join(format!(
            "compass-ui-watch-{}-{:?}",
            std::process::id(),
            thread::current().id()
        ));
        let below = folder.join("Programs");
        std::fs::create_dir_all(&below).unwrap();
        // Names only: a folder's write time, reported late or not at all,
        // would make the count of rebuilds a matter of timing.
        let timing = Timing {
            settle: Duration::from_millis(300),
            again: Duration::from_millis(1500),
            retry: Duration::from_millis(50),
        };
        let changes = watcher(
            vec![
                Watched {
                    folder: folder.clone(),
                    subtree: true,
                    writes: false,
                },
                // Not there: left out, the rest is still watched.
                Watched {
                    folder: folder.join("missing"),
                    subtree: false,
                    writes: false,
                },
            ],
            timing,
        );
        for index in 0..5 {
            std::fs::write(below.join(format!("app {index}.lnk")), b"x").unwrap();
            thread::sleep(Duration::from_millis(50));
        }
        let wait = Duration::from_secs(10);
        changes.recv_timeout(wait).expect("a rebuild was asked for");
        // The burst was one change; the second rebuild comes `again` later.
        assert!(changes.recv_timeout(Duration::from_millis(800)).is_err());
        changes.recv_timeout(wait).expect("the second rebuild");
        assert!(
            changes.recv_timeout(Duration::from_millis(2500)).is_err(),
            "and no third"
        );
        // A later change asks again; one before the second rebuild is
        // still seen, and starts over.
        std::fs::remove_file(below.join("app 0.lnk")).unwrap();
        changes
            .recv_timeout(wait)
            .expect("a rebuild for the next change");
        std::fs::remove_file(below.join("app 1.lnk")).unwrap();
        changes
            .recv_timeout(wait)
            .expect("a rebuild for a change before the second");
        changes.recv_timeout(wait).expect("then its second rebuild");
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_shortcut_edited_in_place_asks_for_a_rebuild_where_writes_are_watched() {
        let folder = std::env::temp_dir().join(format!(
            "compass-ui-watch-writes-{}-{:?}",
            std::process::id(),
            thread::current().id()
        ));
        let below = folder.join("Programs");
        std::fs::create_dir_all(&below).unwrap();
        let edited = below.join("app.lnk");
        std::fs::write(&edited, b"a target").unwrap();
        // Outlast the late report of the folder's write time.
        thread::sleep(Duration::from_secs(3));
        let timing = Timing {
            settle: Duration::from_millis(300),
            again: Duration::from_secs(60),
            retry: Duration::from_secs(60),
        };
        let watching = |writes: bool| {
            let watched = Watched {
                folder: folder.clone(),
                subtree: true,
                writes,
            };
            watcher(vec![watched], timing)
        };
        let with_writes = watching(true);
        let names_only = watching(false);
        thread::sleep(Duration::from_millis(500));
        assert!(with_writes.try_recv().is_err(), "nothing changed yet");
        // Same name, new content: a new target or new arguments.
        std::fs::write(&edited, b"another target").unwrap();
        with_writes
            .recv_timeout(Duration::from_secs(10))
            .expect("a rebuild for the edited shortcut");
        assert!(
            names_only.recv_timeout(Duration::from_secs(1)).is_err(),
            "a name was not changed"
        );
        let _ = std::fs::remove_dir_all(&folder);
    }
}
