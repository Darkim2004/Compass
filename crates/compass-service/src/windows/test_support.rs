use super::client::{self, connect_wakeup_pipe, open_pipe, TimedPipe};
use super::server::Listener;
use super::wide;
use crate::exchange::Limit;
use crate::test_support::{rename_with_retry, unique, TempDir};
use crate::{Reply, Request};
use anyhow::Result;
use std::fs::File;
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::ptr::{null, null_mut};
use std::thread;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};

#[derive(Clone)]
pub(crate) struct TestAddress(String);

impl TestAddress {
    pub(crate) fn new() -> Self {
        Self(format!(r"\\.\pipe\{}", unique("Compass.Test")))
    }

    pub(crate) fn name(&self) -> &str {
        &self.0
    }

    pub(crate) fn listener(&self) -> Listener {
        Listener::claim(self.0.clone()).unwrap()
    }

    pub(crate) fn touch(&self) -> Result<()> {
        connect_wakeup_pipe(&self.0)
    }

    pub(crate) fn exchange(&self, request: Request, limit: Limit) -> Result<Reply> {
        client::exchange(&self.0, request, limit)
    }

    pub(crate) fn connect(&self, limit: Limit) -> TimedPipe {
        let deadline = Instant::now() + Duration::from_secs(2);
        let pipe = open_pipe(&self.0, FILE_FLAG_OVERLAPPED, deadline).unwrap();
        TimedPipe::new(pipe.into(), limit).unwrap()
    }

    pub(crate) fn serve_one(&self, handle: impl FnOnce(File) + Send + 'static) {
        let name = wide(&self.0);
        // SAFETY: `name` is null-terminated and outlives the call, and no attributes are passed.
        let pipe = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                65536,
                65536,
                0,
                null(),
            )
        };
        let error = std::io::Error::last_os_error();
        assert_ne!(pipe, INVALID_HANDLE_VALUE, "{error}");
        // SAFETY: `pipe` was just created and has no other owner.
        let pipe = unsafe { File::from_raw_handle(pipe as RawHandle) };
        thread::spawn(move || {
            // SAFETY: `pipe` is open, and without an OVERLAPPED the call ends before it returns.
            unsafe { ConnectNamedPipe(pipe.as_raw_handle() as HANDLE, null_mut()) };
            handle(pipe);
        });
    }
}

pub(crate) fn limit_to(stream: &mut TimedPipe, limit: Limit) {
    (stream.receive, stream.send) = (limit, limit);
}

#[test]
fn rename_retries_until_a_child_file_is_closed() {
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

    let temp = TempDir::new();
    let from = temp.0.join("from");
    let parent = temp.0.join("other");
    let to = parent.join("moved");
    std::fs::create_dir(&from).unwrap();
    std::fs::create_dir(&parent).unwrap();
    let child = from.join("a.txt");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&child)
        .unwrap();
    file.write_all(b"a").unwrap();
    assert_eq!(
        std::fs::rename(&from, &to).unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );

    let release = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        drop(file);
    });
    let result = rename_with_retry(&from, &to);
    release.join().unwrap();
    result.unwrap();
    assert!(!from.exists());
    assert_eq!(std::fs::read_to_string(to.join("a.txt")).unwrap(), "a");
}
