use crate::exchange::{timed_out, Limit};
use compass_core::Account;
use nix::libc;
use nix::sys::socket::{getsockopt, sockopt::PeerCredentials};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::time::Duration;

// The kernel's timeout is for each buffer a write fills; this much always fits in one.
const MOST_PER_WRITE: usize = 32 * 1024;

pub(crate) struct TimedSocket {
    socket: UnixStream,
    pub(super) receive: Limit,
    pub(super) send: Limit,
}

impl TimedSocket {
    pub(super) fn new(socket: UnixStream, limit: Limit) -> Self {
        Self {
            socket,
            receive: limit,
            send: limit,
        }
    }

    pub(super) fn peer(&self) -> io::Result<u32> {
        peer(&self.socket)
    }
}

pub(super) fn peer(socket: &UnixStream) -> io::Result<u32> {
    Ok(getsockopt(socket, PeerCredentials)?.uid())
}

// As it was when it connected.
pub(super) fn account_of(socket: &UnixStream) -> io::Result<Account> {
    let peer = getsockopt(socket, PeerCredentials)?;
    let mut groups = peer_groups(socket, 32)?;
    groups.push(peer.gid());
    Ok(Account {
        user: peer.uid(),
        groups,
    })
}

fn peer_groups(socket: &UnixStream, room: usize) -> io::Result<Vec<u32>> {
    let mut groups = vec![0u32; room];
    loop {
        let mut length = size_of_val(groups.as_slice()) as libc::socklen_t;
        // SAFETY: `socket` is open, and `groups` has room for the `length` bytes that the kernel may write.
        let answer = unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERGROUPS,
                groups.as_mut_ptr().cast(),
                &mut length,
            )
        };
        let error = io::Error::last_os_error();
        let told = length as usize / size_of::<u32>();
        if answer == 0 {
            groups.truncate(told);
            return Ok(groups);
        }
        if error.raw_os_error() != Some(libc::ERANGE) || told <= groups.len() {
            return Err(error);
        }
        groups.resize(told, 0);
    }
}

impl Read for TimedSocket {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.socket.set_read_timeout(Some(left_of(self.receive)?))?;
        self.socket.read(buffer).map_err(stalled)
    }
}

impl Write for TimedSocket {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.socket.set_write_timeout(Some(left_of(self.send)?))?;
        let length = buffer.len().min(MOST_PER_WRITE);
        self.socket.write(&buffer[..length]).map_err(stalled)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn left_of(limit: Limit) -> io::Result<Duration> {
    let left = limit.remaining();
    if left.is_zero() {
        return Err(timed_out());
    }
    Ok(left)
}

pub(super) fn stalled(error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::WouldBlock {
        timed_out()
    } else {
        error
    }
}

#[cfg(test)]
mod tests;
