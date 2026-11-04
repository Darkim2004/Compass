//! Named-pipe listener and per-client request handling.

use super::scanner::{ScanSignal, ScanTrigger};
use super::security::client_is_administrator;
use super::state::SharedState;
use super::{wide, Handle};
use crate::log;
use crate::protocol::{write_reply, MAX_MESSAGE};
use crate::{Reply, Request};
use anyhow::{anyhow, Context, Result};
use std::io::Read;
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    GetLastError, LocalFree, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

/// Wait for a client on `pipe`. `Ok(false)` means a client connected and
/// closed before the wait began (ERROR_NO_DATA): the instance is unusable
/// but the listener is healthy.
pub(super) fn accept_client(pipe: &Handle) -> std::io::Result<bool> {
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
    let mut first_instance = true;
    let mut failures = 0u32;
    while !stop.load(Ordering::SeqCst) {
        let pipe = match create_pipe(&pipe_name, first_instance) {
            Ok(pipe) => pipe,
            // The first instance fails when another process owns the name;
            // refusing to continue is the squatting protection.
            Err(err) if first_instance => return Err(err),
            Err(err) => {
                listener_backoff(&mut failures, &err);
                continue;
            }
        };
        first_instance = false;
        match accept_client(&pipe) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(err) => {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                listener_backoff(
                    &mut failures,
                    &anyhow!(err).context("connect named pipe client"),
                );
                continue;
            }
        }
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
    Ok(())
}

/// Transient listener failures must not stop IPC for the life of the
/// process; back off (up to about 1.6 s) and keep serving.
fn listener_backoff(failures: &mut u32, error: &anyhow::Error) {
    *failures = failures.saturating_add(1);
    log::warn(&format!(
        "pipe listener error (attempt {failures}): {error:#}"
    ));
    thread::sleep(Duration::from_millis(50u64 << (*failures).min(5)));
}

pub(super) fn create_pipe(pipe_name: &str, first_instance: bool) -> Result<Handle> {
    // Authenticated Users can query; client-token authorization below
    // limits rebuild to elevated Administrators. Remote clients are also
    // rejected by PIPE_REJECT_REMOTE_CLIENTS.
    let mut descriptor = null_mut();
    // Local authenticated users can read and write the pipe data only.
    // Rebuild authorization is checked separately against the caller token.
    // Foreground hosts must be able to create subsequent pipe instances
    // as the object owner; clients receive data access without instance creation.
    let sddl = wide("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;0x0012008b;;;AU)");
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error()).context("build named pipe ACL");
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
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
    unsafe { LocalFree(descriptor as _) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error()).context("create named pipe");
    }
    Ok(Handle(raw))
}

fn serve_client(pipe: Handle, shared: SharedState, scan_tx: ScanSignal) -> Result<()> {
    let raw = pipe.0;
    std::mem::forget(pipe);
    let mut stream = unsafe { std::fs::File::from_raw_handle(raw as RawHandle) };
    let mut size = [0u8; 4];
    stream.read_exact(&mut size).context("read request size")?;
    let size = u32::from_le_bytes(size) as usize;
    if size > MAX_MESSAGE {
        return write_reply(
            &mut stream,
            &Reply::Error("request exceeds protocol limit".into()),
        );
    }
    let mut body = vec![0; size];
    stream.read_exact(&mut body).context("read request")?;
    let request: Request = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(err) => {
            return write_reply(
                &mut stream,
                &Reply::Error(format!("invalid request: {err}")),
            )
        }
    };
    let reply = match request {
        Request::Search(query) => {
            let state = shared
                .read()
                .map_err(|_| anyhow!("service state lock poisoned"))?;
            match state.search.search(&query) {
                Ok(entries) => Reply::Search(compass_core::Response {
                    entries,
                    complete: state.complete(),
                    warnings: state.warnings(),
                }),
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

// File::as_raw_handle is exposed through this helper to keep ownership in
// the File while Windows APIs use the underlying named pipe handle.
fn pipe_handle_from_file(file: &std::fs::File) -> HANDLE {
    file.as_raw_handle() as HANDLE
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::entry;
    use crate::windows::client::{connect_wakeup_pipe, request_on};
    use crate::windows::test_support::{start_test_server, stop_test_server, test_pipe_name};

    #[test]
    fn accept_reports_a_client_that_left_before_the_wait() {
        let name = test_pipe_name();
        let pipe = create_pipe(&name, true).unwrap();
        connect_wakeup_pipe(&name).unwrap(); // connects, then closes immediately
        assert!(!accept_client(&pipe).unwrap());
    }

    #[test]
    fn listener_keeps_serving_after_clients_disconnect_early() {
        let (name, stop, server) = start_test_server(vec![entry("C:\\a\\report.txt")]);
        for _ in 0..50 {
            let _ = connect_wakeup_pipe(&name);
        }
        let Reply::Status(status) = request_on(&name, Request::Status).unwrap() else {
            panic!("expected status");
        };
        assert_eq!(status.indexed_entries, 1);
        assert!(
            !server.is_finished(),
            "listener exited after early disconnects"
        );
        stop_test_server(&name, &stop, server);
    }

    #[test]
    fn concurrent_clients_wait_for_a_free_instance_instead_of_failing() {
        let (name, stop, server) = start_test_server(vec![entry("C:\\a\\report.txt")]);
        let clients: Vec<_> = (0..16)
            .map(|_| {
                let name = name.clone();
                thread::spawn(move || request_on(&name, Request::Status).map(|_| ()))
            })
            .collect();
        for client in clients {
            client.join().unwrap().unwrap();
        }
        stop_test_server(&name, &stop, server);
    }

    #[test]
    fn rebuild_authorization_works_with_an_identification_level_client() {
        let (name, stop, server) = start_test_server(Vec::new());
        match request_on(&name, Request::Rebuild).unwrap() {
            Reply::Ack => {}
            Reply::Error(message) => assert_eq!(message, "administrator privileges are required"),
            other => panic!("unexpected reply {other:?}"),
        }
        stop_test_server(&name, &stop, server);
    }
}
