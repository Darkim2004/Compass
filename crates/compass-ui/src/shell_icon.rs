//! Windows shell icons for the result rows, served to the page through the
//! `icon://` URI scheme (`http://icon.localhost/icon?path=..&size=..&v=..`).
//!
//! Icons must never delay the results, and one bad file must never break
//! icons for the others. So:
//!
//! - `Icons::handle` never blocks. A cached icon (or a remembered failure)
//!   is answered at once on the calling thread; anything else is queued and
//!   answered later, from another thread.
//! - The queue is bounded and deduplicated (a second request for an icon
//!   already queued or being extracted waits for the same result). The
//!   newest request goes first: the rows on screen now matter more than
//!   those asked for earlier and probably scrolled away. When it is full, the
//!   oldest request is dropped (503).
//! - One worker thread at a time extracts icons. It is in a single-threaded
//!   COM apartment and pumps messages while it waits for work, as the Shell
//!   expects, and asks `IShellItemImageFactory` for the icon only
//!   (`SIIGBF_ICONONLY`: no thumbnail, so no file contents are read).
//! - A supervisor thread hands the worker one job at a time and waits for it
//!   with a time limit. An extraction over the limit (a shell extension that
//!   hangs, a dead network share) is given up: its requests get a 504, the
//!   icon is remembered as failed, the worker is abandoned (it may never
//!   return; if it does, it finds itself abandoned, discards its result and
//!   exits) and a fresh one takes the next job. Abandoned workers still
//!   alive are capped; at the cap every request that is not answered from
//!   the caches is refused (503) until one of them returns.
//! - Failures, slow or not, go to a bounded negative cache and are answered
//!   404 at once afterwards.
//!
//! Applications, shortcuts, icon files and drive roots have icons of their
//! own, so they are cached by path (case-folded) and modification time.
//! Anything else looks like every other file of its type and is cached by
//! extension: one `.txt` icon serves every `.txt`.
//!
//! The policy (`Service`) is generic over the extraction (`Extractor`) and
//! answers through plain closures (`Sink`), so the tests drive it without
//! the Shell; `Shell` and `shell_icon_png` are the real extraction.

use crate::actions::Apartment;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::Hash;
use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;
use tauri::http::{header, Method, Request, Response, StatusCode};
use tauri::UriSchemeResponder;

/// The bounds of the icon service.
const LIMITS: Limits = Limits {
    time_limit: Duration::from_millis(1500),
    queue: 64,
    cache: 512,
    failed: 1024,
    abandoned: 4,
};

/// The icon sizes served, in pixels.
const SIZES: RangeInclusive<u32> = 16..=256;

/// Extensions whose files have icons of their own (lower case).
const OWN_ICON_EXTENSIONS: [&str; 8] =
    ["exe", "lnk", "url", "appref-ms", "ico", "msi", "cpl", "scr"];

/// The icon service: cache, queue and workers.
pub struct Icons {
    service: Service<Shell>,
}

impl Icons {
    pub fn new() -> Self {
        Self {
            service: Service::start(Shell, LIMITS),
        }
    }

    /// Answer one `icon://` request, now or later, from any thread.
    pub fn handle(&self, request: Request<Vec<u8>>, responder: UriSchemeResponder) {
        match parse(&request) {
            Ok(wanted) => self.service.submit(
                wanted,
                Box::new(move |answer| responder.respond(response(answer))),
            ),
            Err(status) => responder.respond(response(Err(status))),
        }
    }
}

/// What a request gets: the PNG, or the status of a failure.
type Answer = Result<Arc<[u8]>, StatusCode>;

/// Where an answer goes (the URI scheme's responder, or a test's channel).
type Sink = Box<dyn FnOnce(Answer) + Send>;

/// The HTTP response for an answer: 200 with the PNG, or a status with an
/// empty body.
fn response(answer: Answer) -> Response<Vec<u8>> {
    let builder = Response::builder().header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*");
    match answer {
        Ok(png) => builder
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "image/png")
            .body(png.to_vec()),
        Err(status) => builder.status(status).body(Vec::new()),
    }
    .expect("a status and fixed headers make a valid response")
}

/// The bounds of the service (constants in the app, small in the tests).
#[derive(Clone, Copy, Debug)]
struct Limits {
    /// How long one extraction may take before it is given up.
    time_limit: Duration,
    /// Requests waiting for a worker.
    queue: usize,
    /// Icons kept.
    cache: usize,
    /// Failures remembered.
    failed: usize,
    /// Abandoned workers that may still be alive before requests are refused.
    abandoned: usize,
}

