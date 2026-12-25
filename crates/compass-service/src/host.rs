use super::config::{config_dir, configured_settings, data_dir, store_path, Roots, Settings};
use super::persistence::Persistence;
use super::scanner::{start_scanner, ScanTrigger};
use super::scope::path_eq;
use super::state::State;
use crate::log;
use crate::platform::{protect_data_directory, Listener, CHANNEL};
use crate::Reported;
use anyhow::{anyhow, Context, Result};
use compass_core::condition::code;
use compass_core::native;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, RwLock};
use std::thread;

pub(super) enum HostProgress {
    Running,
    #[cfg_attr(not(windows), allow(dead_code))]
    // Only the service control manager is told the step.
    Stopping(u32),
}

const EVERY_DISK: &str = if cfg!(windows) {
    "every fixed drive, as drives come and go"
} else {
    "every disk of this computer, as disks come and go"
};

pub(crate) fn run_foreground() -> Result<()> {
    run_until_signalled(true, &|_| {})
}

pub(crate) fn run_until_signalled(foreground: bool, report: &dyn Fn(HostProgress)) -> Result<()> {
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let tx = stop_tx.clone();
    ctrlc::set_handler(move || {
        let _ = tx.send(());
    })
    .context("register the stop signals' handler")?;
    run_host(stop_tx, stop_rx, foreground, report)
}

pub(super) fn run_host(
    stop_tx: mpsc::Sender<()>,
    stop_rx: mpsc::Receiver<()>,
    foreground: bool,
    report: &dyn Fn(HostProgress),
) -> Result<()> {
    let result = host(stop_tx, stop_rx, foreground, report);
    if let Err(err) = &result {
        log::fatal(
            HostFailure::of(err).code(),
            &format!("Compass host failed: {err:#}"),
        );
    }
    returned_after_fatal(result, foreground)
}

fn returned_after_fatal(result: Result<()>, foreground: bool) -> Result<()> {
    match result {
        Err(_) if foreground => Err(anyhow::Error::new(Reported)),
        other => other,
    }
}

fn host(
    stop_tx: mpsc::Sender<()>,
    stop_rx: mpsc::Receiver<()>,
    foreground: bool,
    report: &dyn Fn(HostProgress),
) -> Result<()> {
    let dir = data_directory(foreground).context(HostFailure::DataDirectory)?;
    if let Err(err) = log::init(&dir.join("logs"), "service.log", foreground) {
        log::warn(&format!("cannot open the service log: {err}"));
    }
    let config = config_dir(foreground).context(HostFailure::Configuration)?;
    log::info(&format!(
        "Compass {} host starting (version {}, data directory {}, configuration {})",
        if foreground { "foreground" } else { "service" },
        env!("CARGO_PKG_VERSION"),
        dir.display(),
        config.join("config.json").display()
    ));
    let shared = Arc::new(RwLock::new(State::loading()));
    let (scan_tx, scan_rx) = mpsc::channel::<ScanTrigger>();
    let Settings {
        roots,
        mut exclusions,
        create_journals,
    } = configured_settings(&config, foreground).context(HostFailure::Configuration)?;
    let own_data = native::text_path(&dir);
    if !exclusions
        .iter()
        .any(|excluded| path_eq(excluded, &own_data))
    {
        exclusions.push(own_data);
    }
    let listed = match &roots {
        Roots::Listed(roots) => display_paths(roots),
        Roots::FixedDrives => EVERY_DISK.into(),
    };
    let ntfs_enabled = cfg!(windows) && !foreground;
    let journals = match (ntfs_enabled, create_journals) {
        _ if cfg!(not(windows)) => "",
        (false, _) => "; missing change journals not created (foreground)",
        (true, true) => "; missing change journals created",
        (true, false) => "; missing change journals not created (create_journals is false)",
    };
    log::info(&format!(
        "roots: {listed}; exclusions: {}{journals}",
        display_paths(&exclusions)
    ));
    let stop = Arc::new(AtomicBool::new(false));
    let listener = Arc::new(Listener::open(foreground).context(HostFailure::Pipe)?);
    let scanner_thread = start_scanner(
        Arc::clone(&shared),
        Persistence::at(store_path(&dir)),
        scan_rx,
        roots,
        exclusions,
        dir.clone(),
        ntfs_enabled,
        create_journals,
        Arc::clone(&stop),
    )?;

    let pipe_thread = {
        let state = Arc::clone(&shared);
        let listener = Arc::clone(&listener);
        let stop = Arc::clone(&stop);
        thread::Builder::new()
            .name("compass-pipe".to_string())
            .spawn(move || {
                let result = listener.serve(state, scan_tx, &stop);
                if result.is_err() {
                    let _ = stop_tx.send(());
                }
                result
            })
            .context("start named pipe listener")?
    };

    report(HostProgress::Running);

    let _ = stop_rx.recv();
    log::info("stop requested");
    report(HostProgress::Stopping(1));
    stop.store(true, Ordering::SeqCst);
    listener.wake();
    let pipe_result = pipe_thread
        .join()
        .unwrap_or_else(|_| Err(anyhow!("pipe listener panicked")));
    report(HostProgress::Stopping(2));
    let _ = scanner_thread.join();
    log::info("stopped");
    pipe_result
        .context("named pipe listener failed")
        .context(HostFailure::Pipe)
}

fn data_directory(foreground: bool) -> Result<PathBuf> {
    let dir = data_dir(foreground)?;
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    if !foreground {
        protect_data_directory(&dir)?;
    }
    Ok(dir)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HostFailure {
    Other,
    DataDirectory,
    Configuration,
    Pipe,
}

impl HostFailure {
    pub(super) fn of(error: &anyhow::Error) -> Self {
        error
            .downcast_ref::<HostFailure>()
            .copied()
            .unwrap_or(HostFailure::Other)
    }

    fn code(self) -> &'static str {
        match self {
            HostFailure::Other => code::HOST_FAILED,
            HostFailure::DataDirectory => code::HOST_DATA_DIRECTORY,
            HostFailure::Configuration => code::HOST_CONFIGURATION,
            HostFailure::Pipe => code::HOST_PIPE,
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))] // Only the service control manager is told it.
    pub(super) fn exit_code(self) -> u32 {
        match self {
            HostFailure::Other => 1,
            HostFailure::DataDirectory => 2,
            HostFailure::Configuration => 3,
            HostFailure::Pipe => 4,
        }
    }
}

impl std::fmt::Display for HostFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HostFailure::Other => f.write_str("the host failed"),
            HostFailure::DataDirectory => f.write_str("the data directory is not usable"),
            HostFailure::Configuration => f.write_str("the configuration is not usable"),
            HostFailure::Pipe => write!(f, "the {CHANNEL} cannot be served"),
        }
    }
}

fn display_paths(paths: &[PathBuf]) -> String {
    if paths.is_empty() {
        return "(none)".into();
    }
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests;
