//! Named-pipe client: connecting to the host and exchanging one request.
//!
//! Every read and write of a request has a deadline. Waiting for a free
//! instance was always bounded, but a service that accepted a connection
//! and then stopped replying used to hold the client in a blocking read for
//! ever: the CLI hung, and a launcher sending one request at a time stopped
//! searching altogether. The pipe is opened for overlapped I/O so a read or
//! write that runs out of time is cancelled. `request` (the CLI) limits how
//! long each operation may stall; `request_with_timeout` (the launcher) sets
//! one total deadline that the wait for a free instance and every operation
//! share (`Limit`).

use super::security::verify_server_owner;
use super::{pipe_name_from_env, wide, PIPE_NAME};
use crate::protocol::{read_reply_frames, write_request, NoReply, Refused};
use crate::{Reply, Request};
use anyhow::{Context, Result};
use std::io::{self, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_BROKEN_PIPE, ERROR_IO_INCOMPLETE, ERROR_IO_PENDING,
    ERROR_OPERATION_ABORTED, ERROR_PIPE_BUSY, HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT,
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

/// How long a request may take.
#[derive(Clone, Copy, Debug)]
enum Limit {
    /// Each read and write may make no progress for this long; the request
    /// as a whole is not bounded (`request`, the CLI: a large listing may
    /// take a while, and nobody is typing).
    Idle(Duration),
    /// The whole request, from waiting for a free instance to the last
    /// reply frame, ends by this time (`request_with_timeout`, the
    /// launcher: an old request must not hold the newest back for long).
    Total { at: Instant, after: Duration },
}

impl Limit {
    fn total(after: Duration) -> Self {
        Limit::Total {
            at: Instant::now() + after,
            after,
        }
    }

    /// How long the next wait may last, in milliseconds.
    fn wait_ms(self) -> u32 {
        let wait = match self {
            Limit::Idle(idle) => idle,
            Limit::Total { at, .. } => at.saturating_duration_since(Instant::now()),
        };
        // INFINITE is u32::MAX; stay below it.
        u32::try_from(wait.as_millis()).unwrap_or(u32::MAX - 1)
    }

    /// The time named in a timeout error.
    fn named(self) -> Duration {
        match self {
            Limit::Idle(idle) => idle,
            Limit::Total { after, .. } => after,
        }
    }

    fn expired(self) -> bool {
        matches!(self, Limit::Total { at, .. } if Instant::now() >= at)
    }
}

pub(crate) fn request(request: Request) -> Result<Reply> {
    request_on(&pipe_name_from_env(), request)
}

pub(crate) fn request_with_timeout(request: Request, timeout: Duration) -> Result<Reply> {
    request_on_with_timeout(&pipe_name_from_env(), request, timeout)
}

pub(super) fn request_on(pipe_name: &str, request: Request) -> Result<Reply> {
    exchange(pipe_name, request, Limit::Idle(DEFAULT_REPLY_TIMEOUT))
}

/// `request_on` with one total deadline for the whole request.
pub(super) fn request_on_with_timeout(
    pipe_name: &str,
    request: Request,
    timeout: Duration,
) -> Result<Reply> {
    exchange(pipe_name, request, Limit::total(timeout))
}

fn exchange(pipe_name: &str, request: Request, limit: Limit) -> Result<Reply> {
    let busy_until = match limit {
        Limit::Idle(_) => Instant::now() + CLIENT_BUSY_TIMEOUT,
        Limit::Total { at, .. } => at.min(Instant::now() + CLIENT_BUSY_TIMEOUT),
    };
    let file = match open_pipe(pipe_name, FILE_FLAG_OVERLAPPED, busy_until) {
        // Every instance stayed busy until the deadline.
        Err(error) if limit.expired() => return Err(not_replying(error, limit, true)),
        opened => opened?,
    };
    // A foreground host (reached through a pipe-name override) runs as the
    // user, so its pipe is owned by that user rather than by SYSTEM.
    verify_server_owner(
        file.as_raw_handle() as HANDLE,
        pipe_name != PIPE_NAME,
        pipe_name,
    )
    .context(Refused)?;
    // Byte-mode pipes already use byte read mode. Changing handle state
    // would require extra attribute-write rights that search clients do not need.
    let mut stream = TimedPipe::new(file.into(), limit)?;
    write_request(&mut stream, &request).map_err(|error| not_replying(error, limit, false))?;
    let reply =
        read_reply_frames(&mut stream).map_err(|error| not_replying(error, limit, false))?;
    // Its last frame may have been read without waiting, already buffered,
    // after the deadline: a total deadline is a promise to the caller.
    if limit.expired() {
        return Err(not_replying(
            anyhow::anyhow!("the reply was complete only after the deadline"),
            limit,
            true,
        ));
    }
    Ok(reply)
}

/// Name a timed-out exchange plainly (`timed_out` when the caller already
/// knows it did); other errors pass through.
fn not_replying(error: anyhow::Error, limit: Limit, timed_out: bool) -> anyhow::Error {
    let timed_out = timed_out
        || error.chain().any(|cause| {
            cause
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::TimedOut)
        });
    if timed_out {
        error.context(NoReply(limit.named()))
    } else {
        error
    }
}

