use super::{Key, Limits, Lru, Sink, Wanted};
use compass_log::Recurring;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use tauri::http::StatusCode;

pub(super) trait Extractor: Send + Sync + 'static {
    type Bell: Doorbell;
    type Thread;

    fn bell(&self) -> Result<Self::Bell, String>;
    fn enter(&self) -> Result<Self::Thread, String>;
    fn extract(&self, path: &str, size: u32) -> Result<Icon, String>;
}

pub(super) trait Doorbell: Send + Sync + 'static {
    fn ring(&self);
    fn wait(&self);
}

pub(super) struct Icon {
    pub(super) png: Vec<u8>,
    pub(super) is_dir: bool,
}

struct Task {
    path: String,
    size: u32,
}

struct Job {
    path: String,
    size: u32,
    waiters: Vec<Sink>,
    running: bool,
}

struct State {
    cache: Lru<Key, Arc<[u8]>>,
    failed: Lru<Key, ()>,
    queue: VecDeque<Key>,
    jobs: HashMap<Key, Job>,
    abandoned: HashSet<u64>,
    stopping: bool,
}

struct Shared<E> {
    extractor: E,
    limits: Limits,
    state: Mutex<State>,
    wake: Condvar,
}

impl<E> Shared<E> {
    fn lock(&self) -> MutexGuard<'_, State> {
        // A sink that panicked ran outside the lock, so a poisoned state is consistent.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(super) struct Service<E: Extractor> {
    shared: Arc<Shared<E>>,
}

impl<E: Extractor> Service<E> {
    pub(super) fn start(extractor: E, limits: Limits) -> Self {
        let shared = Arc::new(Shared {
            extractor,
            limits,
            state: Mutex::new(State {
                cache: Lru::new(limits.cache),
                failed: Lru::new(limits.failed),
                queue: VecDeque::new(),
                jobs: HashMap::new(),
                abandoned: HashSet::new(),
                stopping: false,
            }),
            wake: Condvar::new(),
        });
        let supervisor = Arc::clone(&shared);
        let started = thread::Builder::new()
            .name("compass-icons".into())
            .spawn(move || supervise(supervisor));
        if let Err(error) = started {
            compass_log::warn(&format!("no shell icons: {error}"));
            shared.lock().stopping = true;
        }
        Self { shared }
    }

    pub(super) fn submit(&self, wanted: Wanted, sink: Sink) {
        let Wanted { path, size, key } = wanted;
        let mut dropped = Vec::new();
        let now = {
            let mut state = self.shared.lock();
            let state = &mut *state;
            if let Some(png) = state.cache.get(&key) {
                Some((sink, Ok(Arc::clone(png))))
            } else if state.failed.get(&key).is_some() {
                Some((sink, Err(StatusCode::NOT_FOUND)))
            } else if state.stopping || state.abandoned.len() >= self.shared.limits.abandoned {
                Some((sink, Err(StatusCode::SERVICE_UNAVAILABLE)))
            } else if let Some(job) = state.jobs.get_mut(&key) {
                job.waiters.push(sink);
                if !job.running {
                    state.queue.retain(|queued| *queued != key);
                    state.queue.push_front(key);
                }
                None
            } else {
                if state.queue.len() >= self.shared.limits.queue {
                    if let Some(oldest) = state.queue.pop_back() {
                        if let Some(job) = state.jobs.remove(&oldest) {
                            dropped = job.waiters;
                        }
                    }
                }
                state.queue.push_front(key.clone());
                state.jobs.insert(
                    key,
                    Job {
                        path,
                        size,
                        waiters: vec![sink],
                        running: false,
                    },
                );
                self.shared.wake.notify_all();
                None
            }
        };
        if let Some((sink, answer)) = now {
            sink(answer);
        }
        for waiter in dropped {
            waiter(Err(StatusCode::SERVICE_UNAVAILABLE));
        }
    }
}

impl<E: Extractor> Drop for Service<E> {
    fn drop(&mut self) {
        self.shared.lock().stopping = true;
        self.shared.wake.notify_all();
    }
}

struct Worker<B> {
    id: u64,
    tasks: mpsc::Sender<Task>,
    results: mpsc::Receiver<Result<Icon, String>>,
    bell: Arc<B>,
}

impl<B: Doorbell> Worker<B> {
    fn dismiss(self) {
        let Worker { tasks, bell, .. } = self;
        // The channel closes before the ring, so the woken worker sees it closed.
        drop(tasks);
        bell.ring();
    }
}

enum Outcome {
    Done(Result<Icon, String>),
    TimedOut,
    Unavailable,
}

