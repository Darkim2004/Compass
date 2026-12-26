use super::client::{connect_wakeup_pipe, new_event, TimedPipe};
use super::security::{client_is_administrator, security_descriptor};
use super::{listener_name, wide, Handle};
use crate::exchange::Limit;
use crate::scanner::ScanSignal;
use crate::serving::{
    io_outcome, listener_backoff, serve_client, ListenerReports, Operation, CLIENT_PATIENCE,
};
use crate::state::SharedState;
use anyhow::{Context, Result};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    GetLastError, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};

fn accept_client(pipe: &Handle) -> std::io::Result<bool> {
    let event = new_event()?;
    // SAFETY: an all-zero OVERLAPPED is its documented initial state.
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    overlapped.hEvent = event.as_raw_handle() as HANDLE;
    // SAFETY: `overlapped` and its event outlive the operation: a pending one is waited for below.
    if unsafe { ConnectNamedPipe(pipe.0, &mut overlapped) } != 0 {
        return Ok(true);
    }
    let mut error = unsafe { GetLastError() };
    if error == ERROR_IO_PENDING {
        let mut transferred = 0;
        if unsafe { GetOverlappedResult(pipe.0, &overlapped, &mut transferred, 1) } != 0 {
            return Ok(true);
        }
        error = unsafe { GetLastError() };
    }
    match error {
        ERROR_PIPE_CONNECTED => Ok(true),
        ERROR_NO_DATA => Ok(false),
        code => Err(std::io::Error::from_raw_os_error(code as i32)),
    }
}

pub(crate) struct Listener {
    pipe_name: String,
    first: Mutex<Option<Handle>>,
}

impl Listener {
    pub(crate) fn open(foreground: bool) -> Result<Self> {
        Self::claim(listener_name(foreground))
    }

    pub(super) fn claim(pipe_name: String) -> Result<Self> {
        let first = create_pipe(&pipe_name, true)?;
        Ok(Self {
            pipe_name,
            first: Mutex::new(Some(first)),
        })
    }

    pub(crate) fn serve(
        &self,
        shared: SharedState,
        scan_tx: ScanSignal,
        stop: &AtomicBool,
    ) -> Result<()> {
        let first = self.first.lock().ok().and_then(|mut first| first.take());
        pipe_server(shared, scan_tx, stop, &self.pipe_name, first)
    }

    pub(crate) fn wake(&self) {
        let _ = connect_wakeup_pipe(&self.pipe_name);
    }
}

fn pipe_server(
    shared: SharedState,
    scan_tx: ScanSignal,
    stop: &AtomicBool,
    pipe_name: &str,
    mut waiting: Option<Handle>,
) -> Result<()> {
    let mut failures = 0u32;
    let mut reports = ListenerReports::new();
    while !stop.load(Ordering::SeqCst) {
        let pipe = match waiting.take() {
            Some(pipe) => pipe,
            None => {
                let created = create_pipe(pipe_name, false);
                reports.report(Operation::CreateInstance, anyhow_outcome(&created));
                match created {
                    Ok(pipe) => pipe,
                    Err(_) => {
                        listener_backoff(&mut failures);
                        continue;
                    }
                }
            }
        };
        let accepted = accept_client(&pipe);
        if stop.load(Ordering::SeqCst) {
            break;
        }
        reports.report(
            Operation::AcceptClient,
            io_outcome(&accepted, "connect named pipe client"),
        );
        // The successor must exist before `pipe` is handed over or dropped.
        let next = create_pipe(pipe_name, false);
        reports.report(Operation::CreateSuccessor, anyhow_outcome(&next));
        match accepted {
            Ok(true) => {
                let state = Arc::clone(&shared);
                let scan = scan_tx.clone();
                let spawned = thread::Builder::new()
                    .name("compass-pipe-client".into())
                    .spawn(move || {
                        let _ = answer(pipe, state, scan, CLIENT_PATIENCE);
                    });
                reports.report(
                    Operation::StartHandler,
                    io_outcome(&spawned, "spawn pipe client handler"),
                );
                match spawned {
                    Ok(_) => failures = 0,
                    Err(_) => listener_backoff(&mut failures),
                }
            }
            Ok(false) => drop(pipe),
            Err(_) => {
                drop(pipe);
                listener_backoff(&mut failures);
            }
        }
        match next {
            Ok(pipe) => waiting = Some(pipe),
            Err(_) => listener_backoff(&mut failures),
        }
    }
    Ok(())
}

fn anyhow_outcome<T>(result: &Result<T>) -> Result<(), String> {
    match result {
        Ok(_) => Ok(()),
        Err(err) => Err(format!("{err:#}")),
    }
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
    let mut open_mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
    if first_instance {
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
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

fn answer(
    pipe: Handle,
    shared: SharedState,
    scan_tx: ScanSignal,
    patience: Duration,
) -> Result<()> {
    let mut stream = TimedPipe::new(owned(pipe), Limit::total(patience))?;
    stream.send = Limit::Idle(patience);
    serve_client(stream, shared, scan_tx, None, |stream| {
        client_is_administrator(stream.handle())
    })
}

fn owned(pipe: Handle) -> OwnedHandle {
    let raw = pipe.0;
    std::mem::forget(pipe);
    // SAFETY: `raw` is an open pipe handle whose former owner was just forgotten.
    unsafe { OwnedHandle::from_raw_handle(raw as RawHandle) }
}

#[cfg(test)]
mod tests;
