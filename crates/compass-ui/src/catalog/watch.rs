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
//! The notifications stay open and are re-armed after each signal
//! (`FindNextChangeNotification`): Windows keeps a change that comes before
//! the re-arm and signals it at once, so none is lost between waits
//! (opening them for every wait lost such changes). A notification that
//! works is never opened again: a change made while its replacement was
//! being opened would signal the old one only, and be lost (issue #114).
//! A folder that cannot be watched (not there yet) or whose notification
//! fails (the folder deleted) is looked for again every `retry` of quiet.
//! Losing a folder's notification and getting one count as changes, since
//! its apps may have gone, or come while it was not watched.

use std::path::PathBuf;
use std::thread;
use std::time::Duration;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, WAIT_EVENT, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
};
use windows::Win32::System::Threading::{WaitForMultipleObjects, WaitForSingleObject, INFINITE};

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
/// the folders are opened again while some cannot be watched.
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
/// all the while, so no change is missed between rebuilds.
pub fn spawn(
    folders: Vec<Watched>,
    timing: Timing,
    changed: impl Fn() + Send + 'static,
) -> std::io::Result<()> {
    spawn_then(folders, timing, changed, || {})
}

/// `spawn`, calling `opened` once the notifications are first open.
fn spawn_then(
    folders: Vec<Watched>,
    timing: Timing,
    changed: impl Fn() + Send + 'static,
    opened: impl FnOnce() + Send + 'static,
) -> std::io::Result<()> {
    thread::Builder::new()
        .name("compass-catalog-watch".into())
        .spawn(move || {
            let mut watching = Notifications::open(&folders);
            opened();
            let mut second_due = false;
            loop {
                // While a folder is not watched, look again once all is
                // quiet.
                let limit = if second_due {
                    Some(timing.again)
                } else {
                    watching.incomplete().then_some(timing.retry)
                };
                match watching.wait(limit) {
                    Waited::Changed => {
                        // Wait the burst out.
                        while let Waited::Changed = watching.wait(Some(timing.settle)) {}
                        changed();
                        second_due = true;
                    }
                    Waited::Quiet if second_due => {
                        changed();
                        second_due = false;
                    }
                    Waited::Quiet => watching.look_again(&folders),
                }
            }
        })?;
    Ok(())
}

enum Waited {
    /// A change, a folder's notification lost, or one got.
    Changed,
    /// The time ran out with no change.
    Quiet,
}

/// Change notification handles, closed on drop.
struct Notifications {
    /// One for each of the first 64 folders (the limit of a wait): its
    /// notification, or `None` while the folder cannot be watched (not
    /// there yet, or deleted).
    slots: Vec<Option<HANDLE>>,
    /// A folder got its notification since the last wait.
    got: bool,
}

impl Notifications {
    /// A notification for each folder that can be watched.
    fn open(folders: &[Watched]) -> Self {
        let mut watching = Self {
            slots: vec![None; folders.len().min(64)],
            got: false,
        };
        watching.look_again(folders);
        // Watching starts here, and what came before is not its to catch
        // up: the first notifications are no change.
        watching.got = false;
        watching
    }

    /// Whether some folder is not watched.
    fn incomplete(&self) -> bool {
        self.slots.iter().any(Option::is_none)
    }

    /// Open the notifications of the folders not watched. The others stay
    /// as they are, with any change they hold.
    fn look_again(&mut self, folders: &[Watched]) {
        for (slot, watched) in self.slots.iter_mut().zip(folders) {
            if slot.is_none() {
                *slot = notification(watched);
                self.got |= slot.is_some();
            }
        }
    }

