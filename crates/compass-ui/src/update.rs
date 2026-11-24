//! Updates (issue #88): the launcher looks for a newer release in the update
//! feed (`compass_service::release::feed_url`), downloads and verifies its
//! setup program in the background, and offers it from the tray. Installing
//! waits for the user to choose it: the setup runs as an upgrade in passive
//! mode (`/P /UPDATE /R`), Windows asks for administrator rights, and the
//! launcher exits; the setup restarts it.
//!
//! Only a copy installed by the setup program (`installed_by_setup`) is
//! updated in place. Another copy (from `compass service install`, or a
//! build) is only told that a newer version exists, and the tray item opens
//! its release page.
//!
//! The setup's updater signature is checked against the public key built
//! into the launcher (`plugins.updater.pubkey` in `tauri.conf.json`) when it
//! is downloaded and again before it runs, and the signature must name the
//! version the feed announces (`requireSignedVersion`). A verified download
//! waits in `%LOCALAPPDATA%\Compass\updates` (the release as the feed gave
//! it, and the setup), so it survives a restart of the launcher.

use crate::settings;
use compass_core::condition::code;
use compass_core::Severity;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};
use tauri::menu::MenuItem;
use tauri::{AppHandle, Manager, Wry};
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_updater::{Update, Updater, UpdaterExt};

/// The first automatic check waits this long after the launcher starts, so it
/// does not compete with the rest of a login.
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(60);
/// Automatic checks: about once a day while the launcher runs.
const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// How often the schedule looks at the clock. The wall clock, not a sleep of
/// a day, so that time spent asleep or hibernated counts.
const TICK: Duration = Duration::from_secs(60 * 60);
/// The most a check or a download may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// The cached release (the feed's JSON) and its setup program.
const RELEASE_FILE: &str = "release.json";
const SETUP_FILE: &str = "setup.exe";
/// `ShellExecuteW`'s code when the UAC prompt was declined (`SE_ERR_ACCESSDENIED`).
const ACCESS_DENIED: i32 = 5;
/// The folders under `%TEMP%` that started setups are written to.
const TEMP_PREFIX: &str = "compass-update-";

/// Where the update stands; the tray item shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    Checking,
    Downloading(String),
    /// Downloaded, verified and cached: the tray item installs it.
    Ready(String),
    /// Newer, but this copy is not the setup's: the tray item opens its
    /// release page.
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

    /// Whether choosing the item does something now.
    fn enabled(&self) -> bool {
        matches!(self, Phase::Idle | Phase::Ready(_) | Phase::Available(_))
    }

    /// Whether a check, a download or an installation is under way.
    fn busy(&self) -> bool {
        matches!(
            self,
            Phase::Checking | Phase::Downloading(_) | Phase::Installing(_)
        )
    }
}

/// Who asked for a check: an automatic check that fails is only logged,
/// while one asked for from the tray always answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Trigger {
    Automatic,
    Manual,
}

/// Whether an automatic check is due: never checked, a day since the last
/// one, or a clock that went back.
fn due(last: Option<SystemTime>, now: SystemTime) -> bool {
    match last {
        None => true,
        Some(last) => now
            .duration_since(last)
            .map_or(true, |elapsed| elapsed >= CHECK_INTERVAL),
    }
}

/// The launcher's updates, managed as Tauri state.
pub struct Updates {
    phase: Mutex<Phase>,
    item: MenuItem<Wry>,
    /// Installed by the setup program: updated in place.
    in_app: bool,
    /// Checks without being asked (`updates` in the settings, and an
    /// installed copy).
    automatic: bool,
    /// `%LOCALAPPDATA%\Compass\updates`.
    cache: Option<PathBuf>,
    last_check: Mutex<Option<SystemTime>>,
    /// The version last announced, so each is announced once per run.
    announced: Mutex<Option<String>>,
}