/// A valid request.
#[derive(Debug)]
struct Wanted {
    /// The full path, with backslashes.
    path: String,
    size: u32,
    key: Key,
}

/// Read a request: `GET /icon?path=<full path>&size=<px>&v=<version>`. The
/// failure is the status to answer at once.
fn parse(request: &Request<Vec<u8>>) -> Result<Wanted, StatusCode> {
    if request.method() != Method::GET {
        return Err(StatusCode::METHOD_NOT_ALLOWED);
    }
    // `http://icon.localhost/icon?..` on Windows (`icon://localhost/icon?..`
    // elsewhere): only the path and the query matter.
    let url = tauri::Url::parse(&request.uri().to_string()).map_err(|_| StatusCode::BAD_REQUEST)?;
    if url.path() != "/icon" {
        return Err(StatusCode::NOT_FOUND);
    }
    let (mut path, mut size, mut version) = (None, None, None);
    for (name, value) in url.query_pairs() {
        let slot = match name.as_ref() {
            "path" => &mut path,
            "size" => &mut size,
            "v" => &mut version,
            _ => continue,
        };
        if slot.is_none() {
            *slot = Some(value.into_owned());
        }
    }
    let path = path
        .filter(|path| !path.contains('\0'))
        .map(|path| path.replace('/', "\\"))
        // A full path, or an app of the Shell's app list (issue #16).
        .filter(|path| Path::new(path).is_absolute() || crate::actions::is_app(path))
        .ok_or(StatusCode::BAD_REQUEST)?;
    let size = size
        .and_then(|size| size.parse::<u32>().ok())
        .filter(|size| SIZES.contains(size))
        .ok_or(StatusCode::BAD_REQUEST)?;
    let version = match version {
        None => 0,
        Some(version) => version
            .parse::<i64>()
            .map_err(|_| StatusCode::BAD_REQUEST)?,
    };
    let key = Key::for_path(&path, version, size);
    Ok(Wanted { path, size, key })
}

/// What an icon is cached (and remembered as failed) under.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    subject: Subject,
    size: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Subject {
    /// A file with an icon of its own, or a drive root: its case-folded path
    /// and modification time.
    Item { path: String, version: i64 },
    /// Any other file: its lower-cased extension.
    Extension(String),
    /// A file without an extension.
    NoExtension,
    /// A path ending in a separator.
    Folder,
}

impl Key {
    /// The key for a full path with backslashes. Decided from the path
    /// alone: `handle` must not touch the disk.
    fn for_path(path: &str, version: i64, size: u32) -> Self {
        let item = || Subject::Item {
            path: path.to_lowercase(),
            version,
        };
        // An app from the Shell's app list (issue #16) has an icon of its
        // own, whatever its launch name looks like.
        let subject = if is_drive_root(path) || crate::actions::is_app(path) {
            item()
        } else if path.ends_with('\\') {
            Subject::Folder
        } else {
            let name = path.rsplit('\\').next().unwrap_or(path);
            // As the Shell sees it: `.gitignore` has the extension `gitignore`.
            match name.rfind('.').map(|dot| &name[dot + 1..]) {
                Some(extension) if !extension.is_empty() => {
                    let extension = extension.to_lowercase();
                    if OWN_ICON_EXTENSIONS.contains(&extension.as_str()) {
                        item()
                    } else {
                        Subject::Extension(extension)
                    }
                }
                _ => Subject::NoExtension,
            }
        };
        Self { subject, size }
    }

    /// Whether the key stands for every file of a type rather than for one
    /// item.
    fn is_type(&self) -> bool {
        matches!(self.subject, Subject::Extension(_) | Subject::NoExtension)
    }
}

/// `C:\` (the page's form of a drive root).
fn is_drive_root(path: &str) -> bool {
    matches!(path.as_bytes(), [letter, b':', b'\\'] if letter.is_ascii_alphabetic())
}

/// A map bounded to a number of entries that forgets the least recently used.
struct Lru<K, V> {
    capacity: usize,
    /// Each entry's value and when it was last used.
    entries: HashMap<K, (V, u64)>,
    /// The entries by last use, oldest first.
    order: BTreeMap<u64, K>,
    clock: u64,
}

