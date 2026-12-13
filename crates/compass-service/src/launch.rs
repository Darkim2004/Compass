use anyhow::{anyhow, bail, Result};

pub const SERVICE_LAUNCH_ARGUMENT: &str = "--service";

pub const INSTALLER_PREPARE_ARGUMENT: &str = "--installer-prepare";
pub const INSTALLER_SETUP_ARGUMENT: &str = "--installer-setup";
pub const INSTALLER_REMOVE_ARGUMENT: &str = "--installer-remove";

pub const EXIT_NOT_INSTALLED: i32 = 2;

pub const EXIT_PREPARE_FAILED: i32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotInstalled;

impl std::fmt::Display for NotInstalled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Compass service is not installed; install it with `compass service install`")
    }
}

impl std::error::Error for NotInstalled {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reported;

impl std::fmt::Display for Reported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the error was reported above")
    }
}

impl std::error::Error for Reported {}

// The CLI's `after_help` repeats this text: Clap attributes need a literal.
const SERVICE_COMMAND_USAGE: &str = "install [--no-start] | start | stop | uninstall [--purge]";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    Service,
    Foreground,
    Manage(ServiceCommand),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceCommand {
    Install { start: bool },
    Start,
    Stop,
    Uninstall { purge: bool },
    InstallerPrepare,
    InstallerSetup,
    InstallerRemove { purge: bool },
}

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

pub fn service_launch_arguments() -> Vec<std::ffi::OsString> {
    vec![SERVICE_LAUNCH_ARGUMENT.into()]
}

#[cfg(test)]
mod tests;