impl Updates {
    /// The updates of this copy, shown by `item` (the tray menu's update
    /// item). `automatic` is the `updates` setting.
    pub fn new(item: MenuItem<Wry>, automatic: bool) -> Self {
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
            phase: Mutex::new(Phase::Idle),
            item,
            in_app,
            automatic: automatic && installed,
            cache,
            last_check: Mutex::new(None),
            announced: Mutex::new(None),
        }
    }

    /// Offer an update downloaded by an earlier run, and start the daily
    /// checks.
    pub fn start(app: &AppHandle) {
        let app = app.clone();
        let spawned = std::thread::Builder::new()
            .name("compass-updates".into())
            .spawn(move || {
                let updates = app.state::<Updates>();
                remove_started_setups();
                updates.restore(&app);
                if !updates.automatic {
                    return;
                }
                std::thread::sleep(FIRST_CHECK_DELAY);
                loop {
                    let last = *updates.last_check.lock().unwrap();
                    if due(last, SystemTime::now()) {
                        updates.check(&app, Trigger::Automatic);
                    }
                    std::thread::sleep(TICK);
                }
            });
        if let Err(error) = spawned {
            compass_log::warn(&format!("cannot start the update checks: {error}"));
        }
    }

    /// The tray item was chosen.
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

    /// Run `work` off the UI thread: it waits on the network and the disk.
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
        let _ = self.item.set_text(phase.label());
        let _ = self.item.set_enabled(phase.enabled());
        *self.phase.lock().unwrap() = phase;
    }

    /// Enter `next` unless something is under way; the phase it replaced.
    fn begin(&self, next: Phase) -> Option<Phase> {
        let mut phase = self.phase.lock().unwrap();
        if phase.busy() {
            return None;
        }
        let previous = std::mem::replace(&mut *phase, next.clone());
        drop(phase);
        let _ = self.item.set_text(next.label());
        let _ = self.item.set_enabled(next.enabled());
        Some(previous)
    }

    fn updater(&self, app: &AppHandle) -> anyhow::Result<Updater> {
        let feed = compass_service::release::feed_url();
        let feed = feed
            .parse()
            .map_err(|error| anyhow::anyhow!("the update feed {feed} is not a URL: {error}"))?;
        // In the setup's installation, also what its entry records: read at
        // each check and again just before a setup is started, as another
        // setup may have run meanwhile.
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

    /// Offer the update a previous run downloaded, if it is still newer and
    /// still verifies; otherwise remove it.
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

    /// Look for a newer version; download it when this copy is updated in
    /// place.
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
                // A cached update the feed no longer offers was withdrawn.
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
        // Verified by the plugin before it returns.
        let setup = match tauri::async_runtime::block_on(update.download(|_, _| {}, || {})) {
            Ok(setup) => setup,
            Err(error) => {
                // An update downloaded earlier stays offered.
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

    /// Keep a verified download for the tray item and for the next run: the
    /// setup first, then the release that names it.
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

    /// Run the cached setup as an upgrade. On success the process exits here,
    /// once the setup has started.
    ///
    /// The setup is started here, not by the plugin's `Update::install`:
    /// that runs Tauri's `cleanup_before_exit` (which removes the tray icon
    /// and clears the resource tables) before it starts the setup, so a
    /// declined UAC prompt left a launcher with no tray icon still holding the
    /// hotkey (seen on the VM, 2026-11-24). The plugin still verifies the
    /// setup (`Update::verify`), and the arguments are the ones it passes in
    /// passive mode.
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
        // The cached setup must still verify, just before it runs.
        if let Err(error) = update.verify(&setup) {
            // Download it again later.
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
        match start_setup(version, &setup) {
            Ok(()) => {
                // The setup ends the remaining launchers and starts the new
                // one (`/R`).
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

    /// Tell the user about `version` once per run.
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

    /// A check, a download or an installation failed: said to the user when
    /// they asked for it, only logged otherwise.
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

/// What the setup program's Installed apps entry records
/// (`compass_service::SetupVersions`), as versions.
#[derive(Clone, Debug, Default)]
struct Recorded {
    /// The version a setup last installed completely (`CompassVersion`).
    completed: Option<semver::Version>,
    /// `DisplayVersion`, written before a setup has finished.
    displayed: Option<semver::Version>,
}

/// Whether `release` is offered to a launcher of version `running`.
///
/// - It must be newer than the installation: the lower of the launcher's
///   version and the one a setup last completed. A setup that failed partway
///   may have replaced the launcher but not the rest (seen on the VM,
///   2026-11-24): the release it was installing is then no newer than the
///   launcher, but newer than the installation, and is offered again to
///   complete it.
/// - It is never older than the running launcher, nor than `DisplayVersion`:
///   the template refuses such a setup in passive mode (a downgrade) in
///   `.onInit`, before any hook runs, so the launcher, which exits once the
///   setup has started, would not be started again.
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

/// The setup's arguments: passive mode (a progress window, no questions; the
/// setup can still ask for elevation, which `/S` cannot), an upgrade that
/// keeps everything (`/UPDATE`), and the launcher started again when it is
/// done (`/R`), hidden in the tray if this one was (`/ARGS --hidden`). These
/// are what the plugin passes in passive mode.
fn setup_parameters(hidden: bool) -> String {
    let mut parameters = String::from("/P /UPDATE /R");
    if hidden {
        parameters.push_str(" /ARGS ");
        parameters.push_str(compass_service::startup::HIDDEN_ARGUMENT);
    }
    parameters
}

/// Write the verified setup to a folder of its own under `%TEMP%` and start
/// it. Windows asks for elevation before it starts (the setup requires
/// administrator rights), so a declined prompt is an error
/// (`ACCESS_DENIED`), and nothing has started.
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
    // ShellExecuteW's codes up to 32 share their values with the Win32
    // errors they stand for (file not found, access denied, ...).
    Err(std::io::Error::from_raw_os_error(result as i32))
}

/// Remove the setups earlier runs started from `%TEMP%`. One still running
/// is in use and stays.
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
mod tests {
    use super::*;

    #[test]
    fn a_partly_installed_release_is_offered_again_and_nothing_older() {
        let version = |text: &str| semver::Version::parse(text).unwrap();
        let (v100, v101, v102) = (version("1.0.0"), version("1.0.1"), version("1.0.2"));
        let recorded = |completed: Option<&semver::Version>,
                        displayed: Option<&semver::Version>| Recorded {
            completed: completed.cloned(),
            displayed: displayed.cloned(),
        };
        let complete = |at: &semver::Version| recorded(Some(at), Some(at));
        // An ordinary update, with or without the setup's entry.
        assert!(offered(&v100, &complete(&v100), &v101));
        assert!(offered(&v100, &Recorded::default(), &v101));
        assert!(!offered(&v101, &complete(&v101), &v101));
        assert!(!offered(&v101, &Recorded::default(), &v101));
        // A setup of 1.0.1 replaced the launcher, then failed while copying
        // (both values still 1.0.0) or in its service step (DisplayVersion
        // already 1.0.1): the same release completes it.
        assert!(offered(&v101, &complete(&v100), &v101));
        assert!(offered(&v101, &recorded(Some(&v100), Some(&v101)), &v101));
        assert!(offered(&v101, &complete(&v100), &v102));
        // Never a downgrade of the launcher, nor below DisplayVersion, which
        // the setup would refuse before any hook runs.
        assert!(!offered(&v102, &complete(&v100), &v101));
        assert!(!offered(&v101, &complete(&v101), &v100));
        assert!(!offered(&v100, &recorded(Some(&v100), Some(&v102)), &v101));
    }

    #[test]
    fn the_setup_runs_as_a_passive_upgrade_and_restarts_the_launcher() {
        assert_eq!(setup_parameters(false), "/P /UPDATE /R");
        assert_eq!(setup_parameters(true), "/P /UPDATE /R /ARGS --hidden");
    }

    #[test]
    fn the_tray_item_says_what_choosing_it_does() {
        let version = || "1.2.3".to_owned();
        let cases = [
            (Phase::Idle, "Check for updates", true),
            (Phase::Checking, "Checking for updates…", false),
            (
                Phase::Downloading(version()),
                "Downloading Compass 1.2.3…",
                false,
            ),
            (
                Phase::Ready(version()),
                "Install Compass 1.2.3 and restart",
                true,
            ),
            (Phase::Available(version()), "Download Compass 1.2.3…", true),
            (
                Phase::Installing(version()),
                "Installing Compass 1.2.3…",
                false,
            ),
        ];
        for (phase, label, enabled) in cases {
            assert_eq!(phase.label(), label);
            assert_eq!(phase.enabled(), enabled, "{phase:?}");
            // Exactly the phases that cannot be chosen are under way.
            assert_eq!(phase.busy(), !enabled, "{phase:?}");
        }
    }

    fn updater_config() -> serde_json::Value {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        config["plugins"]["updater"].clone()
    }

    /// A minisign key or signature as the updater stores it: base64 of the
    /// minisign text.
    fn decoded(base64_text: &str) -> String {
        use base64::Engine;
        String::from_utf8(
            base64::engine::general_purpose::STANDARD
                .decode(base64_text.trim())
                .unwrap(),
        )
        .unwrap()
    }

    /// The key every update after 1.0.0 must be signed with, and the version
    /// binding. The install mode is not the plugin's: `start_setup` passes
    /// the arguments.
    #[test]
    fn the_updater_is_configured_for_the_setup_program() {
        let updater = updater_config();
        minisign_verify::PublicKey::decode(&decoded(updater["pubkey"].as_str().unwrap())).unwrap();
        assert_eq!(updater["requireSignedVersion"], true);
        assert!(updater.get("windows").is_none());
        assert!(updater.get("dangerousInsecureTransportProtocol").is_none());
        assert!(updater.get("allowDowngrades").is_none());
    }

    /// The release job's check (`release.yml`): the feed it publishes
    /// (`COMPASS_RELEASE_FEED`, a `latest.json`) signs the setup
    /// (`COMPASS_RELEASE_SETUP`) with the key built into the launcher, for
    /// the version the feed names, and names the setup's download URL.
    #[test]
    #[ignore = "needs a built release: COMPASS_RELEASE_FEED and COMPASS_RELEASE_SETUP"]
    fn the_release_feed_verifies_against_the_built_in_key() {
        let feed_path = std::env::var("COMPASS_RELEASE_FEED").unwrap();
        let setup_path = std::env::var("COMPASS_RELEASE_SETUP").unwrap();
        let feed: serde_json::Value =
            serde_json::from_slice(&std::fs::read(feed_path).unwrap()).unwrap();
        let version = feed["version"].as_str().unwrap();
        assert_eq!(version, env!("CARGO_PKG_VERSION"));
        let platform = &feed["platforms"]["windows-x86_64"];
        let file_name = Path::new(&setup_path)
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        assert_eq!(
            platform["url"].as_str().unwrap(),
            format!(
                "{}/releases/download/v{version}/{file_name}",
                compass_service::release::REPOSITORY_URL
            )
        );
        let key = minisign_verify::PublicKey::decode(&decoded(
            updater_config()["pubkey"].as_str().unwrap(),
        ))
        .unwrap();
        let signature =
            minisign_verify::Signature::decode(&decoded(platform["signature"].as_str().unwrap()))
                .unwrap();
        key.verify(&std::fs::read(&setup_path).unwrap(), &signature, false)
            .unwrap();
        // Covered by the signature just verified.
        assert!(
            signature
                .trusted_comment()
                .split('\t')
                .any(|field| field == format!("version:{version}")),
            "{}",
            signature.trusted_comment()
        );
    }

    #[test]
    fn an_automatic_check_is_due_daily_and_after_the_clock_goes_back() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        assert!(due(None, start));
        assert!(!due(Some(start), start + Duration::from_secs(23 * 60 * 60)));
        assert!(due(Some(start), start + CHECK_INTERVAL));
        assert!(due(Some(start), start - Duration::from_secs(1)));
    }
}
