use crate::settings;
use compass_core::condition::code;
use compass_core::Severity;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tauri::menu::MenuItem;
use tauri::{AppHandle, Emitter, Manager, Wry};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_updater::{Update, Updater, UpdaterExt};

const FIRST_CHECK_DELAY: Duration = Duration::from_secs(60);
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const TICK: Duration = Duration::from_secs(60 * 60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const RELEASE_FILE: &str = "release.json";
const SETUP_FILE: &str = "setup.exe";
const ACCESS_DENIED: i32 = 5;
const TEMP_PREFIX: &str = "compass-update-";

#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    Checking,
    Downloading(String),
    Ready(String),
    Available(String),
    Installing(String),
}

impl Phase {
    fn label(&self) -> String {
        match self {
            Phase::Idle => "Check for updates".to_owned(),
            Phase::Checking => "Checking for updates…".to_owned(),
            Phase::Downloading(version) => format!("Downloading Compass {version}…"),
            Phase::Ready(version) => format!("Install Compass {version} and restart"),
            Phase::Available(version) => format!("Download Compass {version}…"),
            Phase::Installing(version) => format!("Installing Compass {version}…"),
        }
    }

    fn enabled(&self) -> bool {
        matches!(self, Phase::Idle | Phase::Ready(_) | Phase::Available(_))
    }

