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
#[cfg(windows)]
use compass_log as log;
mod protocol;
pub mod release;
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

/// The setup program's product name (`productName` in the launcher's
/// `tauri.conf.json`): its entry in Installed apps is named after it.
pub const SETUP_PRODUCT_NAME: &str = "Compass";

/// The launcher's per-user start-at-login entry, shared by the launcher
/// (which writes it) and the installation (which removes it).
#[cfg(windows)]
pub use self::windows::startup;
/// Whether an executable belongs to the installation the setup program owns,
/// which only a newer setup may upgrade (the launcher's updater), and the
/// versions its Installed apps entry records.
#[cfg(windows)]
pub use self::windows::{installed_by_setup, setup_versions, SetupVersions};
pub use launch::{
    parse_launch_args, parse_service_command, service_launch_arguments, Launch, NotInstalled,
    ServiceCommand, EXIT_NOT_INSTALLED, EXIT_PREPARE_FAILED, SERVICE_LAUNCH_ARGUMENT,
};
pub use protocol::{unreachable, Reply, Request, Status, Unreachable};

/// Send a request to the service's local named pipe and decode one response.
/// The protocol is a four-byte little-endian payload size followed by JSON.
pub fn request(request: Request) -> Result<Reply> {
    platform::request(request)
}

/// `request` within one total budget: waiting for a free pipe instance,
/// sending the request and reading the whole reply must all be done within
/// `timeout` of the call, or it fails with "the Compass service did not
/// reply within N s". Nothing is read or written once the budget is spent,
/// and a reply completed after it is rejected. (`request` instead lets each
/// read or write stall for up to 30 s and waits up to 5 s for an instance,
/// with no bound on the whole.)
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
