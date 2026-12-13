use super::client::connect_wakeup_pipe;
use super::config::{configured_settings, data_dir, store_path, Roots, Settings};
use super::persistence::Persistence;
use super::scanner::{start_scanner, ScanTrigger};
use super::scope::path_eq;
use super::security::protect_directory;
use super::server::pipe_server;
use super::state::State;
use super::{pipe_name_from_env, PIPE_NAME, SERVICE_NAME};
use crate::log;
use crate::Reported;
use anyhow::{anyhow, Context, Result};
use compass_core::condition::code;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, RwLock};
use std::thread;
use std::time::Duration;
use windows_service::service::{
    ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{
    self, ServiceControlHandlerResult, ServiceStatusHandle,
};
use windows_service::{define_windows_service, service_dispatcher};

const STOP_WAIT_HINT: Duration = Duration::from_secs(30);

pub(crate) fn run_foreground() -> Result<()> {
    run_host(None, true)
}

pub(crate) fn run_service() -> Result<()> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main)
        .context("start Compass service dispatcher")
}

define_windows_service!(ffi_service_main, service_main);

fn service_main(_args: Vec<std::ffi::OsString>) {
    let _ = run_host(Some(SERVICE_NAME), false);
}

fn run_host(service_name: Option<&str>, foreground: bool) -> Result<()> {
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let status_handle = if let Some(name) = service_name {
        let tx = stop_tx.clone();
        let handle = service_control_handler::register(name, move |control| match control {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                let _ = tx.send(());
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        });
        match handle {
            Ok(handle) => Some(handle),
            Err(err) => {
                let err = anyhow!(err).context("register SCM control handler");
                log::fatal(code::HOST_FAILED, &format!("{err:#}"));
                return Err(err);
            }
        }
    } else {
        let tx = stop_tx.clone();
        ctrlc::set_handler(move || {
            let _ = tx.send(());
        })
        .context("register foreground Ctrl+C handler")?;
        None
    };
    if let Some(handle) = &status_handle {
        set_service_status(
            handle,
            ServiceState::StartPending,
            ServiceControlAccept::empty(),
            ServiceExitCode::Win32(0),
            1,
            Duration::from_secs(10),
        );
    }
    let result = host(status_handle.as_ref(), stop_tx, stop_rx, foreground);
    let failure = result.as_ref().err().map(|err| {
        let failure = HostFailure::of(err);
        log::fatal(failure.code(), &format!("Compass host failed: {err:#}"));
        failure
    });
    if let Some(handle) = &status_handle {
        let exit_code = match failure {
            None => ServiceExitCode::Win32(0),
            Some(failure) => ServiceExitCode::ServiceSpecific(failure.exit_code()),
        };
        set_service_status(
            handle,
            ServiceState::Stopped,
            ServiceControlAccept::empty(),
            exit_code,
            0,
            Duration::ZERO,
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
    status_handle: Option<&ServiceStatusHandle>,
    stop_tx: mpsc::Sender<()>,
    stop_rx: mpsc::Receiver<()>,
    foreground: bool,
) -> Result<()> {
    let dir = data_directory(foreground).context(HostFailure::DataDirectory)?;
    if let Err(err) = log::init(&dir.join("logs"), "service.log", foreground) {
        log::warn(&format!("cannot open the service log: {err}"));
    }
    log::info(&format!(
        "Compass {} host starting (version {}, data directory {})",
        if foreground { "foreground" } else { "service" },
        env!("CARGO_PKG_VERSION"),
        dir.display()
    ));
    let shared = Arc::new(RwLock::new(State::loading()));
    let (scan_tx, scan_rx) = mpsc::channel::<ScanTrigger>();
    let Settings {
        roots,
        mut exclusions,
        create_journals,
    } = configured_settings(&dir, foreground).context(HostFailure::Configuration)?;
    if !exclusions.iter().any(|excluded| path_eq(excluded, &dir)) {
        exclusions.push(dir.clone());
    }
    let listed = match &roots {
        Roots::Listed(roots) => display_paths(roots),
        Roots::FixedDrives => "every fixed drive, as drives come and go".into(),
    };
    log::info(&format!(
        "roots: {listed}; exclusions: {}; missing change journals {}",
        display_paths(&exclusions),
        match (foreground, create_journals) {
            (true, _) => "not created (foreground)",
            (false, true) => "created",
            (false, false) => "not created (create_journals is false)",
        }
    ));
    let stop = Arc::new(AtomicBool::new(false));
    let scanner_thread = start_scanner(
        Arc::clone(&shared),
        Persistence::at(store_path(&dir)),
        scan_rx,
        roots,
        exclusions,
        dir.clone(),
        !foreground,
        create_journals,
        Arc::clone(&stop),
    )?;

    let pipe_name = if foreground {
        pipe_name_from_env()
    } else {
        PIPE_NAME.to_string()
    };

    let pipe_thread = {
        let state = Arc::clone(&shared);
        let pipe_name = pipe_name.clone();
        let stop = Arc::clone(&stop);
        thread::Builder::new()
            .name("compass-pipe".to_string())
            .spawn(move || {
                let result = pipe_server(state, scan_tx, stop, pipe_name);
                if result.is_err() {
                    let _ = stop_tx.send(());
                }
                result
            })
            .context("start named pipe listener")?
    };

    if let Some(handle) = status_handle {
        set_service_status(
            handle,
            ServiceState::Running,
            ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
            ServiceExitCode::Win32(0),
            0,
            Duration::ZERO,
        );
    }

    let _ = stop_rx.recv();
    log::info("stop requested");
    let report_stopping = |checkpoint| {
        if let Some(handle) = status_handle {
            set_service_status(
                handle,
                ServiceState::StopPending,
                ServiceControlAccept::empty(),
                ServiceExitCode::Win32(0),
                checkpoint,
                STOP_WAIT_HINT,
            );
        }
    };
    report_stopping(1);
    stop.store(true, Ordering::SeqCst);
    let _ = connect_wakeup_pipe(&pipe_name);
    let pipe_result = pipe_thread
        .join()
        .unwrap_or_else(|_| Err(anyhow!("pipe listener panicked")));
    report_stopping(2);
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
        protect_directory(&dir, "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")?;
    }
    Ok(dir)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostFailure {
    Other,
    DataDirectory,
    Configuration,
    Pipe,
}

impl HostFailure {
    fn of(error: &anyhow::Error) -> Self {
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

    fn exit_code(self) -> u32 {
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
        f.write_str(match self {
            HostFailure::Other => "the host failed",
            HostFailure::DataDirectory => "the data directory is not usable",
            HostFailure::Configuration => "the configuration is not usable",
            HostFailure::Pipe => "the pipe cannot be served",
        })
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

fn set_service_status(
    handle: &ServiceStatusHandle,
    state: ServiceState,
    controls: ServiceControlAccept,
    exit_code: ServiceExitCode,
    checkpoint: u32,
    wait_hint: Duration,
) {
    let _ = handle.set_service_status(ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: controls,
        exit_code,
        checkpoint,
        wait_hint,
        process_id: None,
    });
}

#[cfg(test)]
mod tests;
