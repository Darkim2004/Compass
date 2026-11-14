//! Named-pipe client: connecting to the host and exchanging one request.
//!
//! Every read and write of a request has a deadline. Waiting for a free
//! instance was always bounded, but a service that accepted a connection
//! and then stopped replying used to hold the client in a blocking read for
//! ever: the CLI hung, and a launcher sending one request at a time stopped
//! searching altogether. The pipe is opened for overlapped I/O so a read or
//! write that makes no progress in time is cancelled.

use super::security::verify_server_owner;
use super::{pipe_name_from_env, wide, PIPE_NAME};
use crate::protocol::{read_reply_frames, write_request};
use crate::{Reply, Request};
use anyhow::{Context, Result};
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY,
    HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OVERLAPPED,
    FILE_GENERIC_READ, FILE_WRITE_DATA, OPEN_EXISTING, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Pipes::WaitNamedPipeW;
use windows_sys::Win32::System::Threading::CreateEventW;
use windows_sys::Win32::System::IO::{
    CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
};

/// How long a client waits for a free pipe instance.
const CLIENT_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// How long `request` lets one read or write of the pipe make no progress.
/// A reply is sent only once its search has run, so this bounds the slowest
/// search too: listing all 510k entries of the test VM took about 1.5 s.
pub(crate) const DEFAULT_REPLY_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) fn request(request: Request) -> Result<Reply> {
    request_on(&pipe_name_from_env(), request)
}

pub(crate) fn request_with_timeout(request: Request, timeout: Duration) -> Result<Reply> {
    request_on_with_timeout(&pipe_name_from_env(), request, timeout)
}

pub(super) fn request_on(pipe_name: &str, request: Request) -> Result<Reply> {
    request_on_with_timeout(pipe_name, request, DEFAULT_REPLY_TIMEOUT)
}

pub(super) fn request_on_with_timeout(
    pipe_name: &str,
    request: Request,
    timeout: Duration,
) -> Result<Reply> {
    let file = open_pipe(pipe_name, FILE_FLAG_OVERLAPPED)?;
    // A foreground host (reached through a pipe-name override) runs as the
    // user, so its pipe is owned by that user rather than by SYSTEM.
    verify_server_owner(
        file.as_raw_handle() as HANDLE,
        pipe_name != PIPE_NAME,
        pipe_name,
    )?;
    // Byte-mode pipes already use byte read mode. Changing handle state
    // would require extra attribute-write rights that search clients do not need.
    let mut stream = TimedPipe::new(file.into(), timeout)?;
    write_request(&mut stream, &request).map_err(|error| not_replying(error, timeout))?;
    read_reply_frames(&mut stream).map_err(|error| not_replying(error, timeout))
}

/// Name a timed-out exchange plainly; other errors pass through.
fn not_replying(error: anyhow::Error, timeout: Duration) -> anyhow::Error {
    let timed_out = error.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|error| error.kind() == io::ErrorKind::TimedOut)
    });
    if timed_out {
        error.context(format!(
            "the Compass service did not reply within {} s",
            timeout.as_secs_f64()
        ))
    } else {
        error
    }
}

/// Open a client end of the pipe, waiting up to `CLIENT_BUSY_TIMEOUT`
/// while every instance is serving another client. The connection is at
/// identification level: the server may check who the caller is (for
/// rebuild authorization) but cannot act as the caller.
pub(super) fn open_pipe_client(pipe_name: &str) -> Result<std::fs::File> {
    open_pipe(pipe_name, 0)
}

fn open_pipe(pipe_name: &str, flags: u32) -> Result<std::fs::File> {
    let name = wide(pipe_name);
    let deadline = Instant::now() + CLIENT_BUSY_TIMEOUT;
    loop {
        let raw = unsafe {
            CreateFileW(
                name.as_ptr(),
                FILE_GENERIC_READ | FILE_WRITE_DATA,
                0,
                null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION | flags,
                null_mut(),
            )
        };
        if raw != INVALID_HANDLE_VALUE {
            return Ok(unsafe { std::fs::File::from_raw_handle(raw as RawHandle) });
        }
        let error = std::io::Error::last_os_error();
        let remaining = deadline.saturating_duration_since(Instant::now());
        if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && !remaining.is_zero() {
            let wait = u32::try_from(remaining.as_millis())
                .unwrap_or(u32::MAX)
                .max(1);
            unsafe { WaitNamedPipeW(name.as_ptr(), wait) };
            continue;
        }
        return Err(error).context("connect to Compass service pipe");
    }
}

/// Connect and immediately disconnect, waking a listener blocked in
/// `ConnectNamedPipe`.
pub(super) fn connect_wakeup_pipe(pipe_name: &str) -> Result<()> {
    open_pipe_client(pipe_name).map(drop)
}

/// A pipe opened with `FILE_FLAG_OVERLAPPED` whose every read and write
/// fails with `TimedOut` if it makes no progress within `timeout`.
struct TimedPipe {
    pipe: OwnedHandle,
    /// Signalled when an operation completes (manual reset; each
    /// operation resets it as it starts).
    event: OwnedHandle,
    timeout_ms: u32,
}