/// Open a client end of the pipe, waiting up to `CLIENT_BUSY_TIMEOUT`
/// while every instance is serving another client. The connection is at
/// identification level: the server may check who the caller is (for
/// rebuild authorization) but cannot act as the caller.
pub(super) fn open_pipe_client(pipe_name: &str) -> Result<std::fs::File> {
    open_pipe(pipe_name, 0, Instant::now() + CLIENT_BUSY_TIMEOUT)
}

/// Open the pipe, waiting while every instance is busy until `deadline`.
fn open_pipe(pipe_name: &str, flags: u32, deadline: Instant) -> Result<std::fs::File> {
    let name = wide(pipe_name);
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
/// fails with `TimedOut` once `limit` runs out: after an idle wait, or at
/// the request's total deadline.
struct TimedPipe {
    pipe: OwnedHandle,
    /// Signalled when an operation completes (manual reset; each
    /// operation resets it as it starts).
    event: OwnedHandle,
    limit: Limit,
}

impl TimedPipe {
    fn new(pipe: OwnedHandle, limit: Limit) -> io::Result<Self> {
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            pipe,
            event: unsafe { OwnedHandle::from_raw_handle(event as RawHandle) },
            limit,
        })
    }

    /// One overlapped read (`buffer` is filled) or write (`buffer` is sent).
    fn transfer(&mut self, buffer: *mut u8, length: usize, read: bool) -> io::Result<usize> {
        // Past a total deadline nothing more is started: with no time left
        // the wait below is zero, but data already buffered would still be
        // read at once, and a request could run on past its budget.
        if self.limit.expired() {
            return Err(timed_out());
        }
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
            GetOverlappedResultEx(pipe, &overlapped, &mut transferred, self.limit.wait_ms(), 0)
        };
        if done != 0 {
            return Ok(transferred as usize);
        }
        let error = unsafe { GetLastError() };
        // With no time left (a total deadline reached) the wait is zero, and
        // an unfinished operation reports ERROR_IO_INCOMPLETE instead.
        if error != WAIT_TIMEOUT && error != ERROR_IO_INCOMPLETE {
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
            ERROR_OPERATION_ABORTED => Err(timed_out()),
            error => finished_with(error, read),
        }
    }
}

/// The error of an operation that ran out of time.
fn timed_out() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "no progress on the service pipe in time",
    )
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
        assert_eq!(
            crate::unreachable(&error),
            Some(crate::Unreachable::NotResponding)
        );
        assert!(elapsed < Duration::from_secs(3), "took {elapsed:?}");
    }

    #[test]
    fn the_idle_limit_also_ends_a_request_to_a_silent_service() {
        let name = test_pipe_name();
        let release = silent_server(&name);
        let error = exchange(
            &name,
            Request::Status,
            Limit::Idle(Duration::from_millis(300)),
        )
        .unwrap_err();
        drop(release);
        assert!(
            format!("{error:#}").contains("did not reply within 0.3 s"),
            "{error:#}"
        );
        assert_eq!(
            crate::unreachable(&error),
            Some(crate::Unreachable::NotResponding)
        );
    }

    #[test]
    fn a_total_deadline_includes_the_wait_for_a_free_instance() {
        // The only instance is held by another client, so every attempt
        // finds the pipe busy; without a total deadline this waits 5 s.
        let name = test_pipe_name();
        let release = silent_server(&name);
        let holder = open_pipe_client(&name).unwrap();
        let started = Instant::now();
        let error = request_on_with_timeout(&name, Request::Status, Duration::from_millis(300))
            .unwrap_err();
        let elapsed = started.elapsed();
        drop(holder);
        drop(release);
        assert!(
            format!("{error:#}").contains("did not reply within 0.3 s"),
            "{error:#}"
        );
        assert_eq!(
            crate::unreachable(&error),
            Some(crate::Unreachable::NotResponding)
        );
        assert!(elapsed < Duration::from_secs(2), "took {elapsed:?}");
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

    /// A total limit whose deadline has passed.
    fn expired() -> Limit {
        Limit::Total {
            at: Instant::now() - Duration::from_millis(1),
            after: Duration::from_millis(300),
        }
    }

    #[test]
    fn past_the_deadline_nothing_is_read_or_written_even_when_it_could_be() {
        use crate::test_support::entry;
        use crate::windows::test_support::{start_test_server, stop_test_server};
        let (name, stop, server) = start_test_server(vec![entry("C:\\a\\report.txt")]);
        let open = || {
            let deadline = Instant::now() + Duration::from_secs(2);
            TimedPipe::new(
                open_pipe(&name, FILE_FLAG_OVERLAPPED, deadline)
                    .unwrap()
                    .into(),
                Limit::total(Duration::from_secs(2)),
            )
            .unwrap()
        };

        // A write the pipe would accept at once.
        let mut stream = open();
        stream.limit = expired();
        let error = write_request(&mut stream, &Request::Status).unwrap_err();
        assert!(format!("{error:#}").contains("in time"), "{error:#}");
        drop(stream);

        // A reply already waiting in the pipe.
        let mut stream = open();
        write_request(&mut stream, &Request::Status).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        stream.limit = expired();
        let error = read_reply_frames(&mut stream).unwrap_err();
        assert!(format!("{error:#}").contains("in time"), "{error:#}");
        drop(stream);

        stop_test_server(&name, &stop, server);
    }
}
