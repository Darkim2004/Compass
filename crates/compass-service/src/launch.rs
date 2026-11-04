//! Launch modes of the `compass-service` binary.

use anyhow::{anyhow, Result};

/// Argument the installer registers with the Service Control Manager. The
/// service binary also accepts no arguments as SCM mode.
pub const SERVICE_LAUNCH_ARGUMENT: &str = "--service";

/// What a `compass-service` invocation should do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    Service,
    Foreground,
    Manage(String),
}

/// Parse `compass-service` arguments (excluding the program name).
pub fn parse_launch_args(args: &[String]) -> Result<Launch> {
    match args {
        [] => Ok(Launch::Service),
        [flag] if flag == SERVICE_LAUNCH_ARGUMENT => Ok(Launch::Service),
        [flag] if flag == "--foreground" => Ok(Launch::Foreground),
        [action]
            if ["--install", "--start", "--stop", "--uninstall"].contains(&action.as_str()) =>
        {
            Ok(Launch::Manage(action[2..].to_string()))
        }
        _ => Err(anyhow!(
            "usage: compass-service [--service|--foreground|--install|--start|--stop|--uninstall]"
        )),
    }
}

/// Launch arguments registered for the installed service.
pub fn service_launch_arguments() -> Vec<std::ffi::OsString> {
    vec![SERVICE_LAUNCH_ARGUMENT.into()]
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let parse = |args: &[&str]| {
            parse_launch_args(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>())
        };
        assert_eq!(parse(&[]).unwrap(), Launch::Service);
        assert_eq!(parse(&["--foreground"]).unwrap(), Launch::Foreground);
        assert_eq!(
            parse(&["--uninstall"]).unwrap(),
            Launch::Manage("uninstall".into())
        );
        assert!(parse(&["--bogus"]).is_err());
        assert!(parse(&["--service", "--foreground"]).is_err());
    }
}
