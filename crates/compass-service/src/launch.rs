//! Launch modes of the `compass-service` binary, and the service management
//! commands shared with `compass service ...`.

use anyhow::{anyhow, bail, Result};

/// Argument the installer registers with the Service Control Manager. The
/// service binary also accepts no arguments as SCM mode.
pub const SERVICE_LAUNCH_ARGUMENT: &str = "--service";

/// The setup program's internal operations on `compass-service.exe`
/// (`ServiceCommand::InstallerPrepare`, `InstallerSetup` and
/// `InstallerRemove`).
pub const INSTALLER_PREPARE_ARGUMENT: &str = "--installer-prepare";
pub const INSTALLER_SETUP_ARGUMENT: &str = "--installer-setup";
pub const INSTALLER_REMOVE_ARGUMENT: &str = "--installer-remove";

/// The exit code of a `compass-service` management command (`--stop`,
/// `--start`) when the service is not installed: the setup program's
/// contract (`installer/hooks.nsh`), which tells it apart from a service that
/// could not be stopped (exit code 1) before it replaces the files.
pub const EXIT_NOT_INSTALLED: i32 = 2;

/// The exit code of `--installer-prepare` when it fails (a launcher or the
/// service could not be stopped), so that the setup program tells it apart
/// from an installed copy too old to know the flag, which refuses it as an
/// unknown argument with exit code 1 (`installer/hooks.nsh`).
pub const EXIT_PREPARE_FAILED: i32 = 3;

/// The error of a management command that needs the service when it is not
/// installed; `compass-service` exits with `EXIT_NOT_INSTALLED` on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotInstalled;

impl std::fmt::Display for NotInstalled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Compass service is not installed; install it with `compass service install`")
    }
}

impl std::error::Error for NotInstalled {}

/// Usage of the management commands, without the program prefix. The CLI's
/// help text repeats it, because Clap attributes need a literal.
const SERVICE_COMMAND_USAGE: &str = "install [--no-start] | start | stop | uninstall [--purge]";

/// What a `compass-service` invocation should do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    Service,
    Foreground,
    Manage(ServiceCommand),
}

/// A service management command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceCommand {
    /// Copy the binaries, register the service and, unless `start` is false,
    /// start it.
    Install {
        start: bool,
    },
    Start,
    Stop,
    /// Stop and delete the service. With `purge`, also delete the installed
    /// binaries and the data directory (index, cursors, configuration, logs).
    Uninstall {
        purge: bool,
    },
    /// The setup program's step before it replaces the files, run from the
    /// installed copy: end the launchers running from the install directory,
    /// in every session (the setup's own check reaches only its session),
    /// then stop the service. It fails, with the service untouched, if a
    /// launcher cannot be ended, and with `NotInstalled` (after ending the
    /// launchers) when there is no service.
    InstallerPrepare,
    /// The setup program's step after it has copied the files: register the
    /// service, or update an existing registration (an upgrade, or a manual
    /// installation being adopted), and start it. Only `compass-service
    /// --installer-setup` reaches it, never `compass service`.
    InstallerSetup,
    /// The setup program's uninstaller's step before it deletes the files:
    /// stop and delete the service, end the running launchers and remove
    /// their startup entries and the `PATH` entry; with `purge`, also delete
    /// the data directory and the current account's launcher files. The
    /// files themselves are the uninstaller's.
    InstallerRemove {
        purge: bool,
    },
}

/// Parse a management command: an action followed by its options, such as
/// `["install", "--no-start"]`.
pub fn parse_service_command(args: &[String]) -> Result<ServiceCommand> {
    let usage = || anyhow!("usage: compass service {SERVICE_COMMAND_USAGE}");
    let (action, options) = args.split_first().ok_or_else(usage)?;
    let mut start = true;
    let mut purge = false;
    let action = action.to_ascii_lowercase();
    for option in options {
        match (action.as_str(), option.as_str()) {
            ("install", "--no-start") => start = false,
            ("uninstall", "--purge") => purge = true,
            _ => bail!("unexpected `{option}` for `{action}`; usage: compass service {SERVICE_COMMAND_USAGE}"),
        }
    }
    match action.as_str() {
        "install" => Ok(ServiceCommand::Install { start }),
        "start" => Ok(ServiceCommand::Start),
        "stop" => Ok(ServiceCommand::Stop),
        "uninstall" => Ok(ServiceCommand::Uninstall { purge }),
        _ => Err(usage()),
    }
}