    fn busy(&self) -> bool {
        matches!(
            self,
            Phase::Checking | Phase::Downloading(_) | Phase::Installing(_)
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trigger {
    Automatic,
    Manual,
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

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "state", content = "version", rename_all = "snake_case")]
pub enum UpdateStatus {
    Idle,
    Checking,
    Downloading(String),
    Ready(String),
    Available(String),
    Installing(String),
}

impl From<&Phase> for UpdateStatus {
    fn from(phase: &Phase) -> Self {
        match phase.clone() {
            Phase::Idle => Self::Idle,
            Phase::Checking => Self::Checking,
            Phase::Downloading(version) => Self::Downloading(version),
            Phase::Ready(version) => Self::Ready(version),
            Phase::Available(version) => Self::Available(version),
            Phase::Installing(version) => Self::Installing(version),
        }
    }
}

pub struct Updates {
    app: AppHandle,
    phase: Mutex<Phase>,
    item: MenuItem<Wry>,
    in_app: bool,
    installed: bool,
    automatic: (Mutex<Automatic>, Condvar),
    cache: Option<PathBuf>,
    last_check: Mutex<Option<SystemTime>>,
    announced: Mutex<Option<String>>,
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
        Self {
            app: app.clone(),
            phase: Mutex::new(Phase::Idle),
            item,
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
            announced: Mutex::new(None),
        }
    }

    pub fn start(app: &AppHandle) {
        let app = app.clone();
        let spawned = std::thread::Builder::new()
            .name("compass-updates".into())
            .spawn(move || {
                let updates = app.state::<Updates>();
                remove_started_setups();
                updates.restore(&app);
                updates.schedule(&app);
            });
        if let Err(error) = spawned {
            compass_log::warn(&format!("cannot start the update checks: {error}"));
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

    pub fn status(&self) -> UpdateStatus {
        UpdateStatus::from(&*self.phase.lock().unwrap())
    }

    pub fn check_now(app: &AppHandle) {
        if *app.state::<Updates>().phase.lock().unwrap() == Phase::Idle {
            Self::in_background(app, |app, updates| updates.check(app, Trigger::Manual));
        }
    }

    pub fn choose(app: &AppHandle) {
        let phase = app.state::<Updates>().phase.lock().unwrap().clone();
        match phase {
            Phase::Idle => {
                Self::in_background(app, |app, updates| updates.check(app, Trigger::Manual))
            }
            Phase::Ready(version) => {
                Self::in_background(app, move |app, updates| updates.install(app, &version))
            }
            Phase::Available(version) => {
                let page = compass_service::release::release_page(&version);
                if let Err(error) = app.opener().open_url(&page, None::<&str>) {
                    crate::shell::notify(
                        app,
                        Severity::Error,
                        Some(code::ACTION_FAILED),
                        &format!("Cannot open {page}: {error}"),
                    );
                }
            }
            Phase::Checking | Phase::Downloading(_) | Phase::Installing(_) => {}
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

    fn set_phase(&self, phase: Phase) {
        self.show_phase(&phase);
        *self.phase.lock().unwrap() = phase;
    }

    fn begin(&self, next: Phase) -> Option<Phase> {
        let mut phase = self.phase.lock().unwrap();
        if phase.busy() {
            return None;
        }
        let previous = std::mem::replace(&mut *phase, next.clone());
        drop(phase);
        self.show_phase(&next);
        Some(previous)
    }

    fn show_phase(&self, phase: &Phase) {
        let _ = self.item.set_text(phase.label());
        let _ = self.item.set_enabled(phase.enabled());
        let _ = self
            .app
            .emit("compass://updates", UpdateStatus::from(phase));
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
        let Some(cache) = &self.cache else {
            return;
        };
        if !cache.exists() {
            return;
        }
        let restored = (|| -> anyhow::Result<Option<Update>> {
            if !self.in_app {
                return Ok(None);
            }
            let release = serde_json::from_slice(&std::fs::read(cache.join(RELEASE_FILE))?)?;
            let Some(update) = self.updater(app)?.restore_update(release)? else {
                return Ok(None);
            };
            update.verify(&std::fs::read(cache.join(SETUP_FILE))?)?;
            Ok(Some(update))
        })();
        match restored {
            Ok(Some(update)) => {
                compass_log::info(&format!(
                    "updates: Compass {} is downloaded",
                    update.version
                ));
                self.set_phase(Phase::Ready(update.version.clone()));
                self.announce(app, &update.version);
            }
            Ok(None) => self.clear_cache(),
            Err(error) => {
                compass_log::write(
                    Severity::Warning,
                    Some(code::UPDATE_FAILED),
                    &format!("updates: the downloaded update is unusable, removed: {error:#}"),
                );
                self.clear_cache();
            }
        }
    }

    fn check(&self, app: &AppHandle, trigger: Trigger) {
        let Some(previous) = self.begin(Phase::Checking) else {
            return;
        };
        *self.last_check.lock().unwrap() = Some(SystemTime::now());
        let checked = self
            .updater(app)
            .and_then(|updater| Ok(tauri::async_runtime::block_on(updater.check())?));
        let update = match checked {
            Ok(Some(update)) => update,
            Ok(None) => {
                compass_log::info("updates: Compass is up to date");
                if matches!(previous, Phase::Ready(_)) {
                    self.clear_cache();
                }
                self.set_phase(Phase::Idle);
                if trigger == Trigger::Manual {
                    crate::shell::notify(
                        app,
                        Severity::Info,
                        None,
                        &format!(
                            "Compass {} is the latest version.",
                            env!("CARGO_PKG_VERSION")
                        ),
                    );
                }
                return;
            }
            Err(error) => {
                self.set_phase(previous);
                self.failed(app, trigger, &format!("Cannot check for updates: {error}"));
                return;
            }
        };
        let version = update.version.clone();
        if previous == Phase::Ready(version.clone()) {
            self.set_phase(previous);
            return;
        }
        if !self.in_app {
            compass_log::write(
                Severity::Info,
                Some(code::UPDATE_AVAILABLE),
                &format!("updates: Compass {version} is available"),
            );
            self.set_phase(Phase::Available(version.clone()));
            self.announce(app, &version);
            return;
        }
        self.set_phase(Phase::Downloading(version.clone()));
        let setup = match tauri::async_runtime::block_on(update.download(|_, _| {}, || {})) {
            Ok(setup) => setup,
            Err(error) => {
                self.set_phase(previous);
                self.failed(
                    app,
                    trigger,
                    &format!("Cannot download Compass {version}: {error}"),
                );
                return;
            }
        };
        if let Err(error) = self.save(&update, &setup) {
            self.clear_cache();
            self.set_phase(Phase::Idle);
            self.failed(
                app,
                trigger,
                &format!("Cannot keep the download of Compass {version}: {error:#}"),
            );
            return;
        }
        compass_log::write(
            Severity::Info,
            Some(code::UPDATE_AVAILABLE),
            &format!("updates: Compass {version} is downloaded"),
        );
        self.set_phase(Phase::Ready(version.clone()));
        self.announce(app, &version);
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

    fn install(&self, app: &AppHandle, version: &str) {
        if self.begin(Phase::Installing(version.to_owned())).is_none() {
            return;
        }
        let Some(cache) = self.cache.clone() else {
            self.set_phase(Phase::Idle);
            return;
        };
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.hide();
        }
        let prepared = (|| -> anyhow::Result<(Update, Vec<u8>)> {
            let release = serde_json::from_slice(&std::fs::read(cache.join(RELEASE_FILE))?)?;
            let update = self
                .updater(app)?
                .restore_update(release)?
                .ok_or_else(|| anyhow::anyhow!("it is no longer newer than this version"))?;
            let setup = std::fs::read(cache.join(SETUP_FILE))?;
            Ok((update, setup))
        })();
        let (update, setup) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                self.clear_cache();
                self.set_phase(Phase::Idle);
                self.failed(
                    app,
                    Trigger::Manual,
                    &format!("Cannot install Compass {version}: {error:#}"),
                );
                return;
            }
        };
        if let Err(error) = update.verify(&setup) {
            self.clear_cache();
            self.set_phase(Phase::Idle);
            self.failed(
                app,
                Trigger::Manual,
                &format!("Cannot install Compass {version}: {error}"),
            );
            return;
        }
        compass_log::info(&format!("updates: installing Compass {version}"));
        // Not `Update::install`: it runs `cleanup_before_exit` first, and a
        // declined UAC prompt then left a launcher with no tray icon.
        match start_setup(version, &setup) {
            Ok(()) => {
                app.cleanup_before_exit();
                std::process::exit(0);
            }
            Err(error) if error.raw_os_error() == Some(ACCESS_DENIED) => {
                compass_log::info("updates: the installation was cancelled at the UAC prompt");
                self.set_phase(Phase::Ready(version.to_owned()));
            }
            Err(error) => {
                self.set_phase(Phase::Ready(version.to_owned()));
                self.failed(
                    app,
                    Trigger::Manual,
                    &format!("Cannot install Compass {version}: {error}"),
                );
            }
        }
    }

    fn announce(&self, app: &AppHandle, version: &str) {
        let mut announced = self.announced.lock().unwrap();
        if announced.as_deref() == Some(version) {
            return;
        }
        *announced = Some(version.to_owned());
        drop(announced);
        let message = if self.in_app {
            format!(
                "Compass {version} is ready to install. Choose \"Install Compass {version} and restart\" in the Compass tray menu."
            )
        } else {
            format!(
                "Compass {version} is available. Choose \"Download Compass {version}\" in the Compass tray menu to get its setup program."
            )
        };
        crate::shell::notify(app, Severity::Info, Some(code::UPDATE_AVAILABLE), &message);
    }

    fn failed(&self, app: &AppHandle, trigger: Trigger, message: &str) {
        match trigger {
            Trigger::Manual => {
                crate::shell::notify(app, Severity::Error, Some(code::UPDATE_FAILED), message)
            }
            Trigger::Automatic => compass_log::write(
                Severity::Warning,
                Some(code::UPDATE_FAILED),
                &format!("updates: {message}"),
            ),
        }
    }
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

fn start_setup(version: &str, setup: &[u8]) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOW;
    let folder =
        std::env::temp_dir().join(format!("{TEMP_PREFIX}{version}-{}", std::process::id()));
    std::fs::create_dir_all(&folder)?;
    let file = folder.join(format!("Compass_{version}_x64-setup.exe"));
    std::fs::write(&file, setup)?;
    let hidden =
        std::env::args().any(|argument| argument == compass_service::startup::HIDDEN_ARGUMENT);
    let wide = |text: &std::ffi::OsStr| text.encode_wide().chain(Some(0)).collect::<Vec<u16>>();
    let (operation, path, parameters) = (
        wide("open".as_ref()),
        wide(file.as_os_str()),
        wide(setup_parameters(hidden).as_ref()),
    );
    // SAFETY: the strings are NUL-terminated and outlive the call; no window
    // or directory is passed.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            operation.as_ptr(),
            path.as_ptr(),
            parameters.as_ptr(),
            std::ptr::null(),
            SW_SHOW,
        )
    } as isize;
    if result > 32 {
        return Ok(());
    }
    let _ = std::fs::remove_dir_all(&folder);
    // ShellExecuteW's codes up to 32 share their values with the Win32 errors.
    Err(std::io::Error::from_raw_os_error(result as i32))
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
