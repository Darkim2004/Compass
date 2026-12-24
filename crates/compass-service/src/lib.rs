use anyhow::Result;

mod bounded;
mod changes;
mod config;
mod delta;
mod drives;
#[cfg_attr(not(windows), allow(dead_code))] // Only the pipe has a client so far.
mod exchange;
#[cfg_attr(not(windows), allow(dead_code))] // Nothing starts the host outside Windows yet.
mod host;
mod journal;
mod journal_creation;
mod known_drives;
mod launch;
mod metadata;
mod parked;
mod persistence;
#[cfg_attr(not(windows), allow(dead_code))] // Only the pipe carries messages so far.
mod protocol;
pub mod release;
#[cfg_attr(not(windows), allow(dead_code))] // Only Windows announces that a drive leaves.
mod root_cell;
mod scanner;
mod scope;
mod seed;
#[cfg_attr(not(windows), allow(dead_code))] // Only the pipe has a server so far.
mod serving;
mod state;
#[cfg(test)]
mod test_support;
mod units;
#[cfg(not(windows))]
mod unsupported;
mod volume;
mod watch;
#[cfg(windows)]
mod windows;

use compass_log as log;

#[cfg(not(windows))]
use self::unsupported as platform;
#[cfg(windows)]
use self::windows as platform;

pub const SETUP_PRODUCT_NAME: &str = "Compass";

#[cfg(windows)]
pub use self::windows::startup;
#[cfg(windows)]
pub use self::windows::{installed_by_setup, setup_versions, SetupVersions};
pub use bounded::Bounded;
pub use known_drives::{settle_search, settle_status};
pub use launch::{
    parse_launch_args, parse_service_command, service_launch_arguments, Launch, NotInstalled,
    Reported, ServiceCommand, EXIT_NOT_INSTALLED, EXIT_PREPARE_FAILED, SERVICE_LAUNCH_ARGUMENT,
};
pub use protocol::{
    unreachable, Followed, Reply, Request, Status, Unreachable, VolumeState, VolumeStatus,
};

pub fn request(request: Request) -> Result<Reply> {
    platform::request(request)
}

pub fn request_with_timeout(request: Request, timeout: std::time::Duration) -> Result<Reply> {
    platform::request_with_timeout(request, timeout)
}

pub fn manage_service(command: ServiceCommand) -> Result<Vec<String>> {
    platform::manage_service(command)
}

pub fn run_foreground() -> Result<()> {
    platform::run_foreground()
}

pub fn run_service() -> Result<()> {
    platform::run_service()
}
