use super::scanner::{ScanSignal, ScanTrigger};
use super::security::{client_is_administrator, security_descriptor};
use super::state::SharedState;
use super::{wide, Handle};
use crate::log;
use crate::protocol::{read_request, write_reply};
use crate::{Reply, Request};
use anyhow::{anyhow, Context, Result};
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

fn accept_client(pipe: &Handle) -> std::io::Result<bool> {
    if unsafe { ConnectNamedPipe(pipe.0, null_mut()) } != 0 {
        return Ok(true);
    }
    match unsafe { GetLastError() } {
        ERROR_PIPE_CONNECTED => Ok(true),
        ERROR_NO_DATA => Ok(false),
        code => Err(std::io::Error::from_raw_os_error(code as i32)),
    }
}

pub(super) fn pipe_server(
    shared: SharedState,
    scan_tx: ScanSignal,
    stop: Arc<AtomicBool>,
    pipe_name: String,
) -> Result<()> {
    let mut waiting = Some(create_pipe(&pipe_name, true)?);
    let mut failures = 0u32;
    while !stop.load(Ordering::SeqCst) {
        let pipe = match waiting.take() {
            Some(pipe) => pipe,
            None => match create_pipe(&pipe_name, false) {
                Ok(pipe) => pipe,
                Err(err) => {
                    listener_backoff(&mut failures, &err);
                    continue;
                }
            },
        };
        let accepted = accept_client(&pipe);
        if stop.load(Ordering::SeqCst) {
            break;
        }
        // The successor must exist before `pipe` is handed over or dropped.
        let next = create_pipe(&pipe_name, false);
        match accepted {
            Ok(true) => {
                let state = Arc::clone(&shared);
                let scan = scan_tx.clone();
                let spawned = thread::Builder::new()
                    .name("compass-pipe-client".into())
                    .spawn(move || {
                        let _ = serve_client(pipe, state, scan);
                    });
                match spawned {
                    Ok(_) => failures = 0,
                    Err(err) => listener_backoff(
                        &mut failures,
                        &anyhow!(err).context("spawn pipe client handler"),
                    ),
                }
            }
            Ok(false) => drop(pipe),
            Err(err) => {
                drop(pipe);
                listener_backoff(
                    &mut failures,
                    &anyhow!(err).context("connect named pipe client"),
                );
            }
        }
        match next {
            Ok(pipe) => waiting = Some(pipe),
            Err(err) => listener_backoff(&mut failures, &err),
        }
    }
    Ok(())
}

fn listener_backoff(failures: &mut u32, error: &anyhow::Error) {
    *failures = failures.saturating_add(1);
    log::warn(&format!(
        "pipe listener error (attempt {failures}): {error:#}"
    ));
    thread::sleep(Duration::from_millis(50u64 << (*failures).min(5)));
}

fn create_pipe(pipe_name: &str, first_instance: bool) -> Result<Handle> {
    let descriptor =
        security_descriptor("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;0x0012008b;;;AU)")
            .context("build named pipe ACL")?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.as_ptr(),
        bInheritHandle: 0,
    };
    let name = wide(pipe_name);
    let open_mode = if first_instance {
        PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE
    } else {
        PIPE_ACCESS_DUPLEX
    };
    let raw = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            64 * 1024,
            64 * 1024,
            0,
            &attributes,
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error()).context("create named pipe");
    }
    Ok(Handle(raw))
}

fn serve_client(pipe: Handle, shared: SharedState, scan_tx: ScanSignal) -> Result<()> {
    let raw = pipe.0;
    std::mem::forget(pipe);
    let mut stream = unsafe { std::fs::File::from_raw_handle(raw as RawHandle) };
    let request = match read_request(&mut stream)? {
        Ok(request) => request,
        Err(rejection) => return write_reply(&mut stream, &rejection),
    };
    let reply = match request {
        Request::Search(query) => {
            let state = shared
                .read()
                .map_err(|_| anyhow!("service state lock poisoned"))?;
            match state.query(&query) {
                Ok(response) => Reply::Search(response),
                Err(err) => Reply::Error(format!("search failed: {err:#}")),
            }
        }
        Request::Status => {
            let state = shared
                .read()
                .map_err(|_| anyhow!("service state lock poisoned"))?;
            Reply::Status(state.status())
        }
        Request::Rebuild => match client_is_administrator(pipe_handle_from_file(&stream)) {
            Ok(true) => {
                log::info("rebuild requested by an administrator");
                let _ = scan_tx.send(ScanTrigger::Full);
                Reply::Ack
            }
            Ok(false) => Reply::Error("administrator privileges are required".into()),
            Err(err) => Reply::Error(format!("unable to authorize rebuild: {err:#}")),
        },
    };
    write_reply(&mut stream, &reply)
}

fn pipe_handle_from_file(file: &std::fs::File) -> HANDLE {
    file.as_raw_handle() as HANDLE
}

#[cfg(test)]
mod tests;