fn supervise<E: Extractor>(shared: Arc<Shared<E>>) {
    let mut worker: Option<Worker<E::Bell>> = None;
    let mut next_id = 0;
    let mut start_failure = Recurring::new();
    while let Some((key, task)) = next_job(&shared) {
        let current = match worker.take() {
            Some(current) => current,
            None => {
                next_id += 1;
                match spawn_worker(&shared, next_id) {
                    Ok(current) => {
                        start_failure.recovered();
                        current
                    }
                    Err(error) => {
                        let line = format!("cannot start an icon worker: {error}");
                        if start_failure.failed(&line) {
                            compass_log::warn(&line);
                        }
                        finish(&shared, key, Outcome::Unavailable);
                        continue;
                    }
                }
            }
        };
        let path = task.path.clone();
        let outcome = if current.tasks.send(task).is_ok() {
            current.bell.ring();
            match current.results.recv_timeout(shared.limits.time_limit) {
                Ok(result) => {
                    worker = Some(current);
                    Outcome::Done(result)
                }
                Err(RecvTimeoutError::Timeout) => {
                    compass_log::warn(&format!(
                        "the icon of {path} took too long; not asking again"
                    ));
                    abandon(&shared, current);
                    Outcome::TimedOut
                }
                Err(RecvTimeoutError::Disconnected) => {
                    Outcome::Done(Err("the icon worker stopped".into()))
                }
            }
        } else {
            Outcome::Done(Err("the icon worker stopped".into()))
        };
        finish(&shared, key, outcome);
    }
    if let Some(current) = worker {
        current.dismiss();
    }
    let waiters: Vec<Sink> = {
        let mut state = shared.lock();
        state.queue.clear();
        state
            .jobs
            .drain()
            .flat_map(|(_, job)| job.waiters)
            .collect()
    };
    for waiter in waiters {
        waiter(Err(StatusCode::SERVICE_UNAVAILABLE));
    }
}

fn next_job<E>(shared: &Shared<E>) -> Option<(Key, Task)> {
    let mut state = shared.lock();
    loop {
        if state.stopping {
            return None;
        }
        if let Some(key) = state.queue.pop_front() {
            if let Some(job) = state.jobs.get_mut(&key) {
                job.running = true;
                let task = Task {
                    path: job.path.clone(),
                    size: job.size,
                };
                return Some((key, task));
            }
            continue;
        }
        state = shared
            .wake
            .wait(state)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

fn abandon<E: Extractor>(shared: &Shared<E>, worker: Worker<E::Bell>) {
    let refused: Vec<Sink> = {
        let mut state = shared.lock();
        let state = &mut *state;
        // Before the channel closes: the worker's exit looks for its id.
        state.abandoned.insert(worker.id);
        if state.abandoned.len() >= shared.limits.abandoned {
            state
                .queue
                .drain(..)
                .filter_map(|key| state.jobs.remove(&key))
                .flat_map(|job| job.waiters)
                .collect()
        } else {
            Vec::new()
        }
    };
    worker.dismiss();
    for waiter in refused {
        waiter(Err(StatusCode::SERVICE_UNAVAILABLE));
    }
}

fn finish<E>(shared: &Shared<E>, key: Key, outcome: Outcome) {
    let (waiters, answer) = {
        let mut state = shared.lock();
        let waiters = state
            .jobs
            .remove(&key)
            .map(|job| job.waiters)
            .unwrap_or_default();
        let answer = match outcome {
            Outcome::Done(Ok(icon)) => {
                let png: Arc<[u8]> = icon.png.into();
                // A folder named like a file type must not give that type its icon.
                if !(icon.is_dir && key.is_type()) {
                    state.cache.insert(key, Arc::clone(&png));
                }
                Ok(png)
            }
            Outcome::Done(Err(_)) => {
                state.failed.insert(key, ());
                Err(StatusCode::NOT_FOUND)
            }
            Outcome::TimedOut => {
                state.failed.insert(key, ());
                Err(StatusCode::GATEWAY_TIMEOUT)
            }
            Outcome::Unavailable => Err(StatusCode::SERVICE_UNAVAILABLE),
        };
        (waiters, answer)
    };
    for waiter in waiters {
        waiter(answer.clone());
    }
}

fn spawn_worker<E: Extractor>(shared: &Arc<Shared<E>>, id: u64) -> Result<Worker<E::Bell>, String> {
    let bell = Arc::new(shared.extractor.bell()?);
    let (tasks, inbox) = mpsc::channel();
    let (outbox, results) = mpsc::channel();
    let (worker_shared, worker_bell) = (Arc::clone(shared), Arc::clone(&bell));
    thread::Builder::new()
        .name(format!("compass-icon-worker-{id}"))
        .spawn(move || work(&worker_shared, id, &inbox, &outbox, &worker_bell))
        .map_err(|error| error.to_string())?;
    Ok(Worker {
        id,
        tasks,
        results,
        bell,
    })
}

fn work<E: Extractor>(
    shared: &Shared<E>,
    id: u64,
    inbox: &mpsc::Receiver<Task>,
    outbox: &mpsc::Sender<Result<Icon, String>>,
    bell: &E::Bell,
) {
    // Declared first so it runs last, after the apartment is left, even on a panic.
    let _leaving = Leaving { shared, id };
    let prepared = shared.extractor.enter();
    loop {
        match inbox.try_recv() {
            Ok(task) => {
                let result = match &prepared {
                    Ok(_) => shared.extractor.extract(&task.path, task.size),
                    Err(error) => Err(error.clone()),
                };
                if outbox.send(result).is_err() || shared.lock().abandoned.contains(&id) {
                    return;
                }
            }
            Err(TryRecvError::Empty) => bell.wait(),
            Err(TryRecvError::Disconnected) => return,
        }
    }
}

struct Leaving<'a, E> {
    shared: &'a Shared<E>,
    id: u64,
}

impl<E> Drop for Leaving<'_, E> {
    fn drop(&mut self) {
        if self.shared.lock().abandoned.remove(&self.id) {
            self.shared.wake.notify_all();
        }
    }
}

#[cfg(test)]
mod tests;
