//! Service installation and SCM management commands.

use super::config::data_dir;
use super::security::protect_directory;
use super::{SERVICE_DISPLAY_NAME, SERVICE_NAME};
use crate::service_launch_arguments;
use anyhow::{anyhow, bail, Context, Result};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;
use windows_service::service::{
    ServiceAccess, ServiceAction, ServiceActionType, ServiceErrorControl, ServiceFailureActions,
    ServiceFailureResetPeriod, ServiceInfo, ServiceStartType, ServiceType,
};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

pub(crate) fn manage_service(action: &str) -> Result<()> {
    let manager = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT
            | ServiceManagerAccess::CREATE_SERVICE
            | ServiceManagerAccess::ENUMERATE_SERVICE,
    )
    .context("connect to Service Control Manager")?;
    let open = |access: ServiceAccess| {
        manager
            .open_service(SERVICE_NAME, access)
            .context("open Compass service")
    };
    match action.to_ascii_lowercase().as_str() {
        "install" => install_service(&manager),
        "start" => open(ServiceAccess::START | ServiceAccess::QUERY_STATUS)?
            .start(&[] as &[&OsStr])
            .context("start Compass service"),
        "stop" => stop_service(&open(ServiceAccess::STOP | ServiceAccess::QUERY_STATUS)?),
        "uninstall" => {
            if let Ok(service) = manager.open_service(
                SERVICE_NAME,
                ServiceAccess::STOP | ServiceAccess::DELETE | ServiceAccess::QUERY_STATUS,
            ) {
                stop_service(&service)?;
                service.delete().context("delete Compass service")?;
            }
            Ok(())
        }
        other => {
            bail!("unknown service action `{other}`; expected install, start, stop, or uninstall")
        }
    }
}

fn stop_service(service: &windows_service::service::Service) -> Result<()> {
    use windows_service::service::ServiceState;
    let current = service
        .query_status()
        .context("query Compass service status")?;
    if current.current_state == ServiceState::Stopped {
        return Ok(());
    }
    let _ = service.stop().context("send stop to Compass service")?;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let status = service
            .query_status()
            .context("wait for Compass service to stop")?;
        if status.current_state == ServiceState::Stopped {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            bail!("timed out waiting for Compass service to stop");
        }
        thread::sleep(Duration::from_millis(200));
    }
}

/// `current` when it is the executable `name`, otherwise the `name` next to
/// it in the same distribution directory.
fn distribution_executable(current: &Path, name: &str) -> Option<PathBuf> {
    if current
        .file_name()
        .is_some_and(|file| file.eq_ignore_ascii_case(name))
    {
        Some(current.to_path_buf())
    } else {
        current.parent().map(|dir| dir.join(name))
    }
}

fn install_service(manager: &ServiceManager) -> Result<()> {
    if manager
        .open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS)
        .is_ok()
    {
        bail!("Compass service is already installed; uninstall it before reinstalling");
    }
    let program_files =
        std::env::var_os("ProgramFiles").ok_or_else(|| anyhow!("ProgramFiles is unavailable"))?;
    let install_dir = PathBuf::from(program_files).join("Compass");
    std::fs::create_dir_all(&install_dir)
        .with_context(|| format!("create {}", install_dir.display()))?;
    let current = std::env::current_exe().context("find current executable")?;
    let source_service = distribution_executable(&current, "compass-service.exe")
        .ok_or_else(|| anyhow!("current executable has no parent directory"))?;
    if !source_service.is_file() {
        bail!(
            "service executable not found at {}; install from the Compass distribution directory",
            source_service.display()
        );
    }
    let service_exe = install_dir.join("compass-service.exe");
    protect_directory(
        &install_dir,
        "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)",
    )?;
    if source_service != service_exe {
        std::fs::copy(&source_service, &service_exe)
            .with_context(|| format!("copy service to {}", service_exe.display()))?;
    }
    // The CLI is optional: a distribution may ship only the service.
    let source_cli = distribution_executable(&current, "compass.exe").filter(|cli| cli.is_file());
    if let Some(cli) = source_cli {
        let target = install_dir.join("compass.exe");
        if cli != target {
            std::fs::copy(cli, target).context("copy Compass CLI")?;
        }
    }
    let info = ServiceInfo {
        name: SERVICE_NAME.into(),
        display_name: SERVICE_DISPLAY_NAME.into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: service_exe,
        launch_arguments: service_launch_arguments(),
        dependencies: vec![],
        account_name: None,
        account_password: None,
    };
    let service = manager
        .create_service(
            &info,
            ServiceAccess::START
                | ServiceAccess::STOP
                | ServiceAccess::QUERY_STATUS
                | ServiceAccess::DELETE
                | ServiceAccess::CHANGE_CONFIG,
        )
        .context("install Compass service")?;
    service
        .update_failure_actions(ServiceFailureActions {
            reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86_400)),
            reboot_msg: None,
            command: None,
            actions: Some(vec![
                ServiceAction {
                    action_type: ServiceActionType::Restart,
                    delay: Duration::from_secs(5),
                },
                ServiceAction {
                    action_type: ServiceActionType::Restart,
                    delay: Duration::from_secs(30),
                },
            ]),
        })
        .context("configure Compass service recovery")?;
    service
        .set_failure_actions_on_non_crash_failures(true)
        .context("configure Compass service recovery for failures")?;
    let dir = data_dir(false)?;
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    protect_directory(&dir, "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")?;
    service
        .start(&[] as &[&OsStr])
        .context("start Compass service")?;
    Ok(())
}
