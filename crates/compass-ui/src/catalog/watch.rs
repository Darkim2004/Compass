//! Rebuild the catalog when apps come and go (issue #16, Phase 4).
//!
//! One thread waits on change notifications for the folders where apps
//! appear and disappear: the Start Menus, Quick Launch (with the taskbar's
//! pins), the desktops, the execution aliases, and `%LOCALAPPDATA%\Packages`,
//! which gets a folder for each package registered for the user. Names
//! only: a file or folder created, deleted or renamed. A burst of changes (an
//! installer at work) is waited out until the folders have been quiet for
//! a while, then one rebuild is asked for.
//!
//! The notifications are opened again for every wait, so a folder deleted
//! and created again is still watched, and one that does not exist yet is
//! picked up once it does.

use std::path::PathBuf;
use std::thread;
use std::time::Duration;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, WAIT_EVENT, WAIT_FAILED, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{
    FindCloseChangeNotification, FindFirstChangeNotificationW, FILE_NOTIFY_CHANGE_DIR_NAME,
    FILE_NOTIFY_CHANGE_FILE_NAME,
};
use windows::Win32::System::Threading::{WaitForMultipleObjects, INFINITE};

/// A folder to watch, and whether everything below it too.
#[derive(Clone, Debug)]
pub struct Watched {
    pub folder: PathBuf,
    pub subtree: bool,
}

/// How long the folders must stay quiet after a change before the rebuild
/// is asked for; how long after it the second rebuild comes; and how long
/// to wait before trying again when no folder can be watched.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    pub settle: Duration,
    pub again: Duration,
    pub retry: Duration,
}

/// The Shell lists a new shortcut in its app list about 3 s after the file
/// appears (2.8 s measured on 2026-11-15), and an installer may take
/// longer: hence a second rebuild 10 s after the first.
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
            let mut second_due = false;
            loop {
                let limit = second_due.then_some(timing.again);
                match wait(&folders, limit) {
                    Waited::Changed => {
                        // Wait the burst out.
                        while let Waited::Changed = wait(&folders, Some(timing.settle)) {}
                        changed();
                        second_due = true;
                    }
                    Waited::Quiet => {
                        changed();
                        second_due = false;
                    }
                    Waited::Unwatchable => {
                        if std::mem::take(&mut second_due) {
                            changed();
                        }
                        thread::sleep(timing.retry);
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
    /// No folder could be watched, or waiting failed.
    Unwatchable,
}

/// Wait for a change in `folders`, at most `limit` (forever without one).
fn wait(folders: &[Watched], limit: Option<Duration>) -> Waited {
    let handles = Notifications::open(folders);
    if handles.0.is_empty() {
        return Waited::Unwatchable;
    }
    let milliseconds = limit.map_or(INFINITE, |limit| {
        u32::try_from(limit.as_millis()).unwrap_or(INFINITE - 1)
    });
    // SAFETY: valid notification handles, closed only when `handles` drops.
    let result: WAIT_EVENT = unsafe { WaitForMultipleObjects(&handles.0, false, milliseconds) };
    if result == WAIT_TIMEOUT {
        Waited::Quiet
    } else if result == WAIT_FAILED {
        Waited::Unwatchable
    } else {
        Waited::Changed
    }
}

/// Change notification handles, closed on drop.
struct Notifications(Vec<HANDLE>);

impl Notifications {
    /// One for each folder that can be watched (at most 64, the limit of a
    /// wait); the others are left out.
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
            // SAFETY: `name` is NUL-terminated and outlives the call.
            let opened = unsafe {
                FindFirstChangeNotificationW(
                    PCWSTR(name.as_ptr()),
                    watched.subtree,
                    FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME,
                )
            };
            if let Ok(handle) = opened {
                if !handle.is_invalid() {
                    handles.push(handle);
                }
            }
        }
        Self(handles)
    }
}

impl Drop for Notifications {
    fn drop(&mut self) {
        for handle in self.0.drain(..) {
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
                },
                // Not there: left out, the rest is still watched.
                Watched {
                    folder: folder.join("missing"),
                    subtree: false,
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
}
