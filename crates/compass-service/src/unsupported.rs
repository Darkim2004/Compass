use crate::root_cell::{RootCell, Unguarded};
use crate::scanner::ScanSignal;
use crate::state::SharedState;
use crate::{Reply, Request, ServiceCommand};
use anyhow::{anyhow, Result};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

fn unsupported() -> anyhow::Error {
    anyhow!("Compass service host is supported only on Windows")
}
pub(super) fn google_drives(_: Vec<String>) -> Vec<bool> {
    Vec::new()
}
pub(super) fn request(_: Request) -> Result<Reply> {
    Err(unsupported())
}
pub(super) fn request_with_timeout(_: Request, _: std::time::Duration) -> Result<Reply> {
    Err(unsupported())
}
pub(super) fn manage_service(_: ServiceCommand) -> Result<Vec<String>> {
    Err(unsupported())
}
pub(super) fn run_foreground() -> Result<()> {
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

pub(super) struct Listener;

impl Listener {
    pub(super) fn open(_foreground: bool) -> Result<Self> {
        Err(unsupported())
    }

    pub(super) fn serve(&self, _: SharedState, _: ScanSignal, _: &AtomicBool) -> Result<()> {
        Err(unsupported())
    }

    pub(super) fn wake(&self) {}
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
