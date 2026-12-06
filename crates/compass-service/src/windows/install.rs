use super::config::data_dir;
use super::path_env::{add_to_machine_path, remove_from_machine_path};
use super::running::end_running;
use super::scope::path_eq;
use super::security::{is_administrator, protect_directory};
use super::startup::{self, LAUNCHER_EXECUTABLE};
use super::{wide, SERVICE_DISPLAY_NAME, SERVICE_NAME};
use crate::{service_launch_arguments, NotInstalled, ServiceCommand, SETUP_PRODUCT_NAME};
use anyhow::{anyhow, bail, Context, Result};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;
use windows_service::service::{
    Service, ServiceAccess, ServiceAction, ServiceActionType, ServiceErrorControl,
    ServiceFailureActions, ServiceFailureResetPeriod, ServiceInfo, ServiceStartType, ServiceType,
};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
use windows_sys::Win32::Foundation::ERROR_SERVICE_DOES_NOT_EXIST;
use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
use windows_sys::Win32::System::Registry::HKEY_LOCAL_MACHINE;

pub(crate) fn manage_service(command: ServiceCommand) -> Result<Vec<String>> {
    require_administrator(command, is_administrator()?)?;
    let manager = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT
            | ServiceManagerAccess::CREATE_SERVICE
            | ServiceManagerAccess::ENUMERATE_SERVICE,
    )
    .context("connect to Service Control Manager")?;
    let open = |access: ServiceAccess| {
        installed(manager.open_service(SERVICE_NAME, access))?
            .ok_or_else(|| anyhow::Error::new(NotInstalled))
    };
    match command {
        ServiceCommand::Install { start } => {
            refuse_if_setup_owned(command, setup_owns(&install_dir()?))?;
            install_service(&manager, start)
        }
        ServiceCommand::InstallerPrepare => {
            end_launchers(&install_dir()?.join(LAUNCHER_EXECUTABLE))?;
            stop_service(&open(ServiceAccess::STOP | ServiceAccess::QUERY_STATUS)?)?;
            Ok(Vec::new())
        }
        ServiceCommand::InstallerSetup => installer_setup(&manager),
        ServiceCommand::InstallerRemove { purge } => installer_remove(&manager, purge),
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
            let install_dir = install_dir()?;
            refuse_if_setup_owned(command, setup_owns(&install_dir))?;
            let mut messages = remove_service(&manager)?;
            if !purge {
                return Ok(messages);
            }
            let current = std::env::current_exe().ok();
            messages.extend(remove_launcher(&install_dir.join(LAUNCHER_EXECUTABLE)));
            for dir in [install_dir.clone(), data_dir(false)?] {
                messages.extend(purge_directory(&dir, current.as_deref())?);
            }
            messages.extend(purge_launcher_data());
            messages.extend(remove_path_entry(&install_dir));
            Ok(messages)
        }
    }
}

const INSTALL_DIR_ACL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)";

fn setup_owns(install_dir: &Path) -> bool {
    let location = startup::read_string(HKEY_LOCAL_MACHINE, &setup_entry(), "InstallLocation")
        .ok()
        .flatten();
    names_install_dir(location.as_deref(), install_dir)
        && install_dir.join("uninstall.exe").is_file()
}

pub fn installed_by_setup(executable: &Path) -> bool {
    let Ok(install_dir) = install_dir() else {
        return false;
    };
    executable
        .parent()
        .is_some_and(|parent| path_eq(parent, &install_dir))
        && setup_owns(&install_dir)
}

fn setup_entry() -> String {
    format!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{SETUP_PRODUCT_NAME}")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SetupVersions {
    pub completed: Option<String>,
    pub displayed: Option<String>,
}

pub fn setup_versions() -> SetupVersions {
    let read = |name| {
        startup::read_string(HKEY_LOCAL_MACHINE, &setup_entry(), name)
            .ok()
            .flatten()
    };
    SetupVersions {
        completed: read("CompassVersion"),
        displayed: read("DisplayVersion"),
    }
}

fn names_install_dir(location: Option<&str>, install_dir: &Path) -> bool {
    location
        .map(|location| location.trim().trim_matches('"'))
        .is_some_and(|location| !location.is_empty() && path_eq(Path::new(location), install_dir))
}

