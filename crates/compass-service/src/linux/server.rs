use super::client::connect;
use super::endpoint::{foreground_socket, SERVICE_SOCKET};
use super::stream::TimedSocket;
use crate::exchange::{Limit, CONNECT_PATIENCE};
use crate::scanner::ScanSignal;
use crate::serving::{io_outcome, listener_backoff, serve_client, ListenerReports, Operation};
use crate::state::SharedState;
use anyhow::{bail, Context, Result};
use nix::sys::socket::{self, AddressFamily, Backlog, Shutdown, SockFlag, SockType, UnixAddr};
use nix::unistd::{geteuid, Group};
use std::fs::{self, File, OpenOptions, Permissions, TryLockError};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{chown, FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

const CLIENT_PATIENCE: Duration = Duration::from_secs(30);
const SERVICE_GROUP: &str = "compass";

#[derive(Clone, Copy)]
pub(super) enum Access {
    Owner,
    Group(u32),
}

pub(crate) struct Listener {
    socket: UnixListener,
    _lock: File,
}

impl Listener {
    pub(crate) fn open(foreground: bool) -> Result<Self> {
        if foreground {
            Self::claim(&foreground_socket()?, Access::Owner)
        } else {
            let group = group_named(SERVICE_GROUP)?;
            Self::claim(Path::new(SERVICE_SOCKET), Access::Group(group))
        }
    }

    pub(super) fn claim(path: &Path, access: Access) -> Result<Self> {
        let address = UnixAddr::new(path)
            .with_context(|| format!("use {} as a socket's path", path.display()))?;
        let lock = lock_beside(path)?;
        clear_stale(path)?;
        let socket = listen_at(path, &address, access)
            .with_context(|| format!("listen on {}", path.display()))?;
        Ok(Self {
            socket,
            _lock: lock,
        })
    }

    pub(crate) fn serve(
        &self,
        shared: SharedState,
        scan_tx: ScanSignal,
        stop: &AtomicBool,
    ) -> Result<()> {
        let mut failures = 0u32;
        let mut reports = ListenerReports::new();
        while !stop.load(Ordering::SeqCst) {
            let accepted = self.socket.accept();
            if stop.load(Ordering::SeqCst) {
                break;
            }
            reports.report(
                Operation::AcceptClient,
                io_outcome(&accepted, "accept a connection"),
            );
            let Ok((client, _)) = accepted else {
                listener_backoff(&mut failures);
                continue;
            };
            let (state, scan) = (Arc::clone(&shared), scan_tx.clone());
            let spawned = thread::Builder::new()
                .name("compass-client".into())
                .spawn(move || {
                    let _ = answer(client, state, scan, CLIENT_PATIENCE);
                });
            reports.report(
                Operation::StartHandler,
                io_outcome(&spawned, "spawn client handler"),
            );
            match spawned {
                Ok(_) => failures = 0,
                Err(_) => listener_backoff(&mut failures),
            }
        }
        Ok(())
    }

    pub(crate) fn wake(&self) {
        let _ = socket::shutdown(self.socket.as_raw_fd(), Shutdown::Both);
    }
}

fn group_named(name: &str) -> Result<u32> {
    let found = Group::from_name(name).with_context(|| format!("look up the group `{name}`"))?;
    match found {
        Some(group) => Ok(group.gid.as_raw()),
        None => bail!(
            "there is no group `{name}`, whose members may search; create it with \
             `groupadd --system {name}`"
        ),
    }
}

fn lock_beside(socket: &Path) -> Result<File> {
    let mut path = socket.as_os_str().to_owned();
    path.push(".lock");
    let path = PathBuf::from(path);
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)
        .with_context(|| format!("open {}", path.display()))?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(TryLockError::WouldBlock) => bail!(
            "another Compass host is already serving {}",
            socket.display()
        ),
        Err(TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("lock {}", path.display()))
        }
    }
}

fn clear_stale(path: &Path) -> Result<()> {
    let found = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        found => found.with_context(|| format!("look at {}", path.display()))?,
    };
    if !found.file_type().is_socket() {
        bail!("{} exists and is not a socket", path.display());
    }
    match connect(path, Limit::Idle(CONNECT_PATIENCE)) {
        Err(error) if error.kind() == io::ErrorKind::ConnectionRefused => fs::remove_file(path)
            .with_context(|| format!("remove the stale socket {}", path.display())),
        Err(error) => {
            Err(error).with_context(|| format!("tell whether anyone listens on {}", path.display()))
        }
        Ok(_) => bail!("another program is listening on {}", path.display()),
    }
}

fn listen_at(path: &Path, address: &UnixAddr, access: Access) -> io::Result<UnixListener> {
    let socket = socket::socket(
        AddressFamily::Unix,
        SockType::Stream,
        SockFlag::SOCK_CLOEXEC,
        None,
    )?;
    socket::bind(socket.as_raw_fd(), address)?;
    let mode = match access {
        Access::Owner => 0o600,
        Access::Group(group) => {
            chown(path, Some(0), Some(group))?;
            0o660
        }
    };
    fs::set_permissions(path, Permissions::from_mode(mode))?;
    // Last: until then every connection is refused, whatever mode the umask gave the file.
    socket::listen(&socket, Backlog::MAXALLOWABLE)?;
    Ok(UnixListener::from(socket))
}

fn answer(
    client: UnixStream,
    shared: SharedState,
    scan_tx: ScanSignal,
    patience: Duration,
) -> Result<()> {
    let mut stream = TimedSocket::new(client, Limit::total(patience));
    stream.send = Limit::Idle(patience);
    serve_client(stream, shared, scan_tx, |stream| {
        Ok(may_rebuild(stream.peer()?, geteuid().as_raw()))
    })
}

fn may_rebuild(client: u32, host: u32) -> bool {
    client == 0 || client == host
}

#[cfg(test)]
mod tests;
