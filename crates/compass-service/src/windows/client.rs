use super::security::verify_server_owner;
use super::{pipe_name_from_env, wide, PIPE_NAME};
use crate::exchange::{
    converse, not_replying, timed_out, Limit, CONNECT_PATIENCE, DEFAULT_REPLY_TIMEOUT,
};
use crate::protocol::Refused;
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

pub(super) fn exchange(pipe_name: &str, request: Request, limit: Limit) -> Result<Reply> {
    let busy_until = match limit {
        Limit::Idle(_) => Instant::now() + CONNECT_PATIENCE,
        Limit::Total { at, .. } => at.min(Instant::now() + CONNECT_PATIENCE),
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
    converse(&mut stream, &request, limit)
}

pub(super) fn open_pipe_client(pipe_name: &str) -> Result<std::fs::File> {
    open_pipe(pipe_name, 0, Instant::now() + CONNECT_PATIENCE)
}

pub(super) fn open_pipe(pipe_name: &str, flags: u32, deadline: Instant) -> Result<std::fs::File> {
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

pub(crate) fn connect_wakeup_pipe(pipe_name: &str) -> Result<()> {
    open_pipe_client(pipe_name).map(drop)
}

pub(crate) struct TimedPipe {
    pipe: OwnedHandle,
    event: OwnedHandle,
    pub(super) receive: Limit,
    pub(super) send: Limit,
}

impl TimedPipe {
    pub(super) fn new(pipe: OwnedHandle, limit: Limit) -> io::Result<Self> {
        Ok(Self {
            pipe,
            event: new_event()?,
            receive: limit,
            send: limit,
        })
    }

    pub(super) fn handle(&self) -> HANDLE {
        self.pipe.as_raw_handle() as HANDLE
    }

    fn transfer(&mut self, buffer: *mut u8, length: usize, read: bool) -> io::Result<usize> {
        let limit = if read { self.receive } else { self.send };
        if limit.expired() {
            return Err(timed_out());
        }
        let pipe = self.handle();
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
            GetOverlappedResultEx(pipe, &overlapped, &mut transferred, wait_ms(limit), 0)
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

pub(super) fn new_event() -> io::Result<OwnedHandle> {
    let event = unsafe { CreateEventW(null(), 1, 0, null()) };
    if event.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `event` was just created and has no other owner.
    Ok(unsafe { OwnedHandle::from_raw_handle(event as RawHandle) })
}

fn wait_ms(limit: Limit) -> u32 {
    // INFINITE is u32::MAX; stay below it.
    u32::try_from(limit.remaining().as_millis()).unwrap_or(u32::MAX - 1)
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
