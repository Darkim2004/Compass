mod changes;
mod client;
mod config;
mod delta;
mod drives;
mod host;
mod install;
mod journal;
mod journal_creation;
mod known_drives;
mod metadata;
mod parked;
mod path_env;
mod persistence;
mod removal;
mod root_cell;
mod running;
mod scanner;
mod scope;
mod security;
mod seed;
mod server;
mod service_manager;
pub mod startup;
mod state;
mod units;
mod volume;
mod watch;

#[cfg(test)]
mod test_support;

use client::connect_wakeup_pipe as wake_listener;
pub(crate) use client::{request, request_with_timeout};
pub(crate) use host::run_foreground;
pub(crate) use install::manage_service;
pub use install::{installed_by_setup, setup_versions, SetupVersions};
pub(crate) use known_drives::google_drives;
use security::protect_data_directory;
use server::pipe_server as serve;
pub(crate) use service_manager::run_service;

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

const PIPE_NAME: &str = r"\\.\pipe\Compass.Index.v1";

fn pipe_name_from_env() -> String {
    std::env::var("COMPASS_PIPE_NAME").unwrap_or_else(|_| PIPE_NAME.to_string())
}

fn listener_name(foreground: bool) -> String {
    if foreground {
        pipe_name_from_env()
    } else {
        PIPE_NAME.to_string()
    }
}

const SERVICE_NAME: &str = "CompassIndexService";
const SERVICE_DISPLAY_NAME: &str = "Compass Index Service";

struct Handle(HANDLE);
// SAFETY: each handle is owned by exactly one thread at a time, and a Win32 handle may move between threads.
unsafe impl Send for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain(Some(0)).collect()
}
