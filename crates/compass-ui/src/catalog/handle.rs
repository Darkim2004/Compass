use super::Catalog;
use crate::platform::apps;
use compass_log::Recurring;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

const STALE_AFTER: Duration = Duration::from_secs(600);

const FIRST_BUILD_WAIT: Duration = Duration::from_secs(2);

#[derive(Clone)]
pub struct CatalogHandle {
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

struct State {
    catalog: Arc<Catalog>,
    built: Option<Instant>,
    building: bool,
    wanted: bool,
}

impl CatalogHandle {
    pub fn start() -> std::io::Result<Self> {
        Self::start_with(apps::build_now, FIRST_BUILD_WAIT, apps::follow_changes)
    }

    fn start_with(
        build: impl Fn() -> Catalog + Send + 'static,
        first_wait: Duration,
        watch: impl FnOnce(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                catalog: Arc::new(Catalog::default()),
                built: None,
                building: false,
                wanted: false,
            }),
            wake: Condvar::new(),
        });
        let worker = Arc::clone(&shared);
        let first_by = Instant::now() + first_wait;
        thread::Builder::new()
            .name("compass-catalog".into())
            .spawn(move || run(&worker, &build, first_by))?;
        let handle = Self { shared };
        if let Err(error) = watch(&handle) {
            compass_log::warn(&format!(
                "the app catalog cannot watch for changes: {error}"
            ));
            handle.rebuild();
        }
        Ok(handle)
    }

    pub fn rebuild(&self) {
        let mut state = self.lock();
        if !state.wanted {
            state.wanted = true;
            self.shared.wake.notify_one();
        }
    }

    pub fn opened(&self) -> bool {
        let mut state = self.lock();
        let late = state.building || state.built.is_some();
        if !state.wanted {
            state.wanted = true;
            self.shared.wake.notify_one();
        }
        late
    }

    pub fn current(&self) -> Arc<Catalog> {
        Arc::clone(&self.lock().catalog)
    }

    pub fn refresh_if_stale(&self) {
        let mut state = self.lock();
        let stale = state
            .built
            .is_some_and(|when| when.elapsed() >= STALE_AFTER);
        if stale && !state.building && !state.wanted {
            state.wanted = true;
            self.shared.wake.notify_one();
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

fn run(shared: &Shared, build: &impl Fn() -> Catalog, first_by: Instant) {
    let mut first = true;
    let mut reports = CatalogReports::default();
    loop {
        {
            let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            if std::mem::take(&mut first) {
                let wait = first_by.saturating_duration_since(Instant::now());
                state = shared
                    .wake
                    .wait_timeout_while(state, wait, |state| !state.wanted)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            } else {
                state = shared
                    .wake
                    .wait_while(state, |state| !state.wanted)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            state.wanted = false;
            state.building = true;
        }
        let catalog = build();
        for line in reports.report(&catalog) {
            compass_log::warn(&line);
        }
        let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.catalog = Arc::new(catalog);
        state.built = Some(Instant::now());
        state.building = false;
    }
}

#[derive(Default)]
struct CatalogReports {
    items: Vec<String>,
    build: Recurring,
}

impl CatalogReports {
    fn report(&mut self, catalog: &Catalog) -> Vec<String> {
        if let Some(failure) = &catalog.failed {
            let line = format!("the app catalog could not be built: {failure}");
            return if self.build.failed(&line) {
                vec![line]
            } else {
                Vec::new()
            };
        }
        self.build.recovered();
        let added = added_since(&self.items, &catalog.problems);
        let lines = if added.is_empty() {
            Vec::new()
        } else {
            vec![format!(
                "the app catalog skipped {} item(s): {}",
                added.len(),
                added.join("; ")
            )]
        };
        self.items = catalog.problems.clone();
        lines
    }
}

fn added_since<'a>(before: &[String], now: &'a [String]) -> Vec<&'a str> {
    let mut remaining: HashMap<&str, usize> = HashMap::new();
    for problem in before {
        *remaining.entry(problem).or_default() += 1;
    }
    now.iter()
        .map(String::as_str)
        .filter(|problem| match remaining.get_mut(problem) {
            Some(count) if *count > 0 => {
                *count -= 1;
                false
            }
            _ => true,
        })
        .collect()
}

#[cfg(test)]
mod tests;
