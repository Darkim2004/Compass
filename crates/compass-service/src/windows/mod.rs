//! Windows host: SCM service, named-pipe IPC and the NTFS/portable indexer.

mod client;
mod config;
mod delta;
mod drives;
mod host;
mod install;
mod journal;
mod journal_creation;
mod metadata;
mod parked;
mod path_env;
mod persistence;
mod removal;
mod running;
mod scanner;
mod scope;
mod security;
mod seed;
mod server;
pub mod startup;
mod state;
mod units;
mod volume;
mod watch;

#[cfg(test)]
mod test_support;

pub(crate) use client::{request, request_with_timeout};
pub(crate) use host::{run_foreground, run_service};
pub(crate) use install::manage_service;
pub use install::{installed_by_setup, setup_versions, SetupVersions};

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

const PIPE_NAME: &str = r"\\.\pipe\Compass.Index.v1";

/// The pipe name with the `COMPASS_PIPE_NAME` override applied, which
/// foreground hosts and their clients share.
fn pipe_name_from_env() -> String {
    std::env::var("COMPASS_PIPE_NAME").unwrap_or_else(|_| PIPE_NAME.to_string())
}

const SERVICE_NAME: &str = "CompassIndexService";
const SERVICE_DISPLAY_NAME: &str = "Compass Index Service";

struct Handle(HANDLE);
// Ownership of each pipe HANDLE moves to exactly one client thread; the
// Win32 handle itself is safe to transfer between threads.
unsafe impl Send for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
    value.as_ref().encode_wide().chain(Some(0)).collect()
}
