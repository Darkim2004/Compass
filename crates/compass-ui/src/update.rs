use crate::settings;
use compass_core::condition::code;
use compass_core::Severity;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};
use tauri::menu::MenuItem;
use tauri::{AppHandle, Emitter, Manager, Wry};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_updater::{Update, Updater, UpdaterExt};

const FIRST_CHECK_DELAY: Duration = Duration::from_secs(60);
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const TICK: Duration = Duration::from_secs(60 * 60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const HIDE_PATIENCE: Duration = Duration::from_secs(5);
const RELEASE_FILE: &str = "release.json";
const SETUP_FILE: &str = "setup.exe";
const UAC_DECLINED: i32 = windows_sys::Win32::Foundation::ERROR_CANCELLED as i32;
const TEMP_PREFIX: &str = "compass-update-";
const RUNNING: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    Restoring,
    Checking,
    Downloading(String),
    Ready(String),
    Available(String),
    Preparing(String),
    Installing(String),
}

impl Phase {
    fn label(&self) -> String {
        match self {
            Phase::Idle => "Check for updates".to_owned(),
            Phase::Restoring | Phase::Checking => "Checking for updates…".to_owned(),
            Phase::Downloading(version) => format!("Downloading Compass {version}…"),
            Phase::Ready(version) => format!("Install Compass {version} and restart"),
            Phase::Available(version) => format!("Download Compass {version}…"),
            Phase::Preparing(version) | Phase::Installing(version) => {
                format!("Installing Compass {version}…")
            }
        }
    }

    fn enabled(&self) -> bool {
        matches!(self, Phase::Idle | Phase::Ready(_) | Phase::Available(_))
    }

    fn busy(&self) -> bool {
        matches!(
            self,
            Phase::Restoring
                | Phase::Checking
                | Phase::Downloading(_)
                | Phase::Preparing(_)
                | Phase::Installing(_)
        )
    }

    fn status(&self, progress: Option<u8>) -> UpdateStatus {
        match self.clone() {
            Phase::Idle => UpdateStatus::Idle,
            Phase::Restoring | Phase::Checking => UpdateStatus::Checking,
            Phase::Downloading(version) => UpdateStatus::Downloading { version, progress },
            Phase::Ready(version) => UpdateStatus::Ready { version },
            Phase::Available(version) => UpdateStatus::Available { version },
            Phase::Preparing(version) | Phase::Installing(version) => {
                UpdateStatus::Installing { version }
            }
        }
    }
}

fn admit_check(phase: &Phase) -> Option<Phase> {
    (!phase.busy()).then_some(Phase::Checking)
}

fn admit_install(phase: &Phase, expected: &str) -> Option<Phase> {
    match phase {
        Phase::Ready(version) if version == expected => Some(Phase::Preparing(version.clone())),
        _ => None,
    }
}

