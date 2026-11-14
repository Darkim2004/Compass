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
#[cfg(test)]
mod test_support;
#[cfg(not(windows))]
mod unsupported;
#[cfg(windows)]
mod windows;

#[cfg(not(windows))]
use self::unsupported as platform;
#[cfg(windows)]
use self::windows as platform;

pub use launch::{
    parse_launch_args, parse_service_command, service_launch_arguments, Launch, ServiceCommand,
    SERVICE_LAUNCH_ARGUMENT,
};
pub use protocol::{Reply, Request, Status};

/// Send a request to the service's local named pipe and decode one response.
/// The protocol is a four-byte little-endian payload size followed by JSON.
pub fn request(request: Request) -> Result<Reply> {
    platform::request(request)
}

/// `request`, failing if any read or write of the exchange makes no progress
/// for `timeout` (`request` allows 30 s): a service that accepted the
/// connection but stopped replying then gives an error naming the wait
/// instead of holding the caller. Waiting for a free pipe instance is
/// bounded separately (5 s).
pub fn request_with_timeout(request: Request, timeout: std::time::Duration) -> Result<Reply> {
    platform::request_with_timeout(request, timeout)
}

/// Install, start, stop, or uninstall the Windows service. Returns messages
/// for the user, such as the next step after `install --no-start`.
pub fn manage_service(command: ServiceCommand) -> Result<Vec<String>> {
    platform::manage_service(command)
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
