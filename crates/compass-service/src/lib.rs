//! Windows service host and local named-pipe IPC for Compass.
//!
//! The pipe is restricted to authenticated local users and rejects remote pipe
//! clients. Search and status are available to local users; rebuild requests
//! are additionally checked against the client's effective Administrators
//! token while identifying it. Clients connect at identification level (the
//! server cannot act as them) and refuse a pipe not owned by SYSTEM or
//! Administrators, so a process squatting the pipe name cannot pose as Compass.

use anyhow::Result;

mod launch;
mod log;
mod protocol;
#[cfg(not(windows))]
mod unsupported;
#[cfg(windows)]
mod windows;

#[cfg(not(windows))]
use self::unsupported as platform;
#[cfg(windows)]
use self::windows as platform;

pub use launch::{parse_launch_args, service_launch_arguments, Launch, SERVICE_LAUNCH_ARGUMENT};
pub use protocol::{Reply, Request, Status};

/// Send a request to the service's local named pipe and decode one response.
/// The protocol is a four-byte little-endian payload size followed by JSON.
pub fn request(request: Request) -> Result<Reply> {
    platform::request(request)
}

/// Install, start, stop, or uninstall the Windows service.
///
/// Supported actions are `install`, `start`, `stop`, and `uninstall`.
pub fn manage_service(action: &str) -> Result<()> {
    platform::manage_service(action)
}

/// Run the host as a foreground process. This is useful for diagnostics and
/// does not require the Service Control Manager.
pub fn run_foreground() -> Result<()> {
    platform::run_foreground()
}

/// Dispatch the process to the Windows Service Control Manager.
pub fn run_service() -> Result<()> {
    platform::run_service()
}

#[cfg(test)]
mod launch_tests {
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
