mod client;
mod install;
mod known_drives;
mod path_env;
mod removal;
mod running;
mod security;
mod server;
mod service_manager;
pub mod startup;
mod watcher;

#[cfg(test)]
pub(crate) mod test_support;

pub(crate) use crate::host::run_foreground;
pub(crate) use client::{request, request_with_timeout};
pub(crate) use install::manage_service;
pub use install::{installed_by_setup, setup_versions, SetupVersions};
pub(crate) use known_drives::google_drives;
pub(crate) use removal::{final_path, Guard, Pin};
#[cfg(test)]
pub(crate) use removal::{open_alone, open_alone_once};
pub(crate) use security::protect_data_directory;
pub(crate) use server::Listener;
pub(crate) use service_manager::run_service;
pub(crate) use watcher::{TreeWatcher, WatchLimits};

use compass_windows::FolderKey;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};

pub(crate) const CHANNEL: &str = "pipe";
pub(crate) const REBUILDER: &str = "an administrator";

const PIPE_NAME: &str = r"\\.\pipe\Compass.Index.v1";

pub(crate) fn left_out_below(_: &Path) -> anyhow::Result<Vec<PathBuf>> {
    Ok(Vec::new())
}
pub(crate) fn is_encrypted(_: &Path) -> bool {
    false
}
pub(crate) fn is_unlocked(_: &Path, _: &FolderKey) -> Option<bool> {
    None
}

#[derive(Default)]
pub(crate) struct Mounts {}

impl Mounts {
    pub(crate) fn now() -> anyhow::Result<Self> {
        Ok(Self {})
    }
    pub(crate) fn disks(&self) -> Vec<PathBuf> {
        Vec::new()
    }
    pub(crate) fn still_there(&self, _: &[PathBuf]) -> Vec<PathBuf> {
        Vec::new()
    }
    pub(crate) fn changed_since(&self, _: &Self) -> Vec<PathBuf> {
        Vec::new()
    }
}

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