/// Parse `compass-service` arguments (excluding the program name).
pub fn parse_launch_args(args: &[String]) -> Result<Launch> {
    let usage = || {
        anyhow!(
            "usage: compass-service [--service|--foreground|--install [--no-start]|--start|--stop|--uninstall [--purge]]"
        )
    };
    match args {
        [] => Ok(Launch::Service),
        [flag] if flag == SERVICE_LAUNCH_ARGUMENT => Ok(Launch::Service),
        [flag] if flag == "--foreground" => Ok(Launch::Foreground),
        // The setup program's contract (`crates/compass-ui/installer/hooks.nsh`), left out
        // of the usage on purpose.
        [flag] if flag == INSTALLER_PREPARE_ARGUMENT => {
            Ok(Launch::Manage(ServiceCommand::InstallerPrepare))
        }
        [flag] if flag == INSTALLER_SETUP_ARGUMENT => {
            Ok(Launch::Manage(ServiceCommand::InstallerSetup))
        }
        [flag] if flag == INSTALLER_REMOVE_ARGUMENT => {
            Ok(Launch::Manage(ServiceCommand::InstallerRemove {
                purge: false,
            }))
        }
        [flag, purge] if flag == INSTALLER_REMOVE_ARGUMENT && purge == "--purge" => {
            Ok(Launch::Manage(ServiceCommand::InstallerRemove {
                purge: true,
            }))
        }
        [action, options @ ..] => {
            let action = action
                .strip_prefix("--")
                .filter(|action| ["install", "start", "stop", "uninstall"].contains(action))
                .ok_or_else(usage)?;
            let mut command = vec![action.to_string()];
            command.extend(options.iter().cloned());
            parse_service_command(&command)
                .map(Launch::Manage)
                .map_err(|_| usage())
        }
    }
}

/// Launch arguments registered for the installed service.
pub fn service_launch_arguments() -> Vec<std::ffi::OsString> {
    vec![SERVICE_LAUNCH_ARGUMENT.into()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn installer_launch_arguments_select_service_mode() {
        let args: Vec<String> = service_launch_arguments()
            .into_iter()
            .map(|arg| arg.into_string().unwrap())
            .collect();
        assert_eq!(parse_launch_args(&args).unwrap(), Launch::Service);
    }

    #[test]
    fn launch_arguments_cover_every_mode() {
        let parse = |args: &[&str]| parse_launch_args(&strings(args));
        assert_eq!(parse(&[]).unwrap(), Launch::Service);
        assert_eq!(parse(&["--foreground"]).unwrap(), Launch::Foreground);
        assert_eq!(
            parse(&["--uninstall"]).unwrap(),
            Launch::Manage(ServiceCommand::Uninstall { purge: false })
        );
        assert_eq!(
            parse(&["--install", "--no-start"]).unwrap(),
            Launch::Manage(ServiceCommand::Install { start: false })
        );
        assert_eq!(
            parse(&["--uninstall", "--purge"]).unwrap(),
            Launch::Manage(ServiceCommand::Uninstall { purge: true })
        );
        assert_eq!(
            parse(&["--installer-prepare"]).unwrap(),
            Launch::Manage(ServiceCommand::InstallerPrepare)
        );
        assert!(parse(&["--installer-prepare", "--purge"]).is_err());
        assert_eq!(
            parse(&["--installer-setup"]).unwrap(),
            Launch::Manage(ServiceCommand::InstallerSetup)
        );
        assert_eq!(
            parse(&["--installer-remove"]).unwrap(),
            Launch::Manage(ServiceCommand::InstallerRemove { purge: false })
        );
        assert_eq!(
            parse(&["--installer-remove", "--purge"]).unwrap(),
            Launch::Manage(ServiceCommand::InstallerRemove { purge: true })
        );
        assert!(parse(&["--installer-setup", "--no-start"]).is_err());
        assert!(parse(&["--installer-remove", "--no-start"]).is_err());
        assert!(parse(&["--bogus"]).is_err());
        assert!(parse(&["install"]).is_err());
        assert!(parse(&["--service", "--foreground"]).is_err());
        assert!(parse(&["--foreground", "--purge"]).is_err());
    }

    #[test]
    fn service_commands_accept_only_their_own_options() {
        let parse = |args: &[&str]| parse_service_command(&strings(args));
        assert_eq!(
            parse(&["install"]).unwrap(),
            ServiceCommand::Install { start: true }
        );
        assert_eq!(
            parse(&["INSTALL", "--no-start"]).unwrap(),
            ServiceCommand::Install { start: false }
        );
        assert_eq!(parse(&["start"]).unwrap(), ServiceCommand::Start);
        assert_eq!(parse(&["stop"]).unwrap(), ServiceCommand::Stop);
        assert_eq!(
            parse(&["uninstall", "--purge"]).unwrap(),
            ServiceCommand::Uninstall { purge: true }
        );
        assert!(parse(&[]).is_err());
        assert!(parse(&["restart"]).is_err());
        assert!(parse(&["install", "--purge"]).is_err());
        assert!(parse(&["uninstall", "--no-start"]).is_err());
        assert!(parse(&["start", "--no-start"]).is_err());
        // The setup program's operations are not `compass service` commands.
        assert!(parse(&["installer-setup"]).is_err());
        assert!(parse(&["installer-remove", "--purge"]).is_err());
    }
}
