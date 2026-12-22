use super::SERVICE_NAME;
use crate::host::{run_host, HostFailure, HostProgress};
use crate::log;
use anyhow::{anyhow, Context, Result};
use compass_core::condition::code;
use std::sync::mpsc;
use std::time::Duration;
use windows_service::service::{
    ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{
    self, ServiceControlHandlerResult, ServiceStatusHandle,
};
use windows_service::{define_windows_service, service_dispatcher};

const STOP_WAIT_HINT: Duration = Duration::from_secs(30);

pub(crate) fn run_service() -> Result<()> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main)
        .context("start Compass service dispatcher")
}

define_windows_service!(ffi_service_main, service_main);

fn service_main(_args: Vec<std::ffi::OsString>) {
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let tx = stop_tx.clone();
    let registered =
        service_control_handler::register(SERVICE_NAME, move |control| match control {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                let _ = tx.send(());
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        });
    let handle = match registered {
        Ok(handle) => handle,
        Err(err) => {
            let err = anyhow!(err).context("register SCM control handler");
            log::fatal(code::HOST_FAILED, &format!("{err:#}"));
            return;
        }
    };
    set_service_status(
        &handle,
        ServiceState::StartPending,
        ServiceControlAccept::empty(),
        ServiceExitCode::Win32(0),
        1,
        Duration::from_secs(10),
    );
    let result = run_host(stop_tx, stop_rx, false, &|progress| match progress {
        HostProgress::Running => set_service_status(
            &handle,
            ServiceState::Running,
            ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
            ServiceExitCode::Win32(0),
            0,
            Duration::ZERO,
        ),
        HostProgress::Stopping(checkpoint) => set_service_status(
            &handle,
            ServiceState::StopPending,
            ServiceControlAccept::empty(),
            ServiceExitCode::Win32(0),
            checkpoint,
            STOP_WAIT_HINT,
        ),
    });
    let exit_code = match result {
        Ok(()) => ServiceExitCode::Win32(0),
        Err(err) => ServiceExitCode::ServiceSpecific(HostFailure::of(&err).exit_code()),
    };
    set_service_status(
        &handle,
        ServiceState::Stopped,
        ServiceControlAccept::empty(),
        exit_code,
        0,
        Duration::ZERO,
    );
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
