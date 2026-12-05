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
mod tests;
