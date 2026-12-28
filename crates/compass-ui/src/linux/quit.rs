use super::instance;
use crate::shell::{self, hotkey};
use compass_core::condition::code;
use compass_core::Severity;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tauri::AppHandle;

const PATIENCE: Duration = Duration::from_secs(5);

static QUITTING: Mutex<Quitting> = Mutex::new(Quitting {
    waiting: false,
    failed_at: None,
    attempts: 0,
});

#[derive(Debug, Default)]
struct Quitting {
    waiting: bool,
    // How many saves had succeeded when the last attempt failed: one more forgets the failure.
    failed_at: Option<u64>,
    attempts: u64,
}

#[derive(Debug, PartialEq, Eq)]
enum Next {
    Nothing,
    Exit,
    Save(u64),
}

impl Quitting {
    fn asked(&mut self, saves: u64) -> Next {
        if self.waiting {
            return Next::Nothing;
        }
        if self.failed_at == Some(saves) {
            return Next::Exit;
        }
        self.waiting = true;
        self.attempts += 1;
        Next::Save(self.attempts)
    }

    fn answered(&mut self, saves: u64, saved: bool) {
        self.waiting = false;
        self.failed_at = (!saved).then_some(saves);
    }
}

#[derive(Clone, Copy)]
enum Then {
    Exit,
    StartAgain,
}

fn quitting() -> MutexGuard<'static, Quitting> {
    QUITTING.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn ask(app: &AppHandle) {
    leave(app, Then::Exit);
}

// For the version that was installed meanwhile. It may wait for that one, so not on GTK's thread.
pub fn start_again(app: &AppHandle) {
    leave(app, Then::StartAgain);
}

fn leave(app: &AppHandle, then: Then) {
    let next = quitting().asked(shell::saves(app));
    match next {
        Next::Nothing => {}
        Next::Exit => {
            end(app, then);
        }
        Next::Save(attempt) => {
            let thread_app = app.clone();
            let spawned = std::thread::Builder::new()
                .name("compass-quit".into())
                .spawn(move || save_and_end(&thread_app, attempt, then));
            if let Err(error) = spawned {
                compass_log::warn(&format!("quitting without a last save: {error}"));
                app.exit(0);
            }
        }
    }
}

fn save_and_end(app: &AppHandle, attempt: u64, then: Then) {
    let saved = shell::flush_settings(app, attempt, PATIENCE);
    quitting().answered(shell::saves(app), saved.is_ok());
    match saved {
        Ok(()) => {
            if !end(app, then) {
                shell::unseal_settings(app, attempt);
            }
        }
        Err(error) => {
            shell::notify(
                app,
                Severity::Error,
                Some(code::ACTION_FAILED),
                &format!(
                    "Compass is still running: your settings could not be saved. {error} Quit again to close it and lose the changes."
                ),
            );
        }
    }
}

fn end(app: &AppHandle, then: Then) -> bool {
    if let Then::StartAgain = then {
        if let Err(error) = hand_over(app) {
            shell::notify(
                app,
                Severity::Error,
                Some(code::UPDATE_FAILED),
                &format!(
                    "The new version of Compass is installed, but it could not be started: {error:#}. Quit Compass and start it again."
                ),
            );
            return false;
        }
    }
    app.exit(0);
    true
}

// The new launcher could not take the hotkey from the X server while this one has it.
fn hand_over(app: &AppHandle) -> anyhow::Result<()> {
    let hotkey = hotkey::grabbed(app);
    if let Some(hotkey) = &hotkey {
        if let Err(error) = hotkey::unregister(app, hotkey) {
            compass_log::warn(&format!("hotkey {hotkey} stays taken: {error}"));
        }
    }
    let started = instance::start_again();
    if let (Err(_), Some(hotkey)) = (&started, &hotkey) {
        if let Err(refusal) = hotkey::register(app, hotkey) {
            let detail = refusal.detail();
            compass_log::warn(&format!("hotkey {hotkey} is not taken again: {detail}"));
        }
    }
    started
}

#[cfg(test)]
mod tests;
