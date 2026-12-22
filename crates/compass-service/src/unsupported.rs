use crate::{Reply, Request, ServiceCommand};
use anyhow::{anyhow, Result};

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
