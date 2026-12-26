mod btrfs;
mod budget;
mod client;
mod disks;
mod endpoint;
mod fanotify;
mod handles;
mod inotify;
mod mounts;
#[cfg(all(
    target_os = "linux",
    target_endian = "little",
    target_pointer_width = "64",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64"
    )
))]
mod narrow;
#[cfg(not(all(
    target_os = "linux",
    target_endian = "little",
    target_pointer_width = "64",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64"
    )
)))]
mod narrow {
    pub(super) fn narrow() -> anyhow::Result<()> {
        anyhow::bail!("the service cannot limit its system calls on this architecture")
    }
}
mod pin;
mod reach;
mod server;
mod service;
mod stream;
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod test_trees;
mod watcher;

pub(crate) use crate::host::run_foreground;
pub(crate) use client::{request, request_with_timeout};
pub(super) use compass_windows::{is_encrypted, is_unlocked};
pub(super) use inotify::WatchLimits;
pub(super) use mounts::{left_out_below, Mounts};
pub(super) use pin::Pin;
pub(crate) use server::Listener;
pub(super) use service::{manage_service, protect_data_directory, run_service};
pub(super) use watcher::TreeWatcher;

use crate::root_cell::{RootCell, Unguarded};
use anyhow::Result;
use std::path::Path;
use std::sync::Arc;

pub(crate) const CHANNEL: &str = "socket";
pub(crate) const REBUILDER: &str = "root or the account of the host";

pub(super) fn google_drives(_: Vec<String>) -> Vec<bool> {
    Vec::new()
}
pub(super) fn final_path(_: &Path) -> Option<String> {
    None
}

pub(super) struct Guard;

impl Guard {
    pub(super) fn new(_: &Arc<RootCell>, _epoch: u64) -> Result<Self, Unguarded> {
        Ok(Self)
    }
}
