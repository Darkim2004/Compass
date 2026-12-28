use super::package::{self, Manager, Outcome};
use super::{actions, autostart, folders, quit, tray, window};
use crate::shell::{self, Showing};
use crate::update::{
    due, next_step, notice, percent, Automatic, CheckOutcome, UpdateSnapshot, UpdateStatus,
};
use anyhow::{bail, Context, Result};
use compass_core::condition::code;
use compass_core::Severity;
use compass_service::release;
use semver::Version;
use std::path::PathBuf;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};
use tauri::{AppHandle, Emitter, Manager as _};
use tauri_plugin_updater::{Update, UpdaterExt};

const RUNNING: &str = env!("CARGO_PKG_VERSION");
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10 * 60);

pub struct Updates {
    app: AppHandle,
    // While it says that a check, a download or an installation runs, only that one changes it.
    published: Mutex<UpdateSnapshot>,
    downloaded: Mutex<Option<Download>>,
    installed: bool,
    packaged: bool,
    automatic: (Mutex<Automatic>, Condvar),
    last_check: Mutex<Option<SystemTime>>,
}

#[derive(Clone)]
struct Download {
    update: Update,
    manager: Manager,
    package: PathBuf,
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
            downloaded: Mutex::new(None),
            installed,
            packaged: package::is_launcher_of_package(),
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
        app: &AppHandle,
        version: &str,
        showing: Showing,
    ) -> Result<(), String> {
        let updates = app.state::<Updates>();
        if matches!(updates.snapshot().status, UpdateStatus::Available { .. }) {
            return actions::open_link(&release::release_page(version), showing)
                .map_err(|error| format!("{error:#}"));
        }
        let installed = updates.install(version, showing);
        if let Err(message) = &installed {
            log_failure(message);
        }
        installed
    }

    // From the tray, on a thread that may wait: what comes of it is a notification.
    pub fn choose(app: &AppHandle) {
        let updates = app.state::<Updates>();
        let failed = |code, message: &str| {
            shell::notify(app, Severity::Error, Some(code), message);
        };
        match updates.snapshot().status {
            UpdateStatus::Idle => {
                let outcome = updates.checked();
                let is_ready = matches!(updates.snapshot().status, UpdateStatus::Ready { .. });
                if let Some(notice) = notice(&outcome, is_ready) {
                    shell::notify(app, notice.severity, notice.code, &notice.message);
                }
            }
            UpdateStatus::Ready { version } => {
                if let Err(message) = updates.install(&version, Showing::current()) {
                    failed(code::UPDATE_FAILED, &message);
                }
            }
            UpdateStatus::Available { version } => {
                let page = release::release_page(&version);
                if let Err(error) = actions::open_link(&page, Showing::current()) {
                    failed(code::ACTION_FAILED, &format!("{error:#}"));
                }
            }
            UpdateStatus::Checking
            | UpdateStatus::Downloading { .. }
            | UpdateStatus::Installing { .. } => {}
        }
    }

    fn check(&self) -> CheckOutcome {
        let outcome = self.checked();
        if let CheckOutcome::Failed { message } = &outcome {
            log_failure(message);
        }
        outcome
    }

    fn checked(&self) -> CheckOutcome {
        let Some(before) = self.begin(may_check, UpdateStatus::Checking) else {
            return CheckOutcome::Busy;
        };
        *lock(&self.last_check) = Some(SystemTime::now());
        let manager = self.packaged.then(package::manager).flatten();
        let update = match self.newer(manager) {
            Ok(Some(update)) => update,
            Ok(None) => {
                compass_log::info("updates: Compass is up to date");
                self.forget_download();
                self.publish(UpdateStatus::Idle);
                return CheckOutcome::Latest {
                    version: RUNNING.to_owned(),
                };
            }
            Err(error) => {
                self.publish(before);
                return CheckOutcome::Failed {
                    message: format!("Cannot check for updates: {error:#}"),
                };
            }
        };
        let version = update.version.clone();
        let Some(manager) = manager else {
            log_found(&version, "available");
            self.publish(UpdateStatus::Available {
                version: version.clone(),
            });
            return CheckOutcome::Found { version };
        };
        match self.obtain(update, manager) {
            Ok(()) => {
                log_found(&version, "downloaded");
                self.publish(UpdateStatus::Ready {
                    version: version.clone(),
                });
                CheckOutcome::Found { version }
            }
            Err(error) => {
                self.publish(before);
                CheckOutcome::Failed {
                    message: format!("Cannot download Compass {version}: {error:#}"),
                }
            }
        }
    }

    fn newer(&self, manager: Option<Manager>) -> Result<Option<Update>> {
        let feed = release::feed_url();
        let feed = feed
            .parse()
            .with_context(|| format!("the update feed {feed} is not a URL"))?;
        let updater = self
            .app
            .updater_builder()
            .endpoints(vec![feed])?
            .target(package::feed_target(manager))
            .timeout(REQUEST_TIMEOUT)
            .version_comparator(|running, release| is_offered(&running, &release.version))
            .build()?;
        Ok(tauri::async_runtime::block_on(updater.check())?)
    }

    // What an earlier start of the launcher downloaded is used, if it is what the feed names.
    fn obtain(&self, mut update: Update, manager: Manager) -> Result<()> {
        let folder = downloads()?;
        let name = format!("compass-{}.{}", update.version, manager.extension());
        let package = folder.join(name);
        let is_there = std::fs::read(&package).is_ok_and(|bytes| update.verify(&bytes).is_ok());
        if !is_there {
            let bytes = self.fetch(&mut update)?;
            self.forget_download();
            std::fs::create_dir_all(&folder)
                .and_then(|()| std::fs::write(&package, bytes))
                .with_context(|| format!("cannot write {}", package.display()))?;
        }
        *lock(&self.downloaded) = Some(Download {
            update,
            manager,
            package,
        });
        Ok(())
    }

    fn fetch(&self, update: &mut Update) -> Result<Vec<u8>> {
        let version = update.version.clone();
        let downloading = |progress| UpdateStatus::Downloading {
            version: version.clone(),
            progress,
        };
        self.publish(downloading(None));
        // The check's deadline is not carried into the update it returns.
        update.timeout = Some(REQUEST_TIMEOUT);
        let (mut received, mut shown) = (0u64, None);
        let downloaded = update.download(
            |chunk, total| {
                received = received.saturating_add(chunk as u64);
                let progress = percent(received, total);
                if progress != shown {
                    shown = progress;
                    self.publish(downloading(progress));
                }
            },
            || {},
        );
        Ok(tauri::async_runtime::block_on(downloaded)?)
    }

    fn forget_download(&self) {
        *lock(&self.downloaded) = None;
        let Ok(folder) = downloads() else {
            return;
        };
        if let Err(error) = std::fs::remove_dir_all(&folder) {
            if error.kind() != std::io::ErrorKind::NotFound {
                let folder = folder.display();
                compass_log::warn(&format!("updates: cannot remove {folder}: {error}"));
            }
        }
    }

    fn install(&self, version: &str, showing: Showing) -> Result<(), String> {
        let version = version.to_owned();
        let installing = UpdateStatus::Installing {
            version: version.clone(),
        };
        if self
            .begin(|status| may_install(status, &version), installing)
            .is_none()
        {
            compass_log::info(&format!(
                "updates: Compass {version} is no longer ready to install, nothing started"
            ));
            return Ok(());
        }
        let failed = |error: anyhow::Error| format!("Cannot install Compass {version}: {error:#}");
        let (download, release) = match self.verified(&version) {
            Ok(verified) => verified,
            Err(error) => {
                self.forget_download();
                self.publish(UpdateStatus::Idle);
                return Err(failed(error));
            }
        };
        compass_log::info(&format!("updates: installing Compass {version}"));
        let mut declined = false;
        let installed = window::aside(showing, || {
            let output = output_file()?;
            match download
                .manager
                .install(&download.package, &release, &output)
            {
                Outcome::Installed => Ok(()),
                Outcome::Declined => {
                    declined = true;
                    bail!("the system got no valid password")
                }
                Outcome::Failed(reason) => bail!("{reason} (more in {})", output.display()),
            }
        });
        self.publish(UpdateStatus::Ready {
            version: version.clone(),
        });
        match installed {
            Ok(()) => {
                compass_log::info(&format!("updates: Compass {version} is installed"));
                quit::start_again(&self.app);
                Ok(())
            }
            Err(error) if declined => {
                compass_log::info(&format!("updates: nothing is installed: {error}"));
                Ok(())
            }
            Err(error) => {
                let message = failed(error);
                if showing.is_current() {
                    return Err(message);
                }
                shell::notify(
                    &self.app,
                    Severity::Error,
                    Some(code::UPDATE_FAILED),
                    &message,
                );
                Ok(())
            }
        }
    }

    fn verified(&self, version: &str) -> Result<(Download, Version)> {
        let download = lock(&self.downloaded).clone();
        let download = download
            .filter(|download| download.update.version == version)
            .context("it is not downloaded")?;
        let bytes = std::fs::read(&download.package)
            .with_context(|| format!("cannot read {}", download.package.display()))?;
        download.update.verify(&bytes)?;
        let release = Version::parse(version)?;
        Ok((download, release))
    }

    fn begin(
        &self,
        may_begin: impl FnOnce(&UpdateStatus) -> bool,
        next: UpdateStatus,
    ) -> Option<UpdateStatus> {
        let mut published = lock(&self.published);
        may_begin(&published.status).then(|| self.replace(&mut published, next))
    }

    fn publish(&self, status: UpdateStatus) {
        self.replace(&mut lock(&self.published), status);
    }

    fn replace(&self, published: &mut UpdateSnapshot, status: UpdateStatus) -> UpdateStatus {
        published.seq += 1;
        let before = std::mem::replace(&mut published.status, status);
        tray::set_update(published.status.clone());
        let _ = self.app.emit("compass://updates", published.clone());
        before
    }
}

