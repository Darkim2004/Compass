use super::client::connect;
use super::endpoint::{foreground_socket, SERVICE_SOCKET};
use super::reach::ways_to;
use super::stream::{account_of, TimedSocket};
use crate::exchange::{Limit, CONNECT_PATIENCE};
use crate::scanner::ScanSignal;
use crate::serving::{
    io_outcome, listener_backoff, serve_client, Limited, ListenerReports, Operation,
    CLIENT_PATIENCE,
};
use crate::state::SharedState;
use anyhow::{bail, Context, Result};
use compass_core::Account;
use nix::sys::socket::{self, AddressFamily, Backlog, Shutdown, SockFlag, SockType, UnixAddr};
use nix::unistd::{getegid, geteuid};
use std::fs::{self, File, OpenOptions, Permissions, TryLockError};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Access {
    Owner,
    Everyone,
}

// Whoever may connect could otherwise take every descriptor of the service, which the scanner needs too.
const MOST_GUESTS: usize = 256;

#[derive(Clone, Default)]
struct Room(Arc<AtomicUsize>);

struct Place(Room);

impl Room {
    fn place(&self) -> Option<Place> {
        let taken = self.0.fetch_add(1, Ordering::SeqCst);
        // Given back at once when there was none left.
        let place = Place(self.clone());
        (taken < MOST_GUESTS).then_some(place)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.0 .0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Guest {
    account: Account,
    _place: Place,
}

pub(crate) struct Listener {
    socket: UnixListener,
    access: Access,
    room: Room,
    _lock: File,
}

impl Listener {
    pub(crate) fn open(foreground: bool) -> Result<Self> {
        if foreground {
            Self::claim(&foreground_socket()?, Access::Owner)
        } else {
            Self::claim(Path::new(SERVICE_SOCKET), Access::Everyone)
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
            access,
            room: Room::default(),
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
            let Ok(guest) = self.guest(&client) else {
                continue;
            };
            let (state, scan, access) = (Arc::clone(&shared), scan_tx.clone(), self.access);
            let spawned = thread::Builder::new()
                .name("compass-client".into())
                .spawn(move || {
                    let _ = answer(client, guest, state, scan, access, CLIENT_PATIENCE);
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

    fn guest(&self, client: &UnixStream) -> Result<Option<Guest>> {
        if self.access == Access::Owner {
            return Ok(None);
        }
        let account = account_of(client).context("read the account of a client")?;
        if sees_all(&account, getegid().as_raw()) {
            return Ok(None);
        }
        let place = self.room.place().context("too many clients")?;
        Ok(Some(Guest {
            account,
            _place: place,
        }))
    }

    pub(crate) fn wake(&self) {
        let _ = socket::shutdown(self.socket.as_raw_fd(), Shutdown::Both);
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
        Access::Everyone => 0o666,
    };
    fs::set_permissions(path, Permissions::from_mode(mode))?;
    // Last: until then every connection is refused, whatever mode the umask gave the file.
    socket::listen(&socket, Backlog::MAXALLOWABLE)?;
    Ok(UnixListener::from(socket))
}

fn sees_all(account: &Account, group: u32) -> bool {
    account.user == 0 || account.groups.contains(&group)
}

fn answer(
    client: UnixStream,
    guest: Option<Guest>,
    shared: SharedState,
    scan_tx: ScanSignal,
    access: Access,
    patience: Duration,
) -> Result<()> {
    let mut stream = TimedSocket::new(client, Limit::total(patience));
    stream.send = Limit::Idle(patience);
    let limited = guest.as_ref().map(|guest| Limited {
        account: guest.account.clone(),
        ways_to,
    });
    serve_client(stream, shared, scan_tx, limited, |stream| {
        Ok(may_rebuild(stream.peer()?, access, geteuid().as_raw()))
    })
}

fn may_rebuild(client: u32, access: Access, host: u32) -> bool {
    client == 0 || (access == Access::Owner && client == host)
}

#[cfg(test)]
mod tests;
