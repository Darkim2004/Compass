//! Named-pipe client: connecting to the host and exchanging one request.

use super::security::verify_server_owner;
use super::{wide, PIPE_NAME};
use crate::protocol::{read_reply_frames, MAX_MESSAGE};
use crate::{Reply, Request};
use anyhow::{bail, Context, Result};
use std::io::Write;
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{ERROR_PIPE_BUSY, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_WRITE_DATA, OPEN_EXISTING,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Pipes::WaitNamedPipeW;

/// How long a client waits for a free pipe instance.
const CLIENT_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) fn request(request: Request) -> Result<Reply> {
    let pipe_name = std::env::var("COMPASS_PIPE_NAME").unwrap_or_else(|_| PIPE_NAME.to_string());
    request_on(&pipe_name, request)
}

pub(super) fn request_on(pipe_name: &str, request: Request) -> Result<Reply> {
    let mut stream = open_pipe_client(pipe_name)?;
    // A foreground host (reached through a pipe-name override) runs as the
    // user, so its pipe is owned by that user rather than by SYSTEM.
    verify_server_owner(
        stream.as_raw_handle() as HANDLE,
        pipe_name != PIPE_NAME,
        pipe_name,
    )?;
    // Byte-mode pipes already use byte read mode. Changing handle state
    // would require extra attribute-write rights that search clients do not need.
    let payload = serde_json::to_vec(&request).context("serialize service request")?;
    if payload.len() > MAX_MESSAGE {
        bail!("request exceeds the service protocol limit");
    }
    stream
        .write_all(&(payload.len() as u32).to_le_bytes())
        .and_then(|_| stream.write_all(&payload))
        .context("write service request")?;
    read_reply_frames(&mut stream)
}

/// Open a client end of the pipe, waiting up to `CLIENT_BUSY_TIMEOUT`
/// while every instance is serving another client. The connection is at
/// identification level: the server may check who the caller is (for
/// rebuild authorization) but cannot act as the caller.
pub(super) fn open_pipe_client(pipe_name: &str) -> Result<std::fs::File> {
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
                FILE_ATTRIBUTE_NORMAL | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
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
