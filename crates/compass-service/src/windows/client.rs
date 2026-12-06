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

const CLIENT_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) const DEFAULT_REPLY_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug)]
enum Limit {
    Idle(Duration),
    Total { at: Instant, after: Duration },
}

impl Limit {
    fn total(after: Duration) -> Self {
        Limit::Total {
            at: Instant::now() + after,
            after,
        }
    }

    fn wait_ms(self) -> u32 {
        let wait = match self {
            Limit::Idle(idle) => idle,
            Limit::Total { at, .. } => at.saturating_duration_since(Instant::now()),
        };
        // INFINITE is u32::MAX; stay below it.
        u32::try_from(wait.as_millis()).unwrap_or(u32::MAX - 1)
    }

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
        Err(error) if limit.expired() => return Err(not_replying(error, limit, true)),
        opened => opened?,
    };
    verify_server_owner(
        file.as_raw_handle() as HANDLE,
        pipe_name != PIPE_NAME,
        pipe_name,
    )
    .context(Refused)?;
    let mut stream = TimedPipe::new(file.into(), limit)?;
    write_request(&mut stream, &request).map_err(|error| not_replying(error, limit, false))?;
    let reply =
        read_reply_frames(&mut stream).map_err(|error| not_replying(error, limit, false))?;
    if limit.expired() {
        return Err(not_replying(
            anyhow::anyhow!("the reply was complete only after the deadline"),
            limit,
            true,
        ));
    }
    Ok(reply)
}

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

pub(super) fn open_pipe_client(pipe_name: &str) -> Result<std::fs::File> {
    open_pipe(pipe_name, 0, Instant::now() + CLIENT_BUSY_TIMEOUT)
}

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

pub(super) fn connect_wakeup_pipe(pipe_name: &str) -> Result<()> {
    open_pipe_client(pipe_name).map(drop)
}

struct TimedPipe {
    pipe: OwnedHandle,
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

    fn transfer(&mut self, buffer: *mut u8, length: usize, read: bool) -> io::Result<usize> {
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
        if error != WAIT_TIMEOUT && error != ERROR_IO_INCOMPLETE {
            return finished_with(error, read);
        }
        // Wait for the cancellation: the buffer and OVERLAPPED must outlive the operation.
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

fn timed_out() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "no progress on the service pipe in time",
    )
}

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
        self.transfer(buffer.as_ptr().cast_mut(), buffer.len(), false)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
