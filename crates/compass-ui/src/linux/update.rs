use super::{actions, autostart};
use crate::http;
use crate::shell::Showing;
use crate::update::{due, next_step, Automatic, CheckOutcome, UpdateSnapshot, UpdateStatus};
use compass_core::condition::code;
use compass_core::Severity;
use compass_service::release;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Instant, SystemTime};
use tauri::{AppHandle, Emitter, Manager};

const RUNNING: &str = env!("CARGO_PKG_VERSION");
const MOST_FEED_BYTES: usize = 1 << 20;

// The system's package manager installs a new version: the launcher only says that there is one.
pub struct Updates {
    app: AppHandle,
    published: Mutex<UpdateSnapshot>,
    installed: bool,
    automatic: (Mutex<Automatic>, Condvar),
    last_check: Mutex<Option<SystemTime>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Updates {
    pub fn new(app: &AppHandle, automatic: bool) -> Self {
        let installed = autostart::is_installed_copy();
        let on = automatic && installed;
        log_schedule(on);
        Self {
            app: app.clone(),
            published: Mutex::new(UpdateSnapshot {
                seq: 0,
                status: UpdateStatus::Idle,
            }),
            installed,
            automatic: (Mutex::new(Automatic { on, generation: 0 }), Condvar::new()),
            last_check: Mutex::new(None),
        }
    }

    pub fn start(app: &AppHandle) {
        let app = app.clone();
        let spawned = std::thread::Builder::new()
            .name("compass-updates".into())
            .spawn(move || app.state::<Updates>().schedule());
        if let Err(error) = spawned {
            compass_log::warn(&format!("cannot start the update checks: {error}"));
        }
    }

    fn schedule(&self) {
        let (automatic, changed) = &self.automatic;
        let mut since = None;
        let mut state = lock(automatic);
        loop {
            let due = due(*lock(&self.last_check), SystemTime::now());
            let step = next_step(*state, &mut since, Instant::now(), due);
            if step.check {
                let seen = *state;
                drop(state);
                self.check();
                state = lock(automatic);
                if *state != seen {
                    continue;
                }
            }
            state = changed
                .wait_timeout(state, step.wait)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    pub fn set_automatic(&self, on: bool) {
        let (automatic, changed) = &self.automatic;
        let on = on && self.installed;
        let mut state = lock(automatic);
        if state.on != on {
            *state = Automatic {
                on,
                generation: state.generation + 1,
            };
        }
        drop(state);
        changed.notify_all();
        log_schedule(on);
    }

    pub fn snapshot(&self) -> UpdateSnapshot {
        lock(&self.published).clone()
    }

    pub fn check_from_page(app: &AppHandle) -> CheckOutcome {
        app.state::<Updates>().check()
    }

    pub fn install_from_page(
        _app: &AppHandle,
        version: &str,
        showing: Showing,
    ) -> Result<(), String> {
        actions::open_link(&release::release_page(version), showing)
            .map_err(|error| format!("{error:#}"))
    }

    fn check(&self) -> CheckOutcome {
        let mut published = lock(&self.published);
        if published.status == UpdateStatus::Checking {
            return CheckOutcome::Busy;
        }
        let before = published.status.clone();
        self.publish(&mut published, UpdateStatus::Checking);
        drop(published);
        *lock(&self.last_check) = Some(SystemTime::now());

        let latest = http::get(&release::feed_url(), MOST_FEED_BYTES)
            .and_then(|feed| newer_than(RUNNING, &feed));
        let (status, outcome) = match latest {
            Ok(Some(version)) => {
                compass_log::write(
                    Severity::Info,
                    Some(code::UPDATE_AVAILABLE),
                    &format!("updates: Compass {version} is available"),
                );
                let status = UpdateStatus::Available {
                    version: version.clone(),
                };
                (status, CheckOutcome::Found { version })
            }
            Ok(None) => {
                compass_log::info("updates: Compass is up to date");
                let version = RUNNING.to_owned();
                (UpdateStatus::Idle, CheckOutcome::Latest { version })
            }
            Err(error) => {
                let message = format!("Cannot check for updates: {error}");
                compass_log::write(
                    Severity::Warning,
                    Some(code::UPDATE_FAILED),
                    &format!("updates: {message}"),
                );
                (before, CheckOutcome::Failed { message })
            }
        };
        self.publish(&mut lock(&self.published), status);
        outcome
    }

    fn publish(&self, published: &mut UpdateSnapshot, status: UpdateStatus) {
        published.seq += 1;
        published.status = status;
        let _ = self.app.emit("compass://updates", published.clone());
    }
}

fn log_schedule(on: bool) {
    let schedule = if on {
        "checked daily"
    } else {
        "checked on request"
    };
    compass_log::info(&format!("updates: announced only, {schedule}"));
}

fn newer_than(running: &str, feed: &str) -> Result<Option<String>, String> {
    let feed: serde_json::Value =
        serde_json::from_str(feed).map_err(|error| format!("the release feed: {error}"))?;
    let version = feed["version"]
        .as_str()
        .ok_or("the release feed names no version")?;
    let parse = |version: &str| {
        semver::Version::parse(version.trim_start_matches('v'))
            .map_err(|error| format!("{version} is not a version: {error}"))
    };
    let (running, latest) = (parse(running)?, parse(version)?);
    Ok((latest > running && latest.pre.is_empty()).then(|| latest.to_string()))
}

#[cfg(test)]
mod tests;