fn refuse_if_setup_owned(command: ServiceCommand, owned: bool) -> Result<()> {
    if !owned {
        return Ok(());
    }
    match command {
        ServiceCommand::Install { .. } => bail!(
            "Compass is already installed by its setup program, which owns this installation; run a newer setup to upgrade it"
        ),
        ServiceCommand::Uninstall { .. } => bail!(
            "Compass was installed by its setup program, which owns this installation; uninstall it from Settings > Apps > Installed apps (Compass), whose uninstaller also offers to delete its data"
        ),
        _ => Ok(()),
    }
}

fn remove_service(manager: &ServiceManager) -> Result<Vec<String>> {
    match installed(manager.open_service(
        SERVICE_NAME,
        ServiceAccess::STOP | ServiceAccess::DELETE | ServiceAccess::QUERY_STATUS,
    ))? {
        Some(service) => {
            stop_service(&service)?;
            service.delete().context("delete Compass service")?;
            Ok(Vec::new())
        }
        None => Ok(vec!["Compass service is not installed.".to_string()]),
    }
}

fn purge_launcher_data() -> Vec<String> {
    let mut messages = Vec::new();
    for dir in launcher_data_dirs() {
        match purge_directory(&dir, None) {
            Ok(message) => messages.extend(message),
            Err(err) => messages.push(format!("could not remove {}: {err:#}", dir.display())),
        }
    }
    messages
}

fn remove_path_entry(install_dir: &Path) -> Option<String> {
    match remove_from_machine_path(install_dir) {
        Ok(true) => Some(format!(
            "removed {} from the system PATH",
            install_dir.display()
        )),
        Ok(false) => None,
        Err(err) => Some(format!(
            "could not remove {} from the system PATH: {err:#}",
            install_dir.display()
        )),
    }
}

fn require_administrator(command: ServiceCommand, administrator: bool) -> Result<()> {
    if administrator {
        return Ok(());
    }
    let action = match command {
        ServiceCommand::Install { .. } => "install",
        ServiceCommand::Start => "start",
        ServiceCommand::Stop => "stop",
        ServiceCommand::Uninstall { .. } => "uninstall",
        ServiceCommand::InstallerPrepare => "prepare an upgrade of",
        ServiceCommand::InstallerSetup => "set up",
        ServiceCommand::InstallerRemove { .. } => "remove",
    };
    bail!(
        "administrator rights are required to {action} the Compass service; open the terminal with \"Run as administrator\" and try again"
    )
}

fn installed<S>(opened: std::result::Result<S, windows_service::Error>) -> Result<Option<S>> {
    match opened {
        Ok(service) => Ok(Some(service)),
        Err(windows_service::Error::Winapi(err))
            if err.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) =>
        {
            Ok(None)
        }
        Err(err) => Err(err).context("open Compass service"),
    }
}

fn end_launchers(launcher: &Path) -> Result<()> {
    let ended = end_running(launcher).context("look for running launchers")?;
    if !ended.failures.is_empty() {
        bail!(
            "could not close a running launcher ({})",
            ended.failures.join("; ")
        );
    }
    if ended.ended > 0 {
        println!("closed {} running launcher(s)", ended.ended);
    }
    Ok(())
}

fn remove_launcher(launcher: &Path) -> Vec<String> {
    let mut messages = Vec::new();
    match end_running(launcher) {
        Ok(ended) => {
            if ended.ended > 0 {
                messages.push(format!("closed {} running launcher(s)", ended.ended));
            }
            messages.extend(
                ended
                    .failures
                    .iter()
                    .map(|failure| format!("could not close a running launcher ({failure})")),
            );
        }
        Err(err) => messages.push(format!("could not look for running launchers: {err}")),
    }
    match startup::remove_for_loaded_users(launcher) {
        Ok(removal) => {
            if removal.removed > 0 {
                messages.push(format!(
                    "removed the launcher's startup entry of {} signed-in user(s)",
                    removal.removed
                ));
            }
            messages.extend(removal.failures.iter().map(|failure| {
                format!("could not check a user's launcher startup entry ({failure})")
            }));
        }
        Err(err) => messages.push(format!(
            "could not remove the launcher's startup entries: {err:#}"
        )),
    }
    messages
}

