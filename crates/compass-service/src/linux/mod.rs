mod client;
mod endpoint;
mod mounts;
mod server;
mod stream;
#[cfg(test)]
pub(crate) mod test_support;

pub(crate) use crate::host::run_foreground;
pub(crate) use client::{request, request_with_timeout};
pub(super) use mounts::mounts_below;
pub(crate) use server::Listener;

use crate::root_cell::{RootCell, Unguarded};
use crate::ServiceCommand;
use anyhow::{anyhow, Result};
use std::path::Path;
use std::sync::Arc;

pub(crate) const CHANNEL: &str = "socket";
pub(crate) const REBUILDER: &str = "root or the account of the host";

fn unsupported() -> anyhow::Error {
    anyhow!("Compass runs as a service only on Windows")
}
pub(super) fn google_drives(_: Vec<String>) -> Vec<bool> {
    Vec::new()
}
pub(super) fn manage_service(_: ServiceCommand) -> Result<Vec<String>> {
    Err(unsupported())
}
pub(super) fn run_service() -> Result<()> {
    Err(unsupported())
}
pub(super) fn protect_data_directory(_: &Path) -> Result<()> {
    Err(unsupported())
}
pub(super) fn final_path(_: &Path) -> Option<String> {
    None
}

pub(super) struct Pin;

impl Pin {
    pub(super) fn of(_: &Path) -> Option<Self> {
        None
    }

    pub(super) fn lost(&self) -> Option<&'static str> {
        None
    }
}

// The cell drops a pin where the order matters, as the Windows one needs.
impl Drop for Pin {
    fn drop(&mut self) {}
}

pub(super) struct Guard;

impl Guard {
    pub(super) fn new(_: &Arc<RootCell>, _epoch: u64) -> Result<Self, Unguarded> {
        Ok(Self)
    }
}
