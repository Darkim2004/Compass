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
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    /// Long enough for any wait that must succeed.
    const PATIENCE: Duration = Duration::from_secs(10);

    fn request(method: Method, uri: &str) -> Request<Vec<u8>> {
        Request::builder()
            .method(method)
            .uri(uri)
            .body(Vec::new())
            .unwrap()
    }

    fn get(query: &str) -> Result<Wanted, StatusCode> {
        parse(&request(
            Method::GET,
            &format!("http://icon.localhost/icon?{query}"),
        ))
    }

    #[test]
    fn requests_are_read_or_refused() {
        let wanted = get("path=C%3A%5CWindows%5Cnotepad.exe&size=40&v=1700000000").unwrap();
        assert_eq!(wanted.path, "C:\\Windows\\notepad.exe");
        assert_eq!(wanted.size, 40);
        assert_eq!(
            wanted.key.subject,
            Subject::Item {
                path: "c:\\windows\\notepad.exe".into(),
                version: 1_700_000_000
            }
        );
        // The other form of the scheme's URLs; no `v` means version 0.
        let other = parse(&request(
            Method::GET,
            "icon://localhost/icon?size=16&path=D%3A%5C",
        ))
        .unwrap();
        assert_eq!(other.path, "D:\\");
        assert_eq!(other.size, 16);
        // An app of the Shell's app list (issue #16).
        let app =
            get("path=shell%3AAppsFolder%5CMicrosoft.WindowsNotepad_8wekyb3d8bbwe!App&size=40")
                .unwrap();
        assert_eq!(
            app.path,
            "shell:AppsFolder\\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"
        );

        let refused = |query: &str| get(query).unwrap_err();
        assert_eq!(
            refused("path=C%3A%5Ca.exe&size=15"),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            refused("path=C%3A%5Ca.exe&size=257"),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            refused("path=C%3A%5Ca.exe&size=big"),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(refused("path=C%3A%5Ca.exe"), StatusCode::BAD_REQUEST);
        assert_eq!(refused("size=40"), StatusCode::BAD_REQUEST);
        assert_eq!(refused("path=&size=40"), StatusCode::BAD_REQUEST);
        assert_eq!(refused("path=a.exe&size=40"), StatusCode::BAD_REQUEST);
        assert_eq!(refused("path=C%3Aa.exe&size=40"), StatusCode::BAD_REQUEST);
        assert_eq!(refused("path=%5Ca.exe&size=40"), StatusCode::BAD_REQUEST);
        assert_eq!(
            refused("path=shell%3ADesktop&size=40"),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            refused("path=C%3A%5Ca%00.exe&size=40"),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            refused("path=C%3A%5Ca.exe&size=40&v=x"),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            parse(&request(
                Method::POST,
                "http://icon.localhost/icon?path=C%3A%5Ca.exe&size=40"
            ))
            .unwrap_err(),
            StatusCode::METHOD_NOT_ALLOWED
        );
        assert_eq!(
            parse(&request(
                Method::GET,
                "http://icon.localhost/other?path=C%3A%5Ca.exe&size=40"
            ))
            .unwrap_err(),
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn encoded_and_non_ascii_paths_are_decoded() {
        // encodeURIComponent("C:\\Users\\Andr\u{e9}\\caf\u{e9} & +1 #2.exe")
        let wanted =
            get("path=C%3A%5CUsers%5CAndr%C3%A9%5Ccaf%C3%A9%20%26%20%2B1%20%232.exe&size=32&v=-5")
                .unwrap();
        assert_eq!(wanted.path, "C:\\Users\\Andr\u{e9}\\caf\u{e9} & +1 #2.exe");
        assert_eq!(
            wanted.key.subject,
            Subject::Item {
                path: "c:\\users\\andr\u{e9}\\caf\u{e9} & +1 #2.exe".into(),
                version: -5
            }
        );
        let greek = get("path=C%3A%5C%CE%91%CE%92.TXT&size=32").unwrap();
        assert_eq!(greek.path, "C:\\\u{391}\u{392}.TXT");
        // Forward slashes are separators too.
        assert_eq!(
            get("path=C%3A%2Fx%2Fa.exe&size=32").unwrap().path,
            "C:\\x\\a.exe"
        );
    }

    #[test]
    fn keys_follow_the_kind_of_item() {
        let subject = |path: &str| Key::for_path(path, 7, 40).subject;
        let item = |path: &str| Subject::Item {
            path: path.into(),
            version: 7,
        };
        for extension in OWN_ICON_EXTENSIONS {
            let path = format!("C:\\Apps\\Tool.{}", extension.to_uppercase());
            assert_eq!(subject(&path), item(&path.to_lowercase()), "{path}");
        }
        assert_eq!(subject("C:\\"), item("c:\\"));
        assert_eq!(subject("d:\\"), item("d:\\"));
        // Apps from the Shell's app list, with or without a dot in the name.
        for app in [
            "shell:AppsFolder\\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App",
            "shell:AppsFolder\\Chrome",
        ] {
            assert_eq!(subject(app), item(&app.to_lowercase()), "{app}");
        }
        assert_eq!(subject("C:\\notes.TXT"), Subject::Extension("txt".into()));
        assert_eq!(
            subject("C:\\a.b\\notes.tar.gz"),
            Subject::Extension("gz".into())
        );
        assert_eq!(
            subject("C:\\repo\\.gitignore"),
            Subject::Extension("gitignore".into())
        );
        assert_eq!(subject("C:\\a.b\\LICENSE"), Subject::NoExtension);
        assert_eq!(subject("C:\\trailing."), Subject::NoExtension);
        assert_eq!(subject("C:\\Users\\"), Subject::Folder);
        // Same file type, one key whatever the folder; sizes are apart.
        assert_eq!(
            Key::for_path("C:\\a\\x.txt", 1, 40),
            Key::for_path("D:\\b\\y.TXT", 2, 40)
        );
        assert_ne!(
            Key::for_path("C:\\a\\x.txt", 1, 40),
            Key::for_path("C:\\a\\x.txt", 1, 20)
        );
        // An application's key changes with the file.
        assert_ne!(
            Key::for_path("C:\\a.exe", 1, 40),
            Key::for_path("C:\\a.exe", 2, 40)
        );
    }

    #[test]
    fn the_cache_forgets_the_least_recently_used() {
        let mut lru = Lru::new(2);
        lru.insert("a", 1);
        lru.insert("b", 2);
        assert_eq!(lru.get(&"a"), Some(&1));
        lru.insert("c", 3);
        assert_eq!(lru.get(&"b"), None);
        assert_eq!(lru.get(&"a"), Some(&1));
        assert_eq!(lru.get(&"c"), Some(&3));
        // Replacing is a use, and does not evict.
        lru.insert("a", 10);
        lru.insert("d", 4);
        assert_eq!(lru.get(&"c"), None);
        assert_eq!(lru.get(&"a"), Some(&10));
        assert_eq!(lru.get(&"d"), Some(&4));
        assert_eq!(lru.entries.len(), 2);
        assert_eq!(lru.order.len(), 2);
    }

    #[test]
    fn premultiplied_bgra_becomes_straight_rgba() {
        let mut pixels = vec![
            50, 100, 0, 128, // half transparent
            10, 20, 30, 255, // opaque
            0, 0, 0, 0, // transparent
            200, 200, 200, 100, // over-bright: clamped
        ];
        straighten(&mut pixels);
        assert_eq!(
            pixels,
            vec![0, 199, 100, 128, 30, 20, 10, 255, 0, 0, 0, 0, 255, 255, 255, 100]
        );
        // No alpha anywhere: an opaque image.
        let mut opaque = vec![1, 2, 3, 0, 4, 5, 6, 0];
        straighten(&mut opaque);
        assert_eq!(opaque, vec![3, 2, 1, 255, 6, 5, 4, 255]);
    }

    #[test]
    fn responses_carry_the_png_or_only_a_status() {
        let ok = response(Ok(Arc::from(&b"png"[..])));
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(ok.headers()[header::CONTENT_TYPE], "image/png");
        assert_eq!(ok.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        assert_eq!(ok.body(), b"png");
        let failed = response(Err(StatusCode::GATEWAY_TIMEOUT));
        assert_eq!(failed.status(), StatusCode::GATEWAY_TIMEOUT);
        assert!(failed.body().is_empty());
    }

    /// A gate extractions can be held at.
    #[derive(Default)]
    struct Gate {
        open: Mutex<bool>,
        changed: Condvar,
    }

    impl Gate {
        fn pass(&self) {
            let mut open = self.open.lock().unwrap();
            while !*open {
                open = self.changed.wait(open).unwrap();
            }
        }

        fn open(&self) {
            *self.open.lock().unwrap() = true;
            self.changed.notify_all();
        }
    }

    /// A doorbell made of a flag and a condition variable.
    #[derive(Default)]
    struct TestBell {
        rung: Mutex<bool>,
        changed: Condvar,
    }

    impl Doorbell for TestBell {
        fn ring(&self) {
            *self.rung.lock().unwrap() = true;
            self.changed.notify_all();
        }

        fn wait(&self) {
            let mut rung = self.rung.lock().unwrap();
            while !*rung {
                rung = self.changed.wait(rung).unwrap();
            }
            *rung = false;
        }
    }

    /// Extracts icons by rule: paths containing `slow` wait at the gate,
    /// paths containing `bad` fail, `folder` ones are folders; every
    /// extraction is reported on `started` and counted.
    struct Fake {
        gate: Arc<Gate>,
        started: Mutex<mpsc::Sender<String>>,
        calls: Arc<AtomicUsize>,
    }

    impl Extractor for Fake {
        type Bell = TestBell;
        type Thread = ();

        fn bell(&self) -> Result<TestBell, String> {
            Ok(TestBell::default())
        }

        fn enter(&self) -> Result<(), String> {
            Ok(())
        }

        fn extract(&self, path: &str, _size: u32) -> Result<Icon, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let _ = self.started.lock().unwrap().send(path.to_owned());
            if path.contains("slow") {
                self.gate.pass();
            }
            if path.contains("bad") {
                return Err("no icon".into());
            }
            Ok(Icon {
                png: path.as_bytes().to_vec(),
                is_dir: path.contains("folder"),
            })
        }
    }

    struct Harness {
        service: Service<Fake>,
        gate: Arc<Gate>,
        started: mpsc::Receiver<String>,
        calls: Arc<AtomicUsize>,
        answers: mpsc::Receiver<(String, u16, Vec<u8>)>,
        sender: mpsc::Sender<(String, u16, Vec<u8>)>,
    }

    impl Harness {
        fn new(limits: Limits) -> Self {
            let gate = Arc::new(Gate::default());
            let (started_tx, started) = mpsc::channel();
            let calls = Arc::new(AtomicUsize::new(0));
            let (sender, answers) = mpsc::channel();
            let fake = Fake {
                gate: Arc::clone(&gate),
                started: Mutex::new(started_tx),
                calls: Arc::clone(&calls),
            };
            Self {
                service: Service::start(fake, limits),
                gate,
                started,
                calls,
                answers,
                sender,
            }
        }

        /// Ask for the 40 px icon of a path; the answer arrives tagged.
        fn ask(&self, tag: &str, path: &str) {
            let sender = self.sender.clone();
            let tag = tag.to_owned();
            let wanted = Wanted {
                path: path.to_owned(),
                size: 40,
                key: Key::for_path(path, 0, 40),
            };
            self.service.submit(
                wanted,
                Box::new(move |answer| {
                    let (status, body) = match answer {
                        Ok(png) => (200, png.to_vec()),
                        Err(status) => (status.as_u16(), Vec::new()),
                    };
                    let _ = sender.send((tag, status, body));
                }),
            );
        }

        /// The answer already given, if any (for "answered at once").
        fn now(&self) -> Option<(String, u16)> {
            self.answers
                .try_recv()
                .ok()
                .map(|(tag, status, _)| (tag, status))
        }

        fn next(&self) -> (String, u16) {
            let (tag, status, _) = self.answers.recv_timeout(PATIENCE).expect("an answer");
            (tag, status)
        }

        fn started(&self) -> String {
            self.started.recv_timeout(PATIENCE).expect("an extraction")
        }

        fn abandoned(&self) -> usize {
            self.service.shared.lock().abandoned.len()
        }
    }

    const ROOMY: Limits = Limits {
        time_limit: Duration::from_secs(30),
        queue: 64,
        cache: 512,
        failed: 512,
        abandoned: 4,
    };

    #[test]
    fn icons_are_cached_and_failures_remembered() {
        let harness = Harness::new(ROOMY);
        harness.ask("first", "C:\\a.exe");
        assert_eq!(harness.next(), ("first".into(), 200));
        harness.ask("again", "C:\\a.exe");
        assert_eq!(harness.now(), Some(("again".into(), 200)));
        // Another file of a type already seen.
        harness.ask("txt", "C:\\one.txt");
        assert_eq!(harness.next(), ("txt".into(), 200));
        harness.ask("other txt", "D:\\two.TXT");
        let (_, status, body) = harness.answers.try_recv().unwrap();
        assert_eq!((status, body), (200, b"C:\\one.txt".to_vec()));

        harness.ask("bad", "C:\\bad.exe");
        assert_eq!(harness.next(), ("bad".into(), 404));
        harness.ask("bad again", "C:\\bad.exe");
        assert_eq!(harness.now(), Some(("bad again".into(), 404)));
        assert_eq!(harness.calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn a_folder_does_not_give_its_extension_an_icon() {
        let harness = Harness::new(ROOMY);
        harness.ask("folder", "C:\\folder.d");
        assert_eq!(harness.next(), ("folder".into(), 200));
        // Extracted anew, not answered with the folder's icon.
        harness.ask("file", "C:\\file.d");
        let (_, status, body) = harness.answers.recv_timeout(PATIENCE).unwrap();
        assert_eq!((status, body), (200, b"C:\\file.d".to_vec()));
    }

    #[test]
    fn the_queue_is_deduplicated_and_newest_first() {
        let harness = Harness::new(ROOMY);
        harness.ask("slow", "C:\\slow.exe");
        assert_eq!(harness.started(), "C:\\slow.exe");
        harness.ask("a", "C:\\a.exe");
        harness.ask("b", "C:\\b.exe");
        harness.ask("c", "C:\\c.exe");
        // Asked again: one extraction, and to the front.
        harness.ask("a2", "C:\\a.exe");
        // Asked while running: attaches to it.
        harness.ask("slow2", "C:\\slow.exe");
        assert_eq!(harness.now(), None);
        harness.gate.open();
        let order: Vec<String> = (0..3).map(|_| harness.started()).collect();
        assert_eq!(order, ["C:\\a.exe", "C:\\c.exe", "C:\\b.exe"]);
        let mut answered: Vec<(String, u16)> = (0..6).map(|_| harness.next()).collect();
        answered.sort();
        let expected: Vec<(String, u16)> = ["a", "a2", "b", "c", "slow", "slow2"]
            .iter()
            .map(|tag| (tag.to_string(), 200))
            .collect();
        assert_eq!(answered, expected);
        assert_eq!(harness.calls.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn a_full_queue_drops_its_oldest_request() {
        let harness = Harness::new(Limits { queue: 2, ..ROOMY });
        harness.ask("slow", "C:\\slow.exe");
        assert_eq!(harness.started(), "C:\\slow.exe");
        harness.ask("a", "C:\\a.exe");
        harness.ask("b", "C:\\b.exe");
        assert_eq!(harness.now(), None);
        harness.ask("c", "C:\\c.exe");
        assert_eq!(harness.now(), Some(("a".into(), 503)));
        harness.gate.open();
        assert_eq!(harness.started(), "C:\\c.exe");
        assert_eq!(harness.started(), "C:\\b.exe");
        let mut answered: Vec<(String, u16)> = (0..3).map(|_| harness.next()).collect();
        answered.sort();
        assert_eq!(
            answered,
            [("b".into(), 200), ("c".into(), 200), ("slow".into(), 200)]
        );
    }

    #[test]
    fn a_slow_extraction_is_given_up_and_not_retried() {
        let harness = Harness::new(Limits {
            time_limit: Duration::from_millis(200),
            ..ROOMY
        });
        harness.ask("slow", "C:\\slow.exe");
        assert_eq!(harness.started(), "C:\\slow.exe");
        harness.ask("next", "C:\\next.exe");
        // The slow one times out; a fresh worker serves the next one.
        assert_eq!(harness.next(), ("slow".into(), 504));
        assert_eq!(harness.next(), ("next".into(), 200));
        assert_eq!(harness.abandoned(), 1);
        harness.ask("slow again", "C:\\slow.exe");
        assert_eq!(harness.now(), Some(("slow again".into(), 404)));
        // The stuck worker returns, discards its result and exits.
        harness.gate.open();
        let deadline = Instant::now() + PATIENCE;
        while harness.abandoned() > 0 {
            assert!(
                Instant::now() < deadline,
                "the abandoned worker did not exit"
            );
            thread::sleep(Duration::from_millis(5));
        }
        harness.ask("still failed", "C:\\slow.exe");
        assert_eq!(harness.now(), Some(("still failed".into(), 404)));
        assert_eq!(harness.calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn at_the_cap_of_abandoned_workers_requests_are_refused_until_one_returns() {
        let harness = Harness::new(Limits {
            time_limit: Duration::from_millis(200),
            abandoned: 1,
            ..ROOMY
        });
        harness.ask("slow", "C:\\slow.exe");
        assert_eq!(harness.started(), "C:\\slow.exe");
        harness.ask("queued", "C:\\queued.exe");
        let mut answered = vec![harness.next(), harness.next()];
        answered.sort();
        assert_eq!(answered, [("queued".into(), 503), ("slow".into(), 504)]);
        harness.ask("refused", "C:\\other.exe");
        assert_eq!(harness.now(), Some(("refused".into(), 503)));
        // The stuck extraction returns: icons work again.
        harness.gate.open();
        let deadline = Instant::now() + PATIENCE;
        while harness.abandoned() > 0 {
            assert!(
                Instant::now() < deadline,
                "the abandoned worker did not exit"
            );
            thread::sleep(Duration::from_millis(5));
        }
        harness.ask("served", "C:\\other.exe");
        assert_eq!(harness.next(), ("served".into(), 200));
        // Refused requests were not remembered as failures: the queued one
        // can be served now.
        harness.ask("queued again", "C:\\queued.exe");
        assert_eq!(harness.next(), ("queued again".into(), 200));
    }

    #[test]
    fn stopping_answers_what_is_waiting() {
        let harness = Harness::new(ROOMY);
        harness.ask("slow", "C:\\slow.exe");
        assert_eq!(harness.started(), "C:\\slow.exe");
        harness.ask("queued", "C:\\queued.exe");
        let Harness {
            service,
            gate,
            answers,
            ..
        } = harness;
        drop(service);
        gate.open();
        let mut answered: Vec<(String, u16)> = (0..2)
            .map(|_| {
                let (tag, status, _) = answers.recv_timeout(PATIENCE).unwrap();
                (tag, status)
            })
            .collect();
        answered.sort();
        assert_eq!(answered, [("queued".into(), 503), ("slow".into(), 200)]);
    }

    #[test]
    fn the_shell_gives_notepad_its_icon() {
        let notepad = "C:\\Windows\\System32\\notepad.exe";
        if !Path::new(notepad).exists() {
            return;
        }
        let png = thread::spawn(move || {
            let _apartment = Apartment::enter().unwrap();
            shell_icon_png(notepad, 40)
        })
        .join()
        .unwrap()
        .unwrap();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let mut reader = png::Decoder::new(std::io::Cursor::new(&png))
            .read_info()
            .unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let frame = reader.next_frame(&mut pixels).unwrap();
        assert_eq!((frame.width, frame.height), (40, 40));
        assert_eq!(frame.color_type, png::ColorType::Rgba);
        let (pixels, _) = pixels[..frame.buffer_size()].as_chunks::<4>();
        assert!(pixels.iter().any(|pixel| pixel[3] > 0));
    }
}
