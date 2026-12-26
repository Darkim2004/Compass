use super::endpoint::{client_endpoints, Endpoint};
use super::stream::{left_of, peer, stalled, TimedSocket};
use crate::exchange::{converse, not_replying, Limit, CONNECT_PATIENCE, DEFAULT_REPLY_TIMEOUT};
use crate::protocol::Refused;
use crate::{Reply, Request};
use anyhow::{anyhow, bail, Context, Result};
use nix::sys::socket::{self, AddressFamily, SockFlag, SockType, UnixAddr};
use nix::unistd::geteuid;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

const NOT_ADMITTED: &str = "only root and members of the `compass` group may search; an \
    administrator can add an account with `usermod -aG compass NAME`, which takes effect at the \
    next sign-in";

pub(crate) fn request(request: Request) -> Result<Reply> {
    let limit = Limit::Idle(DEFAULT_REPLY_TIMEOUT);
    exchange(&client_endpoints()?, &request, limit)
}

pub(crate) fn request_with_timeout(request: Request, timeout: Duration) -> Result<Reply> {
    let limit = Limit::total(timeout);
    exchange(&client_endpoints()?, &request, limit)
}

pub(super) fn exchange(endpoints: &[Endpoint], request: &Request, limit: Limit) -> Result<Reply> {
    let (endpoint, socket) = first_running(endpoints, limit)?;
    verify_server(endpoint, &socket).context(Refused)?;
    converse(&mut TimedSocket::new(socket, limit), request, limit)
}

fn first_running(endpoints: &[Endpoint], limit: Limit) -> Result<(&Endpoint, UnixStream)> {
    let mut outcome = Err(anyhow!("there is no socket to connect to"));
    for endpoint in endpoints {
        let connected = connect(&endpoint.path, limit);
        let go_on = connected.as_ref().is_err_and(is_not_running);
        outcome = connected
            .map(|socket| (endpoint, socket))
            .map_err(|error| explained(endpoint, error, limit));
        if !go_on {
            break;
        }
    }
    outcome
}

pub(super) fn connect(path: &Path, limit: Limit) -> io::Result<UnixStream> {
    let address = UnixAddr::new(path)?;
    let socket = UnixStream::from(socket::socket(
        AddressFamily::Unix,
        SockType::Stream,
        SockFlag::SOCK_CLOEXEC,
        None,
    )?);
    // On Linux this also bounds connect, which waits while the queue is full.
    socket.set_write_timeout(Some(left_of(limit)?.min(CONNECT_PATIENCE)))?;
    socket::connect(socket.as_raw_fd(), &address).map_err(|error| stalled(error.into()))?;
    Ok(socket)
}

fn is_not_running(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
    )
}

fn explained(endpoint: &Endpoint, error: io::Error, limit: Limit) -> anyhow::Error {
    let not_running = is_not_running(&error);
    let not_admitted = endpoint.is_service && error.kind() == io::ErrorKind::PermissionDenied;
    let error = anyhow!(error).context(format!("connect to {}", endpoint.path.display()));
    if not_running {
        error.context("the Compass service is not running")
    } else if not_admitted {
        error.context(NOT_ADMITTED)
    } else if limit.expired() {
        not_replying(error, limit, true)
    } else {
        error
    }
}

fn verify_server(endpoint: &Endpoint, socket: &UnixStream) -> Result<()> {
    let server = peer(socket).context("read the account of the Compass service's socket")?;
    if !is_trusted(server, host_of(endpoint)?) {
        bail!(
            "refusing to use {}: it is served by the account with uid {server}, not by root or {}, \
             so it may not be the Compass service",
            endpoint.path.display(),
            if endpoint.is_service {
                "the account that owns its folder"
            } else {
                "this account"
            }
        );
    }
    Ok(())
}

// Only root can have given the service's folder to an account.
fn host_of(endpoint: &Endpoint) -> Result<u32> {
    match endpoint.path.parent().filter(|_| endpoint.is_service) {
        None => Ok(geteuid().as_raw()),
        Some(folder) => Ok(std::fs::metadata(folder)
            .with_context(|| format!("read who owns {}", folder.display()))?
            .uid()),
    }
}

fn is_trusted(server: u32, host: u32) -> bool {
    server == 0 || server == host
}

#[cfg(test)]
mod tests;
