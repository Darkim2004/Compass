//! The subfolders of a folder, for completing `:in` (issue #62).
//!
//! Listing a folder touches the file system, and a network drive can hang
//! for tens of seconds, so the caller never does it: one worker thread lists,
//! and `subfolders` waits only as long as it is told. A listing that is late
//! keeps running and is cached when done, so the next keystroke finds it.
//!
//! The worker lists one folder at a time. While it is busy only the newest
//! request is kept, as `search::Searcher` does for searches: a person typing
//! ahead of a slow folder costs one listing, not one per keystroke.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The most names returned for one folder.
const MAX_NAMES: usize = 500;
/// How long a listing is reused.
const TTL: Duration = Duration::from_secs(10);
/// How many folders are remembered; the oldest listing goes first.
const CACHE_SIZE: usize = 32;

/// A folder's listing, or `None` when it could not be read.
type Listing = Option<Vec<String>>;

struct Cached {
    parent: String,
    listed_at: Instant,
    listing: Listing,
}

#[derive(Default)]
struct State {
    /// The newest folder asked for and not yet started.
    waiting: Option<String>,
    /// The folder the worker is listing now.
    running: Option<String>,
    /// Oldest first.
    cache: VecDeque<Cached>,
}

struct Shared {
    state: Mutex<State>,
    /// A folder is waiting for the worker.
    requested: Condvar,
    /// A listing was added to the cache.
    listed: Condvar,
    ttl: Duration,
    list: Box<dyn Fn(&str) -> Listing + Send + Sync>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|lock| lock.into_inner())
    }
}

/// Lists subfolders on one background thread, with a small cache. Cloning
/// gives another handle to the same worker and cache.
#[derive(Clone)]
pub struct Folders {
    shared: Arc<Shared>,
}

impl Folders {
    pub fn start() -> std::io::Result<Self> {
        Self::with(TTL, list_subfolders)
    }

    fn with(
        ttl: Duration,
        list: impl Fn(&str) -> Listing + Send + Sync + 'static,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            state: Mutex::default(),
            requested: Condvar::new(),
            listed: Condvar::new(),
            ttl,
            list: Box::new(list),
        });
        let worker = Arc::clone(&shared);
        // The worker lives as long as the process, like the window.
        std::thread::Builder::new()
            .name("folders".into())
            .spawn(move || loop {
                let parent = {
                    let mut state = worker.lock();
                    let parent = loop {
                        if let Some(parent) = state.waiting.take() {
                            break parent;
                        }
                        state = worker
                            .requested
                            .wait(state)
                            .unwrap_or_else(|lock| lock.into_inner());
                    };
                    state.running = Some(parent.clone());
                    parent
                };
                let listing = (worker.list)(&parent);
                let mut state = worker.lock();
                state.running = None;
                state.cache.retain(|cached| cached.parent != parent);
                state.cache.push_back(Cached {
                    parent,
                    listed_at: Instant::now(),
                    listing,
                });
                while state.cache.len() > CACHE_SIZE {
                    state.cache.pop_front();
                }
                drop(state);
                worker.listed.notify_all();
            })?;
        Ok(Self { shared })
    }

    /// The names of the subfolders of `parent` (an absolute folder path,
    /// with or without a trailing separator), sorted without regard to case,
    /// at most 500.
    ///
    /// Waits at most `wait` for a listing that is not cached. `None` when it
    /// is not ready in time (it keeps running and is cached when done), when
    /// the folder cannot be read, or when the worker is busy with another
    /// folder and this request is replaced by a newer one.
    pub fn subfolders(&self, parent: &str, wait: Duration) -> Option<Vec<String>> {
        let parent = folder_path(parent);
        let deadline = Instant::now().checked_add(wait);
        let shared = &*self.shared;
        let mut state = shared.lock();
        let mut asked = false;
        loop {
            let fresh = state
                .cache
                .iter()
                .find(|cached| cached.parent == parent && cached.listed_at.elapsed() < shared.ttl);
            if let Some(cached) = fresh {
                return cached.listing.clone();
            }
            if !asked && state.running.as_deref() != Some(parent.as_str()) {
                state.waiting = Some(parent.clone());
                shared.requested.notify_one();
                asked = true;
            }
            let left = match deadline {
                Some(deadline) => deadline.saturating_duration_since(Instant::now()),
                // A wait too long to be a deadline: wake now and then.
                None => Duration::from_secs(3600),
            };
            if left.is_zero() {
                return None;
            }
            state = shared
                .listed
                .wait_timeout(state, left)
                .unwrap_or_else(|lock| lock.into_inner())
                .0;
        }
    }
}

/// `parent` as the folder to list: without a trailing separator, which would
/// make `C:\a` and `C:\a\` two cache entries, except for a root (`C:\`,
/// `/`), where it names the folder.
fn folder_path(parent: &str) -> String {
    let trimmed = parent.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() || trimmed.ends_with(':') {
        parent.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// The names of the folders in `parent`, or `None` if it cannot be read. An
/// entry that cannot be read is left out; a link counts as a folder when it
/// leads to one.
fn list_subfolders(parent: &str) -> Listing {
    let mut names: Vec<String> = std::fs::read_dir(parent)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => true,
            Ok(kind) if kind.is_symlink() => {
                std::fs::metadata(entry.path()).is_ok_and(|metadata| metadata.is_dir())
            }
            _ => false,
        })
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort_by_cached_key(|name| (name.to_lowercase(), name.clone()));
    names.truncate(MAX_NAMES);
    Some(names)
}

#[cfg(test)]
mod tests {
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
}
