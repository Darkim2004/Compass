use compass_core::{native, PathRule};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const MAX_NAMES: usize = 500;
const TTL: Duration = Duration::from_secs(10);
const CACHE_SIZE: usize = 32;

type Listing = Option<Vec<String>>;

struct Cached {
    parent: String,
    listed_at: Instant,
    listing: Listing,
}

#[derive(Default)]
struct State {
    waiting: Option<String>,
    running: Option<String>,
    cache: VecDeque<Cached>,
}

struct Shared {
    state: Mutex<State>,
    requested: Condvar,
    listed: Condvar,
    ttl: Duration,
    list: Box<dyn Fn(&str) -> Listing + Send + Sync>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|lock| lock.into_inner())
    }
}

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

fn folder_path(parent: &str) -> String {
    let trimmed = parent.trim_end_matches(PathRule::NATIVE.separators());
    if trimmed.is_empty() || trimmed.ends_with(':') {
        parent.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn list_subfolders(parent: &str) -> Listing {
    let mut names: Vec<String> = std::fs::read_dir(native::path(Path::new(parent)))
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| match entry.file_type() {
            Ok(kind) if kind.is_dir() => true,
            Ok(kind) if kind.is_symlink() => {
                std::fs::metadata(entry.path()).is_ok_and(|metadata| metadata.is_dir())
            }
            _ => false,
        })
        .map(|entry| native::text(&entry.file_name()).into_owned())
        .collect();
    names.sort_by_cached_key(|name| (name.to_lowercase(), name.clone()));
    names.truncate(MAX_NAMES);
    Some(names)
}

#[cfg(test)]
mod tests;
