//! Service installation and SCM management commands.

use super::config::data_dir;
use super::path_env::{add_to_machine_path, remove_from_machine_path};
use super::scope::path_eq;
use super::security::protect_directory;
use super::{wide, SERVICE_DISPLAY_NAME, SERVICE_NAME};
use crate::{service_launch_arguments, ServiceCommand};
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
use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};

pub(crate) fn manage_service(command: ServiceCommand) -> Result<Vec<String>> {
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
    match command {
        ServiceCommand::Install { start } => install_service(&manager, start),
        ServiceCommand::Start => {
            open(ServiceAccess::START | ServiceAccess::QUERY_STATUS)?
                .start(&[] as &[&OsStr])
                .context("start Compass service")?;
            Ok(Vec::new())
        }
        ServiceCommand::Stop => {
            stop_service(&open(ServiceAccess::STOP | ServiceAccess::QUERY_STATUS)?)?;
            Ok(Vec::new())
        }
        ServiceCommand::Uninstall { purge } => {
            if let Ok(service) = manager.open_service(
                SERVICE_NAME,
                ServiceAccess::STOP | ServiceAccess::DELETE | ServiceAccess::QUERY_STATUS,
            ) {
                stop_service(&service)?;
                service.delete().context("delete Compass service")?;
            }
            if !purge {
                return Ok(Vec::new());
            }
            let current = std::env::current_exe().ok();
            let mut messages = Vec::new();
            let install_dir = install_dir()?;
            for dir in [install_dir.clone(), data_dir(false)?] {
                messages.extend(purge_directory(&dir, current.as_deref())?);
            }
            // A plain uninstall keeps the programs, so their PATH entry
            // stays valid; a purge removes both.
            match remove_from_machine_path(&install_dir) {
                Ok(true) => messages.push(format!(
                    "removed {} from the system PATH",
                    install_dir.display()
                )),
                Ok(false) => {}
                Err(err) => messages.push(format!(
                    "could not remove {} from the system PATH: {err:#}",
                    install_dir.display()
                )),
            }
            Ok(messages)
        }
    }
}

fn install_dir() -> Result<PathBuf> {
    let program_files =
        std::env::var_os("ProgramFiles").ok_or_else(|| anyhow!("ProgramFiles is unavailable"))?;
    Ok(PathBuf::from(program_files).join("Compass"))
}

/// Delete `dir` and everything in it.
///
/// A running executable cannot be deleted, but it can be renamed. So when it
/// lives directly in `dir` (the installed CLI purging its own installation),
/// it is first moved to the temporary directory and scheduled for deletion
/// at the next restart, and `dir` is removed now. Only if that move fails are
/// the executable and `dir` scheduled in place, which a reinstall before the
/// restart would lose.
fn purge_directory(dir: &Path, current_exe: Option<&Path>) -> Result<Option<String>> {
    if !dir.exists() {
        return Ok(None);
    }
    let running = current_exe.filter(|exe| exe.parent().is_some_and(|parent| path_eq(parent, dir)));
    // The service process can hold its files for a moment after the SCM
    // reports it stopped, so retry briefly before giving up.
    retry(|| remove_contents(dir, running))
        .with_context(|| format!("remove the contents of {}", dir.display()))?;
    let Some(exe) = running else {
        retry(|| std::fs::remove_dir(dir)).with_context(|| format!("remove {}", dir.display()))?;
        return Ok(Some(format!("removed {}", dir.display())));
    };
    let parked = std::env::temp_dir().join(format!(
        "compass-purged-{}-{}.exe",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or_default()
    ));
    if std::fs::rename(exe, &parked).is_ok() {
        delete_at_restart(&parked)?;
        retry(|| std::fs::remove_dir(dir)).with_context(|| format!("remove {}", dir.display()))?;
        return Ok(Some(format!(
            "removed {}; the running {} was moved to {}, which Windows deletes at the next restart",
            dir.display(),
            exe.display(),
            parked.display()
        )));
    }
    // Files must be scheduled before the directory that holds them.
    delete_at_restart(exe)?;
    delete_at_restart(dir)?;
    Ok(Some(format!(
        "removed {}, except the running {}; Windows deletes it and the folder at the next restart",
        dir.display(),
        exe.display()
    )))
}