    /// Wait for a change, at most `limit` (forever without one), and re-arm
    /// the notification that signalled it. A notification that cannot be
    /// re-armed or waited on is closed, and that is a change too.
    fn wait(&mut self, limit: Option<Duration>) -> Waited {
        // What a folder holds may have changed while it was not watched.
        if std::mem::take(&mut self.got) {
            return Waited::Changed;
        }
        let (handles, owners): (Vec<HANDLE>, Vec<usize>) = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(slot, handle)| handle.map(|handle| (handle, slot)))
            .unzip();
        if handles.is_empty() {
            // Nothing to wait on: let the time pass all the same, so that
            // the second rebuild and the next look keep their times.
            match limit {
                Some(limit) => thread::sleep(limit),
                None => thread::park(),
            }
            return Waited::Quiet;
        }
        let milliseconds = limit.map_or(INFINITE, |limit| {
            u32::try_from(limit.as_millis()).unwrap_or(INFINITE - 1)
        });
        // SAFETY: valid notification handles, closed only by `close`.
        let result: WAIT_EVENT = unsafe { WaitForMultipleObjects(&handles, false, milliseconds) };
        if result == WAIT_TIMEOUT {
            return Waited::Quiet;
        }
        let index = result.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
        if let (Some(&handle), Some(&slot)) = (handles.get(index), owners.get(index)) {
            // SAFETY: a valid notification handle of ours.
            if unsafe { FindNextChangeNotification(handle) }.is_err() {
                // Its folder was deleted, say.
                self.close(slot);
            }
            return Waited::Changed;
        }
        // The wait failed: close the notifications that fail on their own,
        // or all of them if none does, rather than fail again forever.
        let failing: Vec<usize> = handles
            .iter()
            .zip(&owners)
            // SAFETY: as above; a zero timeout only tests the handle.
            .filter(|(&handle, _)| unsafe { WaitForSingleObject(handle, 0) } == WAIT_FAILED)
            .map(|(_, &slot)| slot)
            .collect();
        for slot in if failing.is_empty() { owners } else { failing } {
            self.close(slot);
        }
        Waited::Changed
    }

    fn close(&mut self, slot: usize) {
        if let Some(handle) = self.slots[slot].take() {
            // SAFETY: a handle of ours, taken out of its slot: closed once.
            let _ = unsafe { FindCloseChangeNotification(handle) };
        }
    }
}

/// A change notification for `watched`, if the folder can be watched.
fn notification(watched: &Watched) -> Option<HANDLE> {
    use std::os::windows::ffi::OsStrExt;
    let name: Vec<u16> = watched
        .folder
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let mut filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME;
    if watched.writes {
        filter |= FILE_NOTIFY_CHANGE_LAST_WRITE;
    }
    // SAFETY: `name` is NUL-terminated and outlives the call.
    let opened =
        unsafe { FindFirstChangeNotificationW(PCWSTR(name.as_ptr()), watched.subtree, filter) };
    opened.ok().filter(|handle| !handle.is_invalid())
}

impl Drop for Notifications {
    fn drop(&mut self) {
        for slot in 0..self.slots.len() {
            self.close(slot);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;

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
        matches!(watching.wait(Some(limit)), Waited::Changed)
    }

    /// A watcher of `folders`, once its notifications are open, and the
    /// times of its rebuilds.
    fn watcher(folders: Vec<Watched>, timing: Timing) -> mpsc::Receiver<Instant> {
        let (sender, changes) = mpsc::channel();
        let (opened, open) = mpsc::channel();
        spawn_then(
            folders,
            timing,
            move || {
                let _ = sender.send(Instant::now());
            },
            move || {
                let _ = opened.send(());
            },
        )
        .unwrap();
        open.recv_timeout(Duration::from_secs(10))
            .expect("the notifications are open");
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
        let handle = watching.slots[0].expect("the folder is watched");
        // SAFETY: a valid notification handle of `watching`.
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
        assert!(watching.slots[1].is_none(), "not there yet");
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
        assert!(watching.incomplete(), "its notification is closed");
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

    #[test]
    fn a_failed_wait_closes_the_failing_handle_and_keeps_the_others() {
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        let root = scratch("failed");
        let folders = [names(root.clone()), names(root.join("missing"))];
        let mut watching = Notifications::open(&folders);
        // Without SYNCHRONIZE access, waiting on it fails.
        // SAFETY: no pointer arguments; the handle is closed with the slot.
        let unwaitable =
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, std::process::id()) }
                .unwrap();
        watching.slots[1] = Some(unwaitable);
        assert!(changed(&mut watching, Duration::ZERO), "a lost handle");
        assert!(watching.slots[1].is_none(), "the failing one is closed");
        assert!(watching.slots[0].is_some(), "the other is kept");
        std::fs::write(root.join("app.lnk"), b"x").unwrap();
        assert!(changed(&mut watching, Duration::from_secs(10)), "and works");
        drop(watching);
        let _ = std::fs::remove_dir_all(&root);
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
