use crate::exchange::{Limit, DEFAULT_REPLY_TIMEOUT};
use crate::platform::{test_support::TestAddress, Listener};
use crate::state::State;
use crate::{Reply, Request};
use anyhow::Result;
use compass_core::Entry;
use std::alloc::{GlobalAlloc, Layout, System};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{atomic::AtomicBool, mpsc, Arc, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct CountingAllocator;

static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static LIVE_BLOCKS: AtomicUsize = AtomicUsize::new(0);
static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);

fn grew(by: usize) {
    let live = LIVE_BYTES.fetch_add(by, Ordering::Relaxed) + by;
    PEAK_BYTES.fetch_max(live, Ordering::Relaxed);
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            grew(layout.size());
            LIVE_BLOCKS.fetch_add(1, Ordering::Relaxed);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) };
        LIVE_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
        LIVE_BLOCKS.fetch_sub(1, Ordering::Relaxed);
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let moved = unsafe { System.realloc(pointer, layout, new_size) };
        if !moved.is_null() {
            grew(new_size);
            LIVE_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

pub(crate) fn name_that_is_not_unicode() -> OsString {
    #[cfg(windows)]
    {
        std::os::windows::ffi::OsStringExt::from_wide(&[0x61, 0xD800, 0x62])
    }
    #[cfg(not(windows))]
    {
        std::os::unix::ffi::OsStringExt::from_vec(b"a\xE9b".to_vec())
    }
}

pub(crate) fn live_heap() -> (usize, usize) {
    (
        LIVE_BYTES.load(Ordering::Relaxed),
        LIVE_BLOCKS.load(Ordering::Relaxed),
    )
}

pub(crate) fn peak_heap() -> usize {
    PEAK_BYTES.load(Ordering::Relaxed)
}

pub(crate) fn reset_peak_heap() {
    PEAK_BYTES.store(LIVE_BYTES.load(Ordering::Relaxed), Ordering::Relaxed);
}

pub(crate) fn entry(path: &str) -> Entry {
    Entry {
        path: path.into(),
        name: "report.txt".into(),
        size: Some(12),
        created: None,
        modified: None,
        is_dir: false,
        attributes: 0,
        access: Default::default(),
        inode: 0,
        linked: false,
    }
}

pub(crate) fn unique(prefix: &str) -> String {
    static MADE: AtomicUsize = AtomicUsize::new(0);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    // Two tests can ask at the same instant.
    let made = MADE.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{}-{nonce}-{made}", std::process::id())
}

pub(crate) struct TempDir(pub(crate) PathBuf);

impl TempDir {
    pub(crate) fn new() -> Self {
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

pub(crate) struct TestServer {
    pub(crate) address: TestAddress,
    listener: Arc<Listener>,
    stop: Arc<AtomicBool>,
    thread: JoinHandle<Result<()>>,
}

impl TestServer {
    pub(crate) fn start(entries: Vec<Entry>) -> Self {
        let address = TestAddress::new();
        let listener = address.listener();
        Self::serving(address, listener, entries)
    }

    pub(crate) fn serving(address: TestAddress, listener: Listener, entries: Vec<Entry>) -> Self {
        let listener = Arc::new(listener);
        let shared = Arc::new(RwLock::new(State::new(entries)));
        let (scan_tx, scan_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (listener, stop) = (Arc::clone(&listener), Arc::clone(&stop));
            std::thread::spawn(move || {
                let _scan_rx = scan_rx;
                listener.serve(shared, scan_tx, &stop)
            })
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while address.touch().is_err() {
            assert!(Instant::now() < deadline, "the server never answered");
            std::thread::sleep(Duration::from_millis(10));
        }
        Self {
            address,
            listener,
            stop,
            thread,
        }
    }

    pub(crate) fn request(&self, request: Request) -> Result<Reply> {
        self.address
            .exchange(request, Limit::Idle(DEFAULT_REPLY_TIMEOUT))
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.thread.is_finished()
    }

    pub(crate) fn stop(self) {
        self.stop.store(true, Ordering::SeqCst);
        self.listener.wake();
        self.thread.join().unwrap().unwrap();
    }
}

pub(crate) fn rename_with_retry(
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
                std::thread::sleep(remaining.min(Duration::from_millis(20)));
            }
            result => return result,
        }
    }
}

#[cfg(windows)]
pub(crate) fn directory_link(link: &Path, target: &Path) {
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

#[cfg(not(windows))]
pub(crate) fn directory_link(link: &Path, target: &Path) {
    std::os::unix::fs::symlink(target, link).expect("create a test link");
}