/// Remove every entry of `dir` except `keep`, without following links.
fn remove_contents(dir: &Path, keep: Option<&Path>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if keep.is_some_and(|keep| path_eq(keep, &path)) {
            continue;
        }
        let kind = entry.file_type()?;
        if kind.is_dir() && !kind.is_symlink() {
            std::fs::remove_dir_all(&path)?;
        } else if std::fs::remove_file(&path).is_err() {
            // A directory symlink or junction is removed as a directory.
            std::fs::remove_dir(&path)?;
        }
    }
    Ok(())
}

fn retry(mut action: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    let mut attempts = 0;
    loop {
        match action() {
            Err(_) if attempts < 15 => {
                attempts += 1;
                thread::sleep(Duration::from_millis(200));
            }
            result => return result,
        }
    }
}

fn delete_at_restart(path: &Path) -> Result<()> {
    let path_wide = wide(path);
    let ok = unsafe {
        MoveFileExW(
            path_wide.as_ptr(),
            std::ptr::null(),
            MOVEFILE_DELAY_UNTIL_REBOOT,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("schedule {} for deletion at restart", path.display()));
    }
    Ok(())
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

fn install_service(manager: &ServiceManager, start: bool) -> Result<Vec<String>> {
    if manager
        .open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS)
        .is_ok()
    {
        bail!("Compass service is already installed; uninstall it before reinstalling");
    }
    let install_dir = install_dir()?;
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
    // The service works without it, so a failure is reported, not fatal.
    let mut messages = Vec::new();
    match add_to_machine_path(&install_dir) {
        Ok(true) => messages.push(format!(
            "Added {} to the system PATH; `compass` works in terminals opened from now on.",
            install_dir.display()
        )),
        Ok(false) => {}
        Err(err) => messages.push(format!(
            "Could not add {} to the system PATH ({err:#}); add it yourself to run `compass` from anywhere.",
            install_dir.display()
        )),
    }
    if !start {
        messages.push(format!(
            "Compass service installed but not started. Set the indexed roots in {}, then run `compass service start`.",
            dir.join("config.json").display()
        ));
        return Ok(messages);
    }
    service
        .start(&[] as &[&OsStr])
        .context("start Compass service")?;
    Ok(messages)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::test_support::TempDir;
    use std::fs;

    fn tree(root: &Path) {
        fs::create_dir_all(root.join("logs")).unwrap();
        fs::write(root.join("index.db"), "db").unwrap();
        fs::write(root.join("config.json"), "{}").unwrap();
        fs::write(root.join("logs").join("service.log"), "log").unwrap();
    }

    #[test]
    fn purge_removes_the_whole_directory() {
        let temp = TempDir::new();
        let dir = temp.0.join("Compass");
        tree(&dir);
        let message = purge_directory(&dir, None).unwrap().unwrap();
        assert!(message.starts_with("removed "));
        assert!(!dir.exists());
        // Purging what is already gone is not an error.
        assert_eq!(purge_directory(&dir, None).unwrap(), None);
    }

    #[test]
    fn purge_ignores_a_running_executable_elsewhere() {
        let temp = TempDir::new();
        let dir = temp.0.join("Compass");
        tree(&dir);
        let elsewhere = temp.0.join("dist").join("compass.exe");
        purge_directory(&dir, Some(&elsewhere)).unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn removing_contents_keeps_only_the_running_executable() {
        let temp = TempDir::new();
        let dir = temp.0.join("Compass");
        tree(&dir);
        let exe = dir.join("compass.exe");
        fs::write(&exe, "exe").unwrap();
        // Identity comparison: a differently cased path still names it.
        let keep = PathBuf::from(exe.to_string_lossy().to_uppercase());
        remove_contents(&dir, Some(&keep)).unwrap();
        let left: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(left, vec![exe]);
    }

    #[test]
    fn purge_does_not_follow_junctions_out_of_the_directory() {
        let temp = TempDir::new();
        let dir = temp.0.join("Compass");
        tree(&dir);
        let outside = temp.0.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), "keep").unwrap();
        let junction = dir.join("logs").join("link");
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&outside)
            .output()
            .expect("run mklink to create a test junction");
        assert!(
            output.status.success(),
            "could not create test junction: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        // Also a junction directly in the purged directory.
        let top_junction = dir.join("top-link");
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&top_junction)
            .arg(&outside)
            .output()
            .unwrap();
        assert!(output.status.success());

        purge_directory(&dir, None).unwrap();
        assert!(!dir.exists());
        assert!(outside.join("keep.txt").is_file());
    }
}