impl<K: Clone + Eq + Hash, V> Lru<K, V> {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: HashMap::new(),
            order: BTreeMap::new(),
            clock: 0,
        }
    }

    /// The value, now the most recently used.
    fn get(&mut self, key: &K) -> Option<&V> {
        self.clock += 1;
        let (value, used) = self.entries.get_mut(key)?;
        self.order.remove(used);
        *used = self.clock;
        self.order.insert(self.clock, key.clone());
        Some(value)
    }

    /// Add or replace a value, forgetting the least recently used entry if
    /// there is no room.
    fn insert(&mut self, key: K, value: V) {
        self.clock += 1;
        if let Some((_, used)) = self.entries.remove(&key) {
            self.order.remove(&used);
        } else if self.entries.len() >= self.capacity {
            if let Some((_, oldest)) = self.order.pop_first() {
                self.entries.remove(&oldest);
            }
        }
        if self.capacity > 0 {
            self.order.insert(self.clock, key.clone());
            self.entries.insert(key, (value, self.clock));
        }
    }
}

/// The extraction, as the service sees it. The real one is `Shell`.
trait Extractor: Send + Sync + 'static {
    /// How a worker waits for work.
    type Bell: Doorbell;
    /// What a worker thread holds while it runs (its COM apartment).
    type Thread;

    fn bell(&self) -> Result<Self::Bell, String>;
    /// Prepare the calling thread, a new worker, for extractions.
    fn enter(&self) -> Result<Self::Thread, String>;
    /// The icon of a full path at a size, on a worker thread.
    fn extract(&self, path: &str, size: u32) -> Result<Icon, String>;
}

/// Wakes a waiting worker. A ring before the wait is not lost.
trait Doorbell: Send + Sync + 'static {
    fn ring(&self);
    /// Wait for a ring, on the worker thread.
    fn wait(&self);
}

/// An extracted icon.
struct Icon {
    png: Vec<u8>,
    /// The item was a folder, so the icon does not stand for its extension.
    is_dir: bool,
}

/// One extraction for a worker.
struct Task {
    path: String,
    size: u32,
}

/// The requests waiting for one icon.
struct Job {
    path: String,
    size: u32,
    waiters: Vec<Sink>,
    /// Handed to a worker (no longer in the queue).
    running: bool,
}

struct State {
    cache: Lru<Key, Arc<[u8]>>,
    failed: Lru<Key, ()>,
    /// Keys of waiting jobs, newest first.
    queue: VecDeque<Key>,
    /// Waiting and running jobs.
    jobs: HashMap<Key, Job>,
    /// Ids of abandoned workers still alive.
    abandoned: HashSet<u64>,
    stopping: bool,
}

struct Shared<E> {
    extractor: E,
    limits: Limits,
    state: Mutex<State>,
    /// Wakes the supervisor: a job was queued, or the service is stopping.
    wake: Condvar,
}

impl<E> Shared<E> {
    fn lock(&self) -> MutexGuard<'_, State> {
        // The state stays consistent between statements, and a sink that
        // panicked is called outside the lock: a poisoned lock is usable.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The policy: caches, queue, supervisor and workers.
struct Service<E: Extractor> {
    shared: Arc<Shared<E>>,
}

impl<E: Extractor> Service<E> {
    fn start(extractor: E, limits: Limits) -> Self {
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
            // Every request is then refused, and the page keeps its SVGs.
            shared.lock().stopping = true;
        }
        Self { shared }
    }