fn may_check(status: &UpdateStatus) -> bool {
    matches!(
        status,
        UpdateStatus::Idle | UpdateStatus::Ready { .. } | UpdateStatus::Available { .. }
    )
}

fn may_install(status: &UpdateStatus, wanted: &str) -> bool {
    matches!(status, UpdateStatus::Ready { version } if version == wanted)
}

fn is_offered(running: &Version, release: &Version) -> bool {
    release > running && release.pre.is_empty()
}

fn downloads() -> Result<PathBuf> {
    let data = folders::data().context(folders::NO_DATA)?;
    Ok(data.join("updates"))
}

// What the package manager said last. "Open log folder" shows it beside the launcher's log.
fn output_file() -> Result<PathBuf> {
    let data = folders::data().context(folders::NO_DATA)?;
    Ok(data.join("logs").join("update.log"))
}

fn log_schedule(on: bool) {
    let schedule = if on {
        "checked daily"
    } else {
        "checked on request"
    };
    compass_log::info(&format!("updates: {schedule}"));
}

fn log_found(version: &str, what: &str) {
    compass_log::write(
        Severity::Info,
        Some(code::UPDATE_AVAILABLE),
        &format!("updates: Compass {version} is {what}"),
    );
}

fn log_failure(message: &str) {
    compass_log::write(
        Severity::Warning,
        Some(code::UPDATE_FAILED),
        &format!("updates: {message}"),
    );
}

#[cfg(test)]
mod tests;