fn launcher_data_dirs() -> Vec<PathBuf> {
    let under = |variable: &str, name: &str| {
        std::env::var_os(variable)
            .filter(|base| !base.is_empty())
            .map(|base| Path::new(&base).join(name))
    };
    [
        under("APPDATA", "Compass"),
        under("LOCALAPPDATA", "Compass"),
        under("LOCALAPPDATA", startup::LAUNCHER_ID),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn install_dir() -> Result<PathBuf> {
    let program_files =
        std::env::var_os("ProgramFiles").ok_or_else(|| anyhow!("ProgramFiles is unavailable"))?;
    Ok(PathBuf::from(program_files).join("Compass"))
}

fn purge_directory(dir: &Path, current_exe: Option<&Path>) -> Result<Option<String>> {
    let Ok(metadata) = std::fs::symlink_metadata(dir) else {
        return Ok(None);
    };
    if metadata.file_type().is_symlink() {
        std::fs::remove_dir(dir)
            .or_else(|_| std::fs::remove_file(dir))
            .with_context(|| format!("remove the link {}", dir.display()))?;
        return Ok(Some(format!(
            "removed the link {}, not what it points to",
            dir.display()
        )));
    }
    let running = current_exe.filter(|exe| exe.parent().is_some_and(|parent| path_eq(parent, dir)));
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

fn stop_service(service: &Service) -> Result<()> {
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
    if installed(manager.open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS))?.is_some() {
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
    protect_directory(&install_dir, INSTALL_DIR_ACL)?;
    if source_service != service_exe {
        std::fs::copy(&source_service, &service_exe)
            .with_context(|| format!("copy service to {}", service_exe.display()))?;
    }
    let source_cli = distribution_executable(&current, "compass.exe").filter(|cli| cli.is_file());
    if let Some(cli) = source_cli {
        let target = install_dir.join("compass.exe");
        if cli != target {
            std::fs::copy(cli, target).context("copy Compass CLI")?;
        }
    }
    let mut messages = Vec::new();
    let source_launcher = distribution_executable(&current, LAUNCHER_EXECUTABLE)
        .filter(|launcher| launcher.is_file());
    if let Some(launcher) = source_launcher {
        let target = install_dir.join(LAUNCHER_EXECUTABLE);
        if !path_eq(&launcher, &target) {
            if let Ok(ended) = end_running(&target) {
                if ended.ended > 0 {
                    messages.push(format!(
                        "closed {} running launcher(s) to replace it",
                        ended.ended
                    ));
                }
            }
            std::fs::copy(&launcher, &target).context("copy the Compass launcher")?;
        }
        messages.push(format!(
            "Installed the launcher, {}; once a user has started it, it starts at their login.",
            target.display()
        ));
    }
    register_service(manager, &install_dir, service_exe, start, messages)
}

fn installer_setup(manager: &ServiceManager) -> Result<Vec<String>> {
    let install_dir = install_dir()?;
    let current = std::env::current_exe().context("find current executable")?;
    if !current
        .parent()
        .is_some_and(|parent| path_eq(parent, &install_dir))
    {
        bail!(
            "the setup program's service step runs from {}, not {}",
            install_dir.display(),
            current.display()
        );
    }
    protect_directory(&install_dir, INSTALL_DIR_ACL)?;
    let service_exe = install_dir.join("compass-service.exe");
    register_service(manager, &install_dir, service_exe, true, Vec::new())
}

fn installer_remove(manager: &ServiceManager, purge: bool) -> Result<Vec<String>> {
    let mut messages = remove_service(manager)?;
    let install_dir = install_dir()?;
    messages.extend(remove_launcher(&install_dir.join(LAUNCHER_EXECUTABLE)));
    messages.extend(remove_path_entry(&install_dir));
    if purge {
        messages.extend(purge_directory(&data_dir(false)?, None)?);
        messages.extend(purge_launcher_data());
    }
    Ok(messages)
}

fn register_service(
    manager: &ServiceManager,
    install_dir: &Path,
    service_exe: PathBuf,
    start: bool,
    mut messages: Vec<String>,
) -> Result<Vec<String>> {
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
    let access = ServiceAccess::START
        | ServiceAccess::STOP
        | ServiceAccess::QUERY_STATUS
        | ServiceAccess::DELETE
        | ServiceAccess::CHANGE_CONFIG;
    let service = match installed(manager.open_service(SERVICE_NAME, access))? {
        Some(service) => {
            service
                .change_config(&info)
                .context("update the Compass service's registration")?;
            service
        }
        None => manager
            .create_service(&info, access)
            .context("install Compass service")?,
    };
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
    match add_to_machine_path(install_dir) {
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
    let state = service
        .query_status()
        .context("query Compass service status")?
        .current_state;
    if state == windows_service::service::ServiceState::Stopped {
        service
            .start(&[] as &[&OsStr])
            .context("start Compass service")?;
    }
    Ok(messages)
}

#[cfg(test)]
mod tests;
