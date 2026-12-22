use super::client::connect_wakeup_pipe;
use super::server::pipe_server;
use crate::state::State;
use crate::test_support::{rename_with_retry, unique, TempDir};
use anyhow::Result;
use compass_core::Entry;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

pub(super) fn test_pipe_name() -> String {
    format!(r"\\.\pipe\{}", unique("Compass.Test"))
}

pub(super) fn start_test_server(
    entries: Vec<Entry>,
) -> (String, Arc<AtomicBool>, thread::JoinHandle<Result<()>>) {
    let name = test_pipe_name();
    let shared = Arc::new(RwLock::new(State::new(entries)));
    let (scan_tx, scan_rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let server = {
        let (stop, name) = (Arc::clone(&stop), name.clone());
        thread::spawn(move || {
            let _scan_rx = scan_rx;
            pipe_server(shared, scan_tx, stop, name)
        })
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while connect_wakeup_pipe(&name).is_err() {
        assert!(Instant::now() < deadline, "pipe never became available");
        thread::sleep(Duration::from_millis(10));
    }
    (name, stop, server)
}

pub(super) fn stop_test_server(
    name: &str,
    stop: &AtomicBool,
    server: thread::JoinHandle<Result<()>>,
) {
    stop.store(true, Ordering::SeqCst);
    let _ = connect_wakeup_pipe(name);
    server.join().unwrap().unwrap();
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
