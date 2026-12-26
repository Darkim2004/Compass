use super::narrow::narrow;
use crate::host::{run_until_signalled, HostProgress};
use crate::log;
use crate::ServiceCommand;
use anyhow::{bail, ensure, Context, Result};
use compass_core::condition::code;
use nix::unistd::geteuid;
use std::ffi::OsStr;
use std::fs::{set_permissions, Permissions};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixDatagram;
use std::path::Path;

const READINESS_SOCKET: &str = "NOTIFY_SOCKET";

pub(crate) fn run_service() -> Result<()> {
    ensure!(
        !geteuid().is_root() && std::env::var_os(READINESS_SOCKET).is_some(),
        "the Compass service is started by systemd, with the unit that comes with this version and \
         not as root: `sudo systemctl start compass`. To index your own files instead: \
         `compass-service --foreground`"
    );
    if let Err(error) = narrow() {
        log::fatal(code::HOST_FAILED, &format!("{error:#}"));
        return Err(error);
    }
    run_until_signalled(false, &|progress| {
        if matches!(progress, HostProgress::Running) {
            tell_systemd();
        }
    })
}

fn tell_systemd() {
    let Some(socket) = std::env::var_os(READINESS_SOCKET) else {
        return;
    };
    if let Err(error) = send_ready(&socket) {
        log::warn(&format!("cannot tell systemd that it is ready: {error}"));
    }
}

fn send_ready(socket: &OsStr) -> io::Result<()> {
    UnixDatagram::unbound()?.send_to(b"READY=1", socket)?;
    Ok(())
}

pub(crate) fn manage_service(_: ServiceCommand) -> Result<Vec<String>> {
    bail!("on Linux systemd manages the service: use `systemctl`, for example `sudo systemctl restart compass`")
}

pub(crate) fn protect_data_directory(path: &Path) -> Result<()> {
    set_permissions(path, Permissions::from_mode(0o700))
        .with_context(|| format!("let only its owner read {}", path.display()))
}

#[cfg(test)]
mod tests;
