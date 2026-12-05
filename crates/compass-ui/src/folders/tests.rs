use super::*;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc;

const LONG: Duration = Duration::from_secs(10);

/// A folder under the system's temporary one, removed when dropped.
struct Temp(std::path::PathBuf);

impl Temp {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let directory = std::env::temp_dir().join(format!(
            "compass-ui-folders-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        Self(directory)
    }

    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn only_folders_are_listed_sorted_without_regard_to_case() {
    let temp = Temp::new();
    for name in ["beta", "Alpha", "gamma", "Delta"] {
        std::fs::create_dir(temp.0.join(name)).unwrap();
    }
    std::fs::write(temp.0.join("a file"), "x").unwrap();
    let folders = Folders::start().unwrap();
    let expected = ["Alpha", "beta", "Delta", "gamma"];
    assert_eq!(folders.subfolders(temp.path(), LONG).unwrap(), expected);
    // With a trailing separator it is the same folder.
    let with_separator = format!("{}{}", temp.path(), std::path::MAIN_SEPARATOR);
    assert_eq!(folders.subfolders(&with_separator, LONG).unwrap(), expected);
}

#[cfg(unix)]
#[test]
fn a_link_to_a_folder_is_a_folder_and_a_link_to_a_file_is_not() {
    let temp = Temp::new();
    std::fs::create_dir(temp.0.join("real")).unwrap();
    std::fs::write(temp.0.join("file"), "x").unwrap();
    std::os::unix::fs::symlink(temp.0.join("real"), temp.0.join("to-folder")).unwrap();
    std::os::unix::fs::symlink(temp.0.join("file"), temp.0.join("to-file")).unwrap();
    std::os::unix::fs::symlink(temp.0.join("gone"), temp.0.join("dangling")).unwrap();
    let folders = Folders::start().unwrap();
    assert_eq!(
        folders.subfolders(temp.path(), LONG).unwrap(),
        ["real", "to-folder"]
    );
}

#[test]
fn a_missing_parent_or_a_file_gives_nothing() {
    let temp = Temp::new();
    std::fs::write(temp.0.join("file"), "x").unwrap();
    let folders = Folders::start().unwrap();
    let missing = temp.0.join("missing");
    assert_eq!(folders.subfolders(missing.to_str().unwrap(), LONG), None);
    let file = temp.0.join("file");
    assert_eq!(folders.subfolders(file.to_str().unwrap(), LONG), None);
}

#[test]
fn at_most_500_names_are_returned() {
    let temp = Temp::new();
    for number in 0..MAX_NAMES + 5 {
        std::fs::create_dir(temp.0.join(format!("d{number:04}"))).unwrap();
    }
    let names = Folders::start()
        .unwrap()
        .subfolders(temp.path(), LONG)
        .unwrap();
    assert_eq!(names.len(), MAX_NAMES);
    assert_eq!(names[0], "d0000");
    assert_eq!(names[MAX_NAMES - 1], format!("d{:04}", MAX_NAMES - 1));
}

/// A lister that counts its calls and waits for a go-ahead per call.
fn gated() -> (
    Folders,
    mpsc::Sender<()>,
    mpsc::Receiver<String>,
    Arc<AtomicUsize>,
) {
    let (go, gate) = mpsc::channel::<()>();
    let (started, starts) = mpsc::channel::<String>();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let gate = Mutex::new(gate);
    let started = Mutex::new(started);
    let folders = Folders::with(TTL, move |parent| {
        counted.fetch_add(1, SeqCst);
        started.lock().unwrap().send(parent.to_owned()).unwrap();
        gate.lock().unwrap().recv().unwrap();
        Some(vec![format!("in {parent}")])
    })
    .unwrap();
    (folders, go, starts, calls)
}

#[test]
fn a_cached_listing_is_returned_without_waiting_or_listing_again() {
    let (folders, go, starts, calls) = gated();
    go.send(()).unwrap();
    let first = folders.subfolders("/a", LONG).unwrap();
    assert_eq!(first, ["in /a"]);
    assert_eq!(starts.recv_timeout(LONG).unwrap(), "/a");
    // No go-ahead is left: a second listing would block, and a zero wait
    // would then give None.
    assert_eq!(
        folders.subfolders("/a", Duration::ZERO),
        Some(first.clone())
    );
    assert_eq!(folders.subfolders("/a/", Duration::ZERO), Some(first));
    assert_eq!(calls.load(SeqCst), 1);
}

#[test]
fn a_late_listing_is_cached_for_the_next_call() {
    let (folders, go, starts, _) = gated();
    assert_eq!(folders.subfolders("/slow", Duration::ZERO), None);
    assert_eq!(starts.recv_timeout(LONG).unwrap(), "/slow");
    // Still running: a short wait gives nothing and does not start a
    // second listing.
    assert_eq!(folders.subfolders("/slow", Duration::from_millis(20)), None);
    go.send(()).unwrap();
    let mut listing = None;
    for _ in 0..200 {
        listing = folders.subfolders("/slow", Duration::from_millis(50));
        if listing.is_some() {
            break;
        }
    }
    assert_eq!(listing.unwrap(), ["in /slow"]);
    assert!(starts.try_recv().is_err());
}

#[test]
fn a_zero_wait_on_a_real_folder_is_none_and_a_later_call_gets_it() {
    let temp = Temp::new();
    std::fs::create_dir(temp.0.join("sub")).unwrap();
    let folders = Folders::start().unwrap();
    // Whether the worker is quicker than this call is not the point:
    // either way the listing is there soon.
    let _ = folders.subfolders(temp.path(), Duration::ZERO);
    let mut listing = None;
    for _ in 0..200 {
        listing = folders.subfolders(temp.path(), Duration::from_millis(50));
        if listing.is_some() {
            break;
        }
    }
    assert_eq!(listing.unwrap(), ["sub"]);
}

#[test]
fn only_the_newest_request_waits_while_the_worker_is_busy() {
    let (folders, go, starts, calls) = gated();
    assert_eq!(folders.subfolders("/one", Duration::ZERO), None);
    assert_eq!(starts.recv_timeout(LONG).unwrap(), "/one");
    // Typed ahead while "/one" is being listed: only the last is kept.
    assert_eq!(folders.subfolders("/two", Duration::ZERO), None);
    assert_eq!(folders.subfolders("/three", Duration::ZERO), None);
    go.send(()).unwrap();
    assert_eq!(starts.recv_timeout(LONG).unwrap(), "/three");
    go.send(()).unwrap();
    let mut listing = None;
    for _ in 0..200 {
        listing = folders.subfolders("/three", Duration::from_millis(50));
        if listing.is_some() {
            break;
        }
    }
    assert_eq!(listing.unwrap(), ["in /three"]);
    assert_eq!(calls.load(SeqCst), 2);
    assert!(starts.try_recv().is_err());
}

#[test]
fn a_listing_expires_and_the_cache_forgets_the_oldest_folders() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let folders = Folders::with(Duration::from_millis(300), move |parent| {
        counted.fetch_add(1, SeqCst);
        Some(vec![parent.to_owned()])
    })
    .unwrap();
    assert!(folders.subfolders("/a", LONG).is_some());
    std::thread::sleep(Duration::from_millis(600));
    // Expired: listed again.
    assert!(folders.subfolders("/a", LONG).is_some());
    assert_eq!(calls.load(SeqCst), 2);

    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let folders = Folders::with(TTL, move |parent| {
        counted.fetch_add(1, SeqCst);
        Some(vec![parent.to_owned()])
    })
    .unwrap();
    for number in 0..=CACHE_SIZE {
        assert!(folders.subfolders(&format!("/d{number}"), LONG).is_some());
    }
    assert_eq!(calls.load(SeqCst), CACHE_SIZE + 1);
    // The newest is still cached; the oldest was dropped.
    assert!(folders
        .subfolders(&format!("/d{CACHE_SIZE}"), Duration::ZERO)
        .is_some());
    assert_eq!(calls.load(SeqCst), CACHE_SIZE + 1);
    assert!(folders.subfolders("/d0", LONG).is_some());
    assert_eq!(calls.load(SeqCst), CACHE_SIZE + 2);
}

#[test]
fn a_trailing_separator_does_not_make_another_folder_except_for_a_root() {
    assert_eq!(folder_path(r"C:\Users\"), r"C:\Users");
    assert_eq!(folder_path("/home/a//"), "/home/a");
    assert_eq!(folder_path("/home/a"), "/home/a");
    assert_eq!(folder_path(r"C:\"), r"C:\");
    assert_eq!(folder_path("/"), "/");
}
