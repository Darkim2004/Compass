use crate::shell;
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

fn quitting() -> MutexGuard<'static, Quitting> {
    QUITTING.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn ask(app: &AppHandle) {
    let next = quitting().asked(shell::saves(app));
    match next {
        Next::Nothing => {}
        Next::Exit => app.exit(0),
        Next::Save(attempt) => {
            let thread_app = app.clone();
            let spawned = std::thread::Builder::new()
                .name("compass-quit".into())
                .spawn(move || save_and_exit(&thread_app, attempt));
            if let Err(error) = spawned {
                compass_log::warn(&format!("quitting without a last save: {error}"));
                app.exit(0);
            }
        }
    }
}

fn save_and_exit(app: &AppHandle, attempt: u64) {
    let saved = shell::flush_settings(app, attempt, PATIENCE);
    quitting().answered(shell::saves(app), saved.is_ok());
    match saved {
        Ok(()) => app.exit(0),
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

#[cfg(test)]
mod tests;
