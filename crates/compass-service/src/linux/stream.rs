use crate::exchange::{timed_out, Limit};
use nix::sys::socket::{getsockopt, sockopt::PeerCredentials};
use std::io::{self, Read, Write};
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
