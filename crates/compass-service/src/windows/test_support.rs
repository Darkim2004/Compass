//! Fixtures shared by the Windows host tests.

use super::client::connect_wakeup_pipe;
use super::server::pipe_server;
use super::state::State;
use anyhow::Result;
use compass_core::Entry;
use std::path::{Path, PathBuf};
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

/// A scanner outside the test (for example, antivirus) can briefly keep a
/// child file open and prevent a directory move on Windows. Retry only
/// access-denied errors; a persistent failure still returns the OS error.
pub(super) fn rename_with_retry(
    from: impl AsRef<Path>,
    to: impl AsRef<Path>,
) -> std::io::Result<()> {
    let (from, to) = (from.as_ref(), to.as_ref());
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match std::fs::rename(from, to) {
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(error);
                }
                thread::sleep(remaining.min(Duration::from_millis(20)));
            }
            result => return result,
        }
    }
}

/// Make `link` a junction to `target` (`mklink /J`, which needs no
/// elevation). `target` may be `link` itself, a junction loop.
pub(super) fn junction(link: &Path, target: &Path) {
    let output = std::process::Command::new("cmd.exe")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .expect("run mklink to create a test junction");
    assert!(
        output.status.success(),
        "could not create test junction: {}",
        String::from_utf8_lossy(&output.stderr)
    );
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
