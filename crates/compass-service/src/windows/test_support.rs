//! Fixtures shared by the Windows host tests.

use super::client::connect_wakeup_pipe;
use super::server::pipe_server;
use super::state::State;
use anyhow::Result;
use compass_core::Entry;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
fn unique(prefix: &str) -> String {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}-{}-{nonce}", std::process::id())
}

pub(super) struct TempDir(pub(super) PathBuf);

impl TempDir {
    pub(super) fn new() -> Self {
        let path = std::env::temp_dir().join(unique("compass-service-test"));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) fn test_pipe_name() -> String {
    format!(r"\\.\pipe\{}", unique("Compass.Test"))
}

/// Run a pipe server on a fresh name; returns the name, stop flag and thread.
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