    /// Answer a request from the caches at once, or queue it. Never blocks
    /// for longer than the brief state lock.
    fn submit(&self, wanted: Wanted, sink: Sink) {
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
                // Asked for again, so on screen again: to the front.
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

/// The supervisor's end of a worker.
struct Worker<B> {
    id: u64,
    tasks: mpsc::Sender<Task>,
    results: mpsc::Receiver<Result<Icon, String>>,
    bell: Arc<B>,
}

impl<B: Doorbell> Worker<B> {
    /// Let the worker go: it exits when it next looks for work. The channel
    /// is closed before the ring, so the woken worker sees it closed.
    fn dismiss(self) {
        let Worker { tasks, bell, .. } = self;
        drop(tasks);
        bell.ring();
    }
}

/// How a job ended.
enum Outcome {
    Done(Result<Icon, String>),
    TimedOut,
    /// No worker could be started: not the icon's fault.
    Unavailable,
}

/// The supervisor: hand the newest job to the worker, wait for it within the
/// time limit, answer its requests; replace a worker that takes too long.
fn supervise<E: Extractor>(shared: Arc<Shared<E>>) {
    let mut worker: Option<Worker<E::Bell>> = None;
    let mut next_id = 0;
    while let Some((key, task)) = next_job(&shared) {
        let current = match worker.take() {
            Some(current) => current,
            None => {
                next_id += 1;
                match spawn_worker(&shared, next_id) {
                    Ok(current) => current,
                    Err(error) => {
                        compass_log::warn(&format!("cannot start an icon worker: {error}"));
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
                // The worker died (a panic) on this item.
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

/// Wait for the newest queued job and mark it running; nothing once the
/// service is stopping.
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

/// Give up on a worker stuck in an extraction. At the cap of abandoned
/// workers, the queued requests are refused too: nothing will serve them.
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

/// Record how a job ended and answer its requests.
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
                // A folder named like a file type must not give that type
                // its icon: answered, not cached.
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

/// A worker thread: extract what it is given until its channel closes, or
/// until it finds that it was abandoned.
fn work<E: Extractor>(
    shared: &Shared<E>,
    id: u64,
    inbox: &mpsc::Receiver<Task>,
    outbox: &mpsc::Sender<Result<Icon, String>>,
    bell: &E::Bell,
) {
    // Declared first so it runs last, after the apartment is left, even if
    // an extraction panics.
    let _leaving = Leaving { shared, id };
    let prepared = shared.extractor.enter();
    loop {
        match inbox.try_recv() {
            Ok(task) => {
                let result = match &prepared {
                    Ok(_) => shared.extractor.extract(&task.path, task.size),
                    Err(error) => Err(error.clone()),
                };
                // A closed channel or the abandoned mark: the supervisor gave
                // up on this result.
                if outbox.send(result).is_err() || shared.lock().abandoned.contains(&id) {
                    return;
                }
            }
            Err(TryRecvError::Empty) => bell.wait(),
            Err(TryRecvError::Disconnected) => return,
        }
    }
}

/// Counts an abandoned worker out when its thread ends.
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

/// Turn 32-bit premultiplied BGRA pixels into straight RGBA, in place. An
/// image whose alpha is zero everywhere has no alpha channel at all (an old
/// icon format): it is opaque.
fn straighten(pixels: &mut [u8]) {
    let (pixels, _) = pixels.as_chunks_mut::<4>();
    let no_alpha = pixels.iter().all(|pixel| pixel[3] == 0);
    for pixel in pixels {
        let [blue, green, red, alpha] = *pixel;
        if no_alpha {
            *pixel = [red, green, blue, 255];
            continue;
        }
        let straight = |colour: u8| -> u8 {
            match alpha {
                0 => 0,
                255 => colour,
                _ => {
                    let alpha = u32::from(alpha);
                    ((u32::from(colour) * 255 + alpha / 2) / alpha).min(255) as u8
                }
            }
        };
        *pixel = [straight(red), straight(green), straight(blue), alpha];
    }
}

fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|error| error.to_string())?;
    writer
        .write_image_data(rgba)
        .map_err(|error| error.to_string())?;
    writer.finish().map_err(|error| error.to_string())?;
    Ok(png)
}

/// The real extraction: the Shell's icon, on a COM worker thread.
struct Shell;

impl Extractor for Shell {
    type Bell = EventBell;
    type Thread = Apartment;

    fn bell(&self) -> Result<EventBell, String> {
        EventBell::new()
    }

    fn enter(&self) -> Result<Apartment, String> {
        Apartment::enter().map_err(|error| error.to_string())
    }

    fn extract(&self, path: &str, size: u32) -> Result<Icon, String> {
        Ok(Icon {
            png: shell_icon_png(path, size)?,
            is_dir: std::fs::metadata(path).is_ok_and(|metadata| metadata.is_dir()),
        })
    }
}

/// The icon the Shell shows for a full path, `size` pixels square, as a
/// PNG. The calling thread must be in a COM apartment.
fn shell_icon_png(path: &str, size: u32) -> Result<Vec<u8>, String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::System::Com::IBindCtx;
    use windows::Win32::UI::Shell::{
        IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY,
    };
    let side = i32::try_from(size).map_err(|error| error.to_string())?;
    let name: Vec<u16> = path.encode_utf16().chain([0]).collect();
    // SAFETY: `name` is NUL-terminated UTF-16 and outlives the call; the
    // caller's thread is in a COM apartment.
    let factory: IShellItemImageFactory =
        unsafe { SHCreateItemFromParsingName(PCWSTR(name.as_ptr()), None::<&IBindCtx>) }
            .map_err(|error| error.to_string())?;
    // SAFETY: a live interface; the bitmap returned is ours to delete
    // (`Bitmap`). ICONONLY: never a thumbnail, which would read the file.
    let bitmap = Bitmap(
        unsafe { factory.GetImage(SIZE { cx: side, cy: side }, SIIGBF_ICONONLY) }
            .map_err(|error| error.to_string())?,
    );
    let (width, height, mut pixels) = bitmap.pixels()?;
    straighten(&mut pixels);
    encode_png(width, height, &pixels)
}

/// A bitmap from the Shell, deleted on drop.
struct Bitmap(windows::Win32::Graphics::Gdi::HBITMAP);

impl Bitmap {
    /// Its width, height and pixels: 32-bit premultiplied BGRA, rows top
    /// down whatever the bitmap's own orientation (GetDIBits converts to the
    /// orientation asked for: a negative height is top down).
    fn pixels(&self) -> Result<(u32, u32, Vec<u8>), String> {
        use windows::Win32::Graphics::Gdi::{
            CreateCompatibleDC, DeleteDC, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
            BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
        };
        let mut header = BITMAP::default();
        // SAFETY: `header` is a BITMAP and the size given is its size.
        let written = unsafe {
            GetObjectW(
                self.0.into(),
                std::mem::size_of::<BITMAP>() as i32,
                Some((&mut header as *mut BITMAP).cast()),
            )
        };
        if written == 0 {
            return Err("cannot read the icon bitmap".into());
        }
        let (width, height) = (header.bmWidth, header.bmHeight.unsigned_abs());
        let (Ok(width), Ok(height)) = (u32::try_from(width), i32::try_from(height)) else {
            return Err("the icon bitmap has an impossible size".into());
        };
        if !(1..=1024).contains(&width) || !(1..=1024).contains(&height) {
            return Err(format!("the icon bitmap is {width}x{height}"));
        }
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; width as usize * height as usize * 4];
        // SAFETY: a memory DC compatible with the screen, deleted below.
        let dc = unsafe { CreateCompatibleDC(None) };
        if dc.is_invalid() {
            return Err("cannot create a device context".into());
        }
        // SAFETY: `pixels` holds exactly `height` rows of `width` 32-bit
        // pixels, the layout `info` asks for, and the bitmap is selected into
        // no DC.
        let rows = unsafe {
            GetDIBits(
                dc,
                self.0,
                0,
                height as u32,
                Some(pixels.as_mut_ptr().cast()),
                &mut info,
                DIB_RGB_COLORS,
            )
        };
        // SAFETY: the DC created above, deleted once.
        let _ = unsafe { DeleteDC(dc) };
        if rows != height {
            return Err("cannot read the icon's pixels".into());
        }
        Ok((width, height as u32, pixels))
    }
}

impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: the Shell gave us this bitmap, it is in no DC, and it is
        // deleted once.
        let _ = unsafe { windows::Win32::Graphics::Gdi::DeleteObject(self.0.into()) };
    }
}

/// A worker's doorbell: an auto-reset event, waited on while pumping the
/// worker's messages, as a single-threaded apartment must.
///
/// Made with `windows-sys`, whose event functions the workspace already
/// builds (the `windows` crate's need its `Win32_Security` feature).
struct EventBell(windows_sys::Win32::Foundation::HANDLE);

// SAFETY: an event handle may be set and waited on from any thread.
unsafe impl Send for EventBell {}
// SAFETY: as above; both operations are thread-safe in the kernel.
unsafe impl Sync for EventBell {}

impl EventBell {
    fn new() -> Result<Self, String> {
        use windows_sys::Win32::System::Threading::CreateEventW;
        // SAFETY: an anonymous auto-reset event, initially unset, with
        // default security; closed on drop.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if event.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(Self(event))
    }
}

impl Doorbell for EventBell {
    fn ring(&self) {
        // SAFETY: a live event handle.
        unsafe { windows_sys::Win32::System::Threading::SetEvent(self.0) };
    }

    fn wait(&self) {
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::INFINITE;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, MsgWaitForMultipleObjectsEx, PeekMessageW, TranslateMessage, MSG,
            MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT,
        };
        loop {
            // SAFETY: one live handle; wakes for the event or for any
            // message, including ones already seen but not removed.
            let woke = unsafe {
                MsgWaitForMultipleObjectsEx(1, &self.0, INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
            };
            if woke == WAIT_OBJECT_0 {
                return;
            }
            if woke != WAIT_OBJECT_0 + 1 {
                // The wait failed: the caller looks for work and waits
                // again; the pause keeps a lasting failure from spinning.
                thread::sleep(Duration::from_millis(10));
                return;
            }
            // SAFETY: MSG is plain data; every message taken from this
            // thread's queue is dispatched to its window procedure.
            unsafe {
                let mut message: MSG = std::mem::zeroed();
                while PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        }
    }
}

impl Drop for EventBell {
    fn drop(&mut self) {
        // SAFETY: the event created in `new`, closed once.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests;