impl TimedPipe {
    fn new(pipe: OwnedHandle, timeout: Duration) -> io::Result<Self> {
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            pipe,
            event: unsafe { OwnedHandle::from_raw_handle(event as RawHandle) },
            timeout_ms: u32::try_from(timeout.as_millis())
                .unwrap_or(u32::MAX - 1)
                .max(1),
        })
    }

    /// One overlapped read (`buffer` is filled) or write (`buffer` is sent).
    fn transfer(&mut self, buffer: *mut u8, length: usize, read: bool) -> io::Result<usize> {
        let pipe = self.pipe.as_raw_handle() as HANDLE;
        let length = u32::try_from(length).unwrap_or(u32::MAX);
        // SAFETY: an all-zero OVERLAPPED is its documented initial state.
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = self.event.as_raw_handle() as HANDLE;
        // SAFETY: `buffer` holds `length` bytes and, like `overlapped`,
        // outlives the operation: every path below waits for it to finish
        // (completed, failed or cancelled) before returning.
        let started = unsafe {
            if read {
                ReadFile(pipe, buffer, length, null_mut(), &mut overlapped)
            } else {
                WriteFile(pipe, buffer, length, null_mut(), &mut overlapped)
            }
        };
        if started == 0 {
            let error = unsafe { GetLastError() };
            if error != ERROR_IO_PENDING {
                return finished_with(error, read);
            }
        }
        let mut transferred = 0;
        let done = unsafe {
            GetOverlappedResultEx(pipe, &overlapped, &mut transferred, self.timeout_ms, 0)
        };
        if done != 0 {
            return Ok(transferred as usize);
        }
        let error = unsafe { GetLastError() };
        if error != WAIT_TIMEOUT {
            return finished_with(error, read);
        }
        // Cancel, then wait for the cancellation: the operation may still
        // have completed in the meantime, and its buffer and OVERLAPPED
        // must not be released before the system is done with them.
        unsafe { CancelIoEx(pipe, &overlapped) };
        let done = unsafe { GetOverlappedResult(pipe, &overlapped, &mut transferred, 1) };
        if done != 0 {
            return Ok(transferred as usize);
        }
        match unsafe { GetLastError() } {
            ERROR_OPERATION_ABORTED => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "no progress on the service pipe",
            )),
            error => finished_with(error, read),
        }
    }
}

/// The result of an operation that failed with `error`: the server closing
/// its end is the end of the data for a read.
fn finished_with(error: u32, read: bool) -> io::Result<usize> {
    if read && error == ERROR_BROKEN_PIPE {
        Ok(0)
    } else {
        Err(io::Error::from_raw_os_error(error as i32))
    }
}

impl Read for TimedPipe {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        self.transfer(buffer.as_mut_ptr(), buffer.len(), true)
    }
}

impl Write for TimedPipe {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        // WriteFile only reads from the buffer.
        self.transfer(buffer.as_ptr().cast_mut(), buffer.len(), false)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::test_support::test_pipe_name;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
        PIPE_TYPE_BYTE, PIPE_WAIT,
    };

    /// A pipe server that accepts one client, reads nothing and never
    /// replies, holding the connection until `release` is dropped.
    fn silent_server(name: &str) -> std::sync::mpsc::Sender<()> {
        let wide_name = wide(name);
        let pipe = unsafe {
            CreateNamedPipeW(
                wide_name.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                65536,
                65536,
                0,
                null(),
            )
        };
        assert_ne!(pipe, INVALID_HANDLE_VALUE, "{}", io::Error::last_os_error());
        let pipe = pipe as usize;
        let (release, released) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let pipe = pipe as HANDLE;
            unsafe { ConnectNamedPipe(pipe, null_mut()) };
            let _ = released.recv();
            unsafe { CloseHandle(pipe) };
        });
        release
    }

    #[test]
    fn a_service_that_accepts_and_never_replies_times_out() {
        let name = test_pipe_name();
        let release = silent_server(&name);
        let started = Instant::now();
        let error = request_on_with_timeout(&name, Request::Status, Duration::from_millis(300))
            .unwrap_err();
        let elapsed = started.elapsed();
        drop(release);
        assert!(
            format!("{error:#}").contains("did not reply within 0.3 s"),
            "{error:#}"
        );
        assert!(elapsed < Duration::from_secs(3), "took {elapsed:?}");
    }

    #[test]
    fn a_timed_request_still_gets_a_prompt_reply() {
        use crate::test_support::entry;
        use crate::windows::test_support::{start_test_server, stop_test_server};
        let (name, stop, server) = start_test_server(vec![entry("C:\\a\\report.txt")]);
        let Reply::Status(status) =
            request_on_with_timeout(&name, Request::Status, Duration::from_millis(2000)).unwrap()
        else {
            panic!("expected status");
        };
        assert_eq!(status.indexed_entries, 1);
        stop_test_server(&name, &stop, server);
    }
}