fn percent(received: u64, total: Option<u64>) -> Option<u8> {
    let total = total.filter(|total| *total > 0)?;
    Some((received.saturating_mul(100) / total).min(100) as u8)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trigger {
    Automatic,
    Tray,
    Page,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum CheckOutcome {
    Latest { version: String },
    Found { version: String },
    Failed { message: String },
    Busy,
}

#[derive(Debug, PartialEq, Eq)]
struct Notice {
    severity: Severity,
    code: Option<&'static str>,
    message: String,
}

fn notice(trigger: Trigger, outcome: &CheckOutcome, in_app: bool) -> Option<Notice> {
    if trigger != Trigger::Tray {
        return None;
    }
    let (severity, code, message) = match outcome {
        CheckOutcome::Latest { version } => (
            Severity::Info,
            None,
            format!("Compass {version} is the latest version."),
        ),
        CheckOutcome::Found { version } if in_app => (
            Severity::Info,
            Some(code::UPDATE_AVAILABLE),
            format!(
                "Compass {version} is ready to install. Choose \"Install Compass {version} and restart\" in the Compass tray menu, or open Settings."
            ),
        ),
        CheckOutcome::Found { version } => (
            Severity::Info,
            Some(code::UPDATE_AVAILABLE),
            format!(
                "Compass {version} is available. Choose \"Download Compass {version}…\" in the Compass tray menu to get its setup program."
            ),
        ),
        CheckOutcome::Failed { message } => {
            (Severity::Error, Some(code::UPDATE_FAILED), message.clone())
        }
        CheckOutcome::Busy => return None,
    };
    Some(Notice {
        severity,
        code,
        message,
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Automatic {
    on: bool,
    generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Step {
    check: bool,
    wait: Duration,
}

fn next_step(
    automatic: Automatic,
    since: &mut Option<(u64, Instant)>,
    now: Instant,
    due: bool,
) -> Step {
    if !automatic.on {
        *since = None;
        return Step {
            check: false,
            wait: TICK,
        };
    }
    let start = match *since {
        Some((generation, start)) if generation == automatic.generation => start,
        _ => {
            *since = Some((automatic.generation, now));
            now
        }
    };
    let waited = now.saturating_duration_since(start);
    if waited < FIRST_CHECK_DELAY {
        Step {
            check: false,
            wait: FIRST_CHECK_DELAY - waited,
        }
    } else {
        Step {
            check: due,
            wait: TICK,
        }
    }
}

fn due(last: Option<SystemTime>, now: SystemTime) -> bool {
    match last {
        None => true,
        Some(last) => now
            .duration_since(last)
            .map_or(true, |elapsed| elapsed >= CHECK_INTERVAL),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum UpdateStatus {
    Idle,
    Checking,
    Downloading {
        version: String,
        progress: Option<u8>,
    },
    Ready {
        version: String,
    },
    Available {
        version: String,
    },
    Installing {
        version: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct UpdateSnapshot {
    pub seq: u64,
    pub status: UpdateStatus,
}

struct Published {
    phase: Phase,
    progress: Option<u8>,
    seq: u64,
}

impl Published {
    fn snapshot(&self) -> UpdateSnapshot {
        UpdateSnapshot {
            seq: self.seq,
            status: self.phase.status(self.progress),
        }
    }
}

#[derive(Debug, Default)]
struct TrayApplier {
    last: u64,
}

impl TrayApplier {
    fn apply(&mut self, seq: u64) -> bool {
        if seq <= self.last {
            return false;
        }
        self.last = seq;
        true
    }
}

const PENDING: u8 = 0;
const HIDING: u8 = 1;
const CANCELLED: u8 = 2;

#[derive(Debug, Default)]
pub struct HideClaim(AtomicU8);

impl HideClaim {
    pub fn claim(&self) -> bool {
        self.take(HIDING)
    }

    pub fn cancel(&self) -> bool {
        self.take(CANCELLED)
    }

    fn take(&self, next: u8) -> bool {
        self.0
            .compare_exchange(PENDING, next, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }
}

trait InstallSteps {
    fn claim(&self, version: &str) -> bool;
    fn put_back(&self, phase: Phase);
    fn flush(&self, attempt: u64) -> Result<(), String>;
    fn unseal(&self, attempt: u64);
    fn prepare(&self, version: &str) -> Result<Vec<u8>, String>;
    fn hide(&self) -> Result<(), String>;
    fn launching(&self, version: &str);
    fn launch(&self, version: &str, setup: &[u8]) -> Result<(), LaunchFailure>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum LaunchFailure {
    Declined,
    Failed(String),
}

fn launch_failure(error: std::io::Error) -> LaunchFailure {
    if error.raw_os_error() == Some(UAC_DECLINED) {
        LaunchFailure::Declined
    } else {
        LaunchFailure::Failed(error.to_string())
    }
}

#[derive(Debug, PartialEq, Eq)]
enum InstallEnd {
    Launched,
    Busy,
    Declined,
    Before(String),
    After(String),
}

fn run_install(steps: &impl InstallSteps, version: &str, attempt: u64) -> InstallEnd {
    if !steps.claim(version) {
        return InstallEnd::Busy;
    }
    let back = |phase: Phase| {
        steps.unseal(attempt);
        steps.put_back(phase);
    };
    let ready = || Phase::Ready(version.to_owned());
    if let Err(error) = steps.flush(attempt) {
        back(ready());
        return InstallEnd::Before(format!(
            "Your settings couldn't be saved, so the update wasn't installed: {error}"
        ));
    }
    let setup = match steps.prepare(version) {
        Ok(setup) => setup,
        Err(error) => {
            back(Phase::Idle);
            return InstallEnd::Before(format!("Cannot install Compass {version}: {error}"));
        }
    };
    if let Err(error) = steps.hide() {
        back(ready());
        return InstallEnd::Before(format!("The update could not start: {error}."));
    }
    steps.launching(version);
    match steps.launch(version, &setup) {
        Ok(()) => InstallEnd::Launched,
        Err(LaunchFailure::Declined) => {
            back(ready());
            InstallEnd::Declined
        }
        Err(LaunchFailure::Failed(error)) => {
            back(ready());
            InstallEnd::After(format!("Cannot install Compass {version}: {error}"))
        }
    }
}

pub struct Updates {
    app: AppHandle,
    published: Mutex<Published>,
    item: MenuItem<Wry>,
    tray: Mutex<TrayApplier>,
    in_app: bool,
    installed: bool,
    automatic: (Mutex<Automatic>, Condvar),
    cache: Option<PathBuf>,
    last_check: Mutex<Option<SystemTime>>,
    attempts: AtomicU64,
}

impl Updates {
    pub fn new(app: &AppHandle, item: MenuItem<Wry>, automatic: bool) -> Self {
        let executable = std::env::current_exe().ok();
        let installed_in: Vec<PathBuf> = [
            std::env::var_os("ProgramFiles").map(PathBuf::from),
            std::env::var_os("LOCALAPPDATA").map(|local| Path::new(&local).join("Programs")),
        ]
        .into_iter()
        .flatten()
        .collect();
        let installed = executable
            .as_deref()
            .is_some_and(|executable| settings::is_installed(executable, &installed_in));
        let in_app = executable
            .as_deref()
            .is_some_and(compass_service::installed_by_setup);
        let cache = std::env::var_os("LOCALAPPDATA")
            .map(|local| Path::new(&local).join("Compass").join("updates"));
        compass_log::info(&format!(
            "updates: {}, {}",
            if in_app {
                "installed by the setup program, updated in place"
            } else {
                "not installed by the setup program, announced only"
            },
            if automatic && installed {
                "checked daily"
            } else {
                "checked on request"
            }
        ));
        let _ = item.set_text(Phase::Restoring.label());
        let _ = item.set_enabled(Phase::Restoring.enabled());
        Self {
            app: app.clone(),
            published: Mutex::new(Published {
                phase: Phase::Restoring,
                progress: None,
                seq: 0,
            }),
            item,
            tray: Mutex::new(TrayApplier::default()),
            in_app,
            installed,
            automatic: (
                Mutex::new(Automatic {
                    on: automatic && installed,
                    generation: 0,
                }),
                Condvar::new(),
            ),
            cache,
            last_check: Mutex::new(None),
            attempts: AtomicU64::new(0),
        }
    }

    pub fn start(app: &AppHandle) {
        let thread_app = app.clone();
        let spawned = std::thread::Builder::new()
            .name("compass-updates".into())
            .spawn(move || {
                let updates = thread_app.state::<Updates>();
                remove_started_setups();
                updates.restore(&thread_app);
                updates.schedule(&thread_app);
            });
        if let Err(error) = spawned {
            compass_log::warn(&format!("cannot start the update checks: {error}"));
            app.state::<Updates>().set_phase(Phase::Idle);
        }
    }

    fn schedule(&self, app: &AppHandle) {
        let (automatic, changed) = &self.automatic;
        let lock = || automatic.lock().unwrap_or_else(|lock| lock.into_inner());
        let mut since = None;
        let mut guard = lock();
        loop {
            let last = *self.last_check.lock().unwrap();
            let step = next_step(
                *guard,
                &mut since,
                Instant::now(),
                due(last, SystemTime::now()),
            );
            if step.check {
                let seen = *guard;
                drop(guard);
                self.check(app, Trigger::Automatic);
                guard = lock();
                if *guard != seen {
                    continue;
                }
            }
            guard = changed
                .wait_timeout(guard, step.wait)
                .unwrap_or_else(|lock| lock.into_inner())
                .0;
        }
    }

    pub fn set_automatic(&self, on: bool) {
        let (automatic, changed) = &self.automatic;
        let mut state = automatic.lock().unwrap_or_else(|lock| lock.into_inner());
        let on_now = on && self.installed;
        if state.on != on_now {
            *state = Automatic {
                on: on_now,
                generation: state.generation + 1,
            };
        }
        drop(state);
        changed.notify_all();
        compass_log::info(&format!(
            "updates: {}",
            if on && self.installed {
                "checked daily"
            } else {
                "checked on request"
            }
        ));
    }

    pub fn snapshot(&self) -> UpdateSnapshot {
        self.published().snapshot()
    }

    pub fn check_from_page(app: &AppHandle) -> CheckOutcome {
        app.state::<Updates>().check(app, Trigger::Page)
    }

    pub fn install_from_page(app: &AppHandle, version: &str) -> Result<(), String> {
        let updates = app.state::<Updates>();
        let phase = updates.published().phase.clone();
        if phase == Phase::Available(version.to_owned()) {
            return open_release(app, version);
        }
        match updates.install(app, version) {
            InstallEnd::Before(message) => {
                compass_log::write(
                    Severity::Warning,
                    Some(code::UPDATE_FAILED),
                    &format!("updates: {message}"),
                );
                Err(message)
            }
            InstallEnd::After(message) => {
                crate::shell::notify(app, Severity::Error, Some(code::UPDATE_FAILED), &message);
                Ok(())
            }
            InstallEnd::Launched | InstallEnd::Busy | InstallEnd::Declined => Ok(()),
        }
    }

    pub fn choose(app: &AppHandle) {
        let phase = app.state::<Updates>().published().phase.clone();
        match phase {
            Phase::Idle => Self::in_background(app, |app, updates| {
                updates.check(app, Trigger::Tray);
            }),
            Phase::Ready(version) => Self::in_background(app, move |app, updates| {
                if let InstallEnd::Before(message) | InstallEnd::After(message) =
                    updates.install(app, &version)
                {
                    crate::shell::notify(app, Severity::Error, Some(code::UPDATE_FAILED), &message);
                }
            }),
            Phase::Available(version) => {
                if let Err(message) = open_release(app, &version) {
                    crate::shell::notify(app, Severity::Error, Some(code::ACTION_FAILED), &message);
                }
            }
            Phase::Restoring
            | Phase::Checking
            | Phase::Downloading(_)
            | Phase::Preparing(_)
            | Phase::Installing(_) => {}
        }
    }

    fn in_background(app: &AppHandle, work: impl FnOnce(&AppHandle, &Updates) + Send + 'static) {
        let app = app.clone();
        let spawned = std::thread::Builder::new()
            .name("compass-update".into())
            .spawn(move || work(&app, &app.state::<Updates>()));
        if let Err(error) = spawned {
            compass_log::warn(&format!("cannot start the update: {error}"));
        }
    }

    fn published(&self) -> MutexGuard<'_, Published> {
        self.published
            .lock()
            .unwrap_or_else(|lock| lock.into_inner())
    }

    fn transition(&self, decide: impl FnOnce(&Phase) -> Option<Phase>) -> Option<Phase> {
        let mut published = self.published();
        let next = decide(&published.phase)?;
        let previous = std::mem::replace(&mut published.phase, next);
        published.progress = None;
        published.seq += 1;
        let snapshot = published.snapshot();
        let tray = (published.phase.label(), published.phase.enabled());
        drop(published);
        self.publish(snapshot, Some(tray));
        Some(previous)
    }

    fn set_phase(&self, phase: Phase) {
        self.transition(|_| Some(phase));
    }

    fn progress(&self, progress: Option<u8>) {
        let mut published = self.published();
        if !matches!(published.phase, Phase::Downloading(_)) || published.progress == progress {
            return;
        }
        published.progress = progress;
        published.seq += 1;
        let snapshot = published.snapshot();
        drop(published);
        self.publish(snapshot, None);
    }

    fn publish(&self, snapshot: UpdateSnapshot, tray: Option<(String, bool)>) {
        if let Some((label, enabled)) = tray {
            let (app, item, seq) = (self.app.clone(), self.item.clone(), snapshot.seq);
            let posted = self.app.run_on_main_thread(move || {
                let updates = app.state::<Updates>();
                let mut applier = updates.tray.lock().unwrap_or_else(|lock| lock.into_inner());
                if applier.apply(seq) {
                    let _ = item.set_text(label);
                    let _ = item.set_enabled(enabled);
                }
            });
            if let Err(error) = posted {
                compass_log::warn(&format!("updates: cannot update the tray item: {error}"));
            }
        }
        let _ = self.app.emit("compass://updates", snapshot);
    }

    fn updater(&self, app: &AppHandle) -> anyhow::Result<Updater> {
        let feed = compass_service::release::feed_url();
        let feed = feed
            .parse()
            .map_err(|error| anyhow::anyhow!("the update feed {feed} is not a URL: {error}"))?;
        let parse = |version: Option<String>| {
            version.and_then(|version| semver::Version::parse(version.trim()).ok())
        };
        let recorded = if self.in_app {
            let versions = compass_service::setup_versions();
            Recorded {
                completed: parse(versions.completed),
                displayed: parse(versions.displayed),
            }
        } else {
            Recorded::default()
        };
        Ok(app
            .updater_builder()
            .endpoints(vec![feed])?
            .timeout(REQUEST_TIMEOUT)
            .version_comparator(move |running, release| {
                offered(&running, &recorded, &release.version)
            })
            .build()?)
    }

    fn restore(&self, app: &AppHandle) {
        let restored = (|| -> anyhow::Result<Option<Update>> {
            let Some(cache) = self.cache.as_ref().filter(|cache| cache.exists()) else {
                return Ok(None);
            };
            if !self.in_app {
                self.clear_cache();
                return Ok(None);
            }
            let release = serde_json::from_slice(&std::fs::read(cache.join(RELEASE_FILE))?)?;
            let Some(update) = self.updater(app)?.restore_update(release)? else {
                self.clear_cache();
                return Ok(None);
            };
            update.verify(&std::fs::read(cache.join(SETUP_FILE))?)?;
            Ok(Some(update))
        })();
        match restored {
            Ok(Some(update)) => {
                compass_log::write(
                    Severity::Info,
                    Some(code::UPDATE_AVAILABLE),
                    &format!("updates: Compass {} is downloaded", update.version),
                );
                self.set_phase(Phase::Ready(update.version.clone()));
            }
            Ok(None) => self.set_phase(Phase::Idle),
            Err(error) => {
                compass_log::write(
                    Severity::Warning,
                    Some(code::UPDATE_FAILED),
                    &format!("updates: the downloaded update is unusable, removed: {error:#}"),
                );
                self.clear_cache();
                self.set_phase(Phase::Idle);
            }
        }
    }

    fn check(&self, app: &AppHandle, trigger: Trigger) -> CheckOutcome {
        let outcome = self.checked(app);
        match notice(trigger, &outcome, self.in_app) {
            Some(notice) => {
                crate::shell::notify(app, notice.severity, notice.code, &notice.message)
            }
            None => {
                if let CheckOutcome::Failed { message } = &outcome {
                    compass_log::write(
                        Severity::Warning,
                        Some(code::UPDATE_FAILED),
                        &format!("updates: {message}"),
                    );
                }
            }
        }
        outcome
    }

    fn checked(&self, app: &AppHandle) -> CheckOutcome {
        let Some(previous) = self.transition(admit_check) else {
            return CheckOutcome::Busy;
        };
        *self.last_check.lock().unwrap() = Some(SystemTime::now());
        let checked = self
            .updater(app)
            .and_then(|updater| Ok(tauri::async_runtime::block_on(updater.check())?));
        let mut update = match checked {
            Ok(Some(update)) => update,
            Ok(None) => {
                compass_log::info("updates: Compass is up to date");
                if matches!(previous, Phase::Ready(_)) {
                    self.clear_cache();
                }
                self.set_phase(Phase::Idle);
                return CheckOutcome::Latest {
                    version: RUNNING.to_owned(),
                };
            }
            Err(error) => {
                self.set_phase(previous);
                return CheckOutcome::Failed {
                    message: format!("Cannot check for updates: {error}"),
                };
            }
        };
        let version = update.version.clone();
        let found = CheckOutcome::Found {
            version: version.clone(),
        };
        if previous == Phase::Ready(version.clone()) {
            self.set_phase(previous);
            return found;
        }
        if !self.in_app {
            compass_log::write(
                Severity::Info,
                Some(code::UPDATE_AVAILABLE),
                &format!("updates: Compass {version} is available"),
            );
            self.set_phase(Phase::Available(version));
            return found;
        }
        self.set_phase(Phase::Downloading(version.clone()));
        // The check's deadline is not carried into the update it returns.
        update.timeout = Some(REQUEST_TIMEOUT);
        let mut received = 0u64;
        let downloaded = tauri::async_runtime::block_on(update.download(
            |chunk, total| {
                received = received.saturating_add(chunk as u64);
                self.progress(percent(received, total));
            },
            || {},
        ));
        let setup = match downloaded {
            Ok(setup) => setup,
            Err(error) => {
                self.set_phase(previous);
                return CheckOutcome::Failed {
                    message: format!("Cannot download Compass {version}: {error}"),
                };
            }
        };
        if let Err(error) = self.save(&update, &setup) {
            self.clear_cache();
            self.set_phase(Phase::Idle);
            return CheckOutcome::Failed {
                message: format!("Cannot keep the download of Compass {version}: {error:#}"),
            };
        }
        compass_log::write(
            Severity::Info,
            Some(code::UPDATE_AVAILABLE),
            &format!("updates: Compass {version} is downloaded"),
        );
        self.set_phase(Phase::Ready(version));
        found
    }

    fn save(&self, update: &Update, setup: &[u8]) -> anyhow::Result<()> {
        let cache = self
            .cache
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("LOCALAPPDATA is not set"))?;
        self.clear_cache();
        std::fs::create_dir_all(cache)?;
        let partial = cache.join(format!("{SETUP_FILE}.part"));
        std::fs::write(&partial, setup)?;
        std::fs::rename(&partial, cache.join(SETUP_FILE))?;
        std::fs::write(
            cache.join(RELEASE_FILE),
            serde_json::to_vec(&update.raw_json)?,
        )?;
        Ok(())
    }

    fn clear_cache(&self) {
        if let Some(cache) = &self.cache {
            if let Err(error) = std::fs::remove_dir_all(cache) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    compass_log::warn(&format!(
                        "updates: cannot remove {}: {error}",
                        cache.display()
                    ));
                }
            }
        }
    }

    fn prepared(&self, app: &AppHandle, version: &str) -> anyhow::Result<Vec<u8>> {
        let cache = self
            .cache
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("LOCALAPPDATA is not set"))?;
        let release = serde_json::from_slice(&std::fs::read(cache.join(RELEASE_FILE))?)?;
        let update = self
            .updater(app)?
            .restore_update(release)?
            .ok_or_else(|| anyhow::anyhow!("it is no longer newer than this version"))?;
        if update.version != version {
            anyhow::bail!("the download is of Compass {}", update.version);
        }
        let setup = std::fs::read(cache.join(SETUP_FILE))?;
        update.verify(&setup)?;
        Ok(setup)
    }

    fn install(&self, app: &AppHandle, version: &str) -> InstallEnd {
        let attempt = self.attempts.fetch_add(1, Ordering::SeqCst) + 1;
        let end = run_install(&AppSteps { app, updates: self }, version, attempt);
        match &end {
            InstallEnd::Launched => {
                app.cleanup_before_exit();
                std::process::exit(0);
            }
            InstallEnd::Busy => compass_log::info(&format!(
                "updates: Compass {version} is no longer ready to install, nothing started"
            )),
            InstallEnd::Declined => {
                compass_log::info("updates: the installation was cancelled at the UAC prompt")
            }
            InstallEnd::Before(_) | InstallEnd::After(_) => {}
        }
        end
    }
}

struct AppSteps<'a> {
    app: &'a AppHandle,
    updates: &'a Updates,
}

impl InstallSteps for AppSteps<'_> {
    fn claim(&self, version: &str) -> bool {
        self.updates
            .transition(|phase| admit_install(phase, version))
            .is_some()
    }

    fn put_back(&self, phase: Phase) {
        self.updates.set_phase(phase);
    }

    fn flush(&self, attempt: u64) -> Result<(), String> {
        crate::shell::flush_settings(self.app, attempt)
    }

    fn unseal(&self, attempt: u64) {
        crate::shell::unseal_settings(self.app, attempt);
    }

    fn prepare(&self, version: &str) -> Result<Vec<u8>, String> {
        self.updates.prepared(self.app, version).map_err(|error| {
            self.updates.clear_cache();
            format!("{error:#}")
        })
    }

    fn hide(&self) -> Result<(), String> {
        crate::shell::hide_for_install(self.app, HIDE_PATIENCE)
    }

    fn launching(&self, version: &str) {
        compass_log::info(&format!("updates: installing Compass {version}"));
        self.updates
            .set_phase(Phase::Installing(version.to_owned()));
    }

    fn launch(&self, version: &str, setup: &[u8]) -> Result<(), LaunchFailure> {
        // Not `Update::install`: it runs `cleanup_before_exit` first, and a
        // declined UAC prompt then left a launcher with no tray icon.
        start_setup(version, setup)
    }
}

fn open_release(app: &AppHandle, version: &str) -> Result<(), String> {
    let page = compass_service::release::release_page(version);
    app.opener()
        .open_url(&page, None::<&str>)
        .map_err(|error| format!("Cannot open {page}: {error}"))
}

#[derive(Clone, Debug, Default)]
struct Recorded {
    completed: Option<semver::Version>,
    displayed: Option<semver::Version>,
}

fn offered(running: &semver::Version, recorded: &Recorded, release: &semver::Version) -> bool {
    let installed = recorded
        .completed
        .as_ref()
        .map_or(running, |completed| completed.min(running));
    let floor = recorded
        .displayed
        .as_ref()
        .map_or(running, |displayed| displayed.max(running));
    release >= floor && release > installed
}

fn setup_parameters(hidden: bool) -> String {
    let mut parameters = String::from("/P /UPDATE /R");
    if hidden {
        parameters.push_str(" /ARGS ");
        parameters.push_str(compass_service::startup::HIDDEN_ARGUMENT);
    }
    parameters
}

fn start_setup(version: &str, setup: &[u8]) -> Result<(), LaunchFailure> {
    let folder =
        std::env::temp_dir().join(format!("{TEMP_PREFIX}{version}-{}", std::process::id()));
    let file = stage(&folder, version, setup).map_err(|error| {
        let _ = std::fs::remove_dir_all(&folder);
        LaunchFailure::Failed(format!("the setup could not be written: {error}"))
    })?;
    let hidden =
        std::env::args().any(|argument| argument == compass_service::startup::HIDDEN_ARGUMENT);
    let started = shell_open(&file, &setup_parameters(hidden));
    if started.is_err() {
        let _ = std::fs::remove_dir_all(&folder);
    }
    started.map_err(launch_failure)
}

fn stage(folder: &Path, version: &str, setup: &[u8]) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(folder)?;
    let file = folder.join(format!("Compass_{version}_x64-setup.exe"));
    std::fs::write(&file, setup)?;
    Ok(file)
}

fn shell_open(file: &Path, parameters: &str) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOW;
    let wide = |text: &std::ffi::OsStr| text.encode_wide().chain(Some(0)).collect::<Vec<u16>>();
    let (operation, path, parameters) = (
        wide("open".as_ref()),
        wide(file.as_os_str()),
        wide(parameters.as_ref()),
    );
    // SAFETY: all zeroes is a valid SHELLEXECUTEINFOW: null pointers and handles.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOASYNC;
    info.lpVerb = operation.as_ptr();
    info.lpFile = path.as_ptr();
    info.lpParameters = parameters.as_ptr();
    info.nShow = SW_SHOW;
    // SAFETY: `info` is initialised, its strings are NUL-terminated and outlive
    // the call; no window or directory is passed.
    if unsafe { ShellExecuteExW(&mut info) } != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn remove_started_setups() {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name().to_string_lossy().starts_with(TEMP_PREFIX) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
mod tests;
