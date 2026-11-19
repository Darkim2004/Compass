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
//! (opening them for every wait lost such changes). They are opened again
//! after a failure (a watched folder deleted), and, while some folder does
//! not exist, every `retry` of quiet, so one created later is picked up.

use std::path::PathBuf;
use std::thread;
use std::time::Duration;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, WAIT_EVENT, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
};
use windows::Win32::System::Threading::{WaitForMultipleObjects, INFINITE};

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
    thread::Builder::new()
        .name("compass-catalog-watch".into())
        .spawn(move || {
            let mut watching = Notifications::open(&folders);
            let mut second_due = false;
            loop {
                // While a folder is missing, look again once all is quiet.
                let retry = (watching.missing > 0).then_some(timing.retry);
                let limit = if second_due {
                    Some(timing.again)
                } else {
                    retry
                };
                match watching.wait(limit) {
                    Waited::Changed => {
                        // Wait the burst out.
                        let mut settled = watching.wait(Some(timing.settle));
                        while let Waited::Changed = settled {
                            settled = watching.wait(Some(timing.settle));
                        }
                        changed();
                        second_due = true;
                        if let Waited::Failed = settled {
                            watching = Notifications::open(&folders);
                        }
                    }
                    Waited::Quiet if second_due => {
                        changed();
                        second_due = false;
                    }
                    // Quiet for `retry`: nothing is pending, so opening
                    // again loses nothing and picks up new folders.
                    Waited::Quiet => watching = Notifications::open(&folders),
                    Waited::Failed => {
                        if std::mem::take(&mut second_due) {
                            changed();
                        }
                        if watching.handles.is_empty() {
                            thread::sleep(timing.retry);
                        }
                        watching = Notifications::open(&folders);
                    }
                }
            }
        })?;
    Ok(())
}

enum Waited {
    Changed,
    /// The time ran out with no change.
    Quiet,
    /// No folder is watched, or waiting or re-arming failed.
    Failed,
}

/// Change notification handles, closed on drop.
struct Notifications {
    handles: Vec<HANDLE>,
    /// Folders that could not be watched (not there yet, say).
    missing: usize,
}

impl Notifications {
    /// One for each folder that can be watched (at most 64, the limit of a
    /// wait); the others are counted as missing.
    fn open(folders: &[Watched]) -> Self {
        use std::os::windows::ffi::OsStrExt;
        let mut handles = Vec::new();
        for watched in folders.iter().take(64) {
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
            let opened = unsafe {
                FindFirstChangeNotificationW(PCWSTR(name.as_ptr()), watched.subtree, filter)
            };
            if let Ok(handle) = opened {
                if !handle.is_invalid() {
                    handles.push(handle);
                }
            }
        }
        let missing = folders.len().min(64) - handles.len();
        Self { handles, missing }
    }

    /// Wait for a change, at most `limit` (forever without one), and re-arm
    /// the notification that signalled it.
    fn wait(&self, limit: Option<Duration>) -> Waited {
        if self.handles.is_empty() {
            return Waited::Failed;
        }
        let milliseconds = limit.map_or(INFINITE, |limit| {
            u32::try_from(limit.as_millis()).unwrap_or(INFINITE - 1)
        });
        // SAFETY: valid notification handles, closed only on drop.
        let result: WAIT_EVENT =
            unsafe { WaitForMultipleObjects(&self.handles, false, milliseconds) };
        if result == WAIT_TIMEOUT {
            return Waited::Quiet;
        }
        let index = result.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
        let Some(&handle) = self.handles.get(index) else {
            return Waited::Failed;
        };
        // SAFETY: a valid notification handle of ours.
        match unsafe { FindNextChangeNotification(handle) } {
            Ok(()) => Waited::Changed,
            Err(_) => Waited::Failed,
        }
    }
}

impl Drop for Notifications {
    fn drop(&mut self) {
        for handle in self.handles.drain(..) {
            // SAFETY: each handle is ours and closed once.
            let _ = unsafe { FindCloseChangeNotification(handle) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn a_burst_of_changes_asks_for_a_rebuild_and_a_second_one_later() {
        let folder = std::env::temp_dir().join(format!(
            "compass-ui-watch-{}-{:?}",
            std::process::id(),
            thread::current().id()
        ));
        let below = folder.join("Programs");
        std::fs::create_dir_all(&below).unwrap();
        let (sender, changes) = mpsc::channel();
        // Names only: a folder's write time, reported late or not at all,
        // would make the count of rebuilds a matter of timing.
        let timing = Timing {
            settle: Duration::from_millis(300),
            again: Duration::from_millis(1500),
            retry: Duration::from_millis(50),
        };
        spawn(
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
            move || {
                let _ = sender.send(());
            },
        )
        .unwrap();
        // Let the watcher open its notifications.
        thread::sleep(Duration::from_millis(200));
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
        let watcher = |writes: bool| {
            let (sender, changes) = mpsc::channel();
            let watched = Watched {
                folder: folder.clone(),
                subtree: true,
                writes,
            };
            spawn(vec![watched], timing, move || {
                let _ = sender.send(());
            })
            .unwrap();
            changes
        };
        let with_writes = watcher(true);
        let names_only = watcher(false);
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
