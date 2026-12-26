use crate::catalog;
use crate::platform::icons::{self, Shell};
use crate::platform::settings_pages::{symbols_file, Loaded as WindowsSettingsLoader};
use crate::windows_settings::id_of;
use compass_core::PathRule;
use std::collections::{BTreeMap, HashMap};
use std::hash::Hash;
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;
use tauri::http::{header, Method, Request, Response, StatusCode};
use tauri::UriSchemeResponder;

pub mod workers;

use workers::Service;

const LIMITS: Limits = Limits {
    time_limit: Duration::from_millis(1500),
    queue: 64,
    cache: 512,
    failed: 1024,
    abandoned: 4,
};

const SYMBOLS_ROUTE: &str = "/windows-settings-symbols.ttf";

const SIZES: RangeInclusive<u32> = 16..=256;

const OWN_ICON_EXTENSIONS: [&str; 8] =
    ["exe", "lnk", "url", "appref-ms", "ico", "msi", "cpl", "scr"];

pub struct Icons {
    service: Service<Shell>,
}

impl Icons {
    pub fn new(windows_settings: Arc<WindowsSettingsLoader>) -> Self {
        Self {
            service: Service::start(Shell { windows_settings }, LIMITS),
        }
    }

    pub fn handle(&self, request: Request<Vec<u8>>, responder: UriSchemeResponder) {
        if request.uri().path() == SYMBOLS_ROUTE {
            tauri::async_runtime::spawn_blocking(move || responder.respond(symbols()));
            return;
        }
        match parse(&request) {
            Ok(wanted) => self.service.submit(
                wanted,
                Box::new(move |answer| responder.respond(response(answer))),
            ),
            Err(status) => responder.respond(response(Err(status))),
        }
    }
}

type Answer = Result<Arc<[u8]>, StatusCode>;

type Sink = Box<dyn FnOnce(Answer) + Send>;

fn symbols() -> Response<Vec<u8>> {
    let font = symbols_file().and_then(|file| std::fs::read(file).ok());
    file_response(font.ok_or(StatusCode::NOT_FOUND), "font/ttf")
}

fn response(answer: Answer) -> Response<Vec<u8>> {
    file_response(answer.map(|png| png.to_vec()), "image/png")
}

fn file_response(
    answer: Result<Vec<u8>, StatusCode>,
    content_type: &'static str,
) -> Response<Vec<u8>> {
    let builder = Response::builder().header(header::ACCESS_CONTROL_ALLOW_ORIGIN, "*");
    match answer {
        Ok(bytes) => builder
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, content_type)
            .body(bytes),
        Err(status) => builder.status(status).body(Vec::new()),
    }
    .expect("a status and fixed headers make a valid response")
}

#[derive(Clone, Copy, Debug)]
struct Limits {
    time_limit: Duration,
    queue: usize,
    cache: usize,
    failed: usize,
    abandoned: usize,
}

#[derive(Debug)]
struct Wanted {
    path: String,
    size: u32,
    key: Key,
}

fn parse(request: &Request<Vec<u8>>) -> Result<Wanted, StatusCode> {
    if request.method() != Method::GET {
        return Err(StatusCode::METHOD_NOT_ALLOWED);
    }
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
        .and_then(|path| icons::accepted(&path))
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

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    subject: Subject,
    size: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Subject {
    Item { path: String, version: i64 },
    Extension(String),
    NoExtension,
    Folder,
}

impl Key {
    fn for_path(path: &str, version: i64, size: u32) -> Self {
        let item = || Subject::Item {
            path: match PathRule::NATIVE {
                PathRule::Folded => path.to_lowercase(),
                PathRule::Exact => path.to_owned(),
            },
            version,
        };
        let subject = if is_drive_root(path) || is_shell_item(path) {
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

    fn is_type(&self) -> bool {
        matches!(self.subject, Subject::Extension(_) | Subject::NoExtension)
    }
}

pub fn is_shell_item(path: &str) -> bool {
    catalog::is_app(path) || id_of(path).is_some()
}

fn is_drive_root(path: &str) -> bool {
    matches!(path.as_bytes(), [letter, b':', b'\\'] if letter.is_ascii_alphabetic())
}

struct Lru<K, V> {
    capacity: usize,
    entries: HashMap<K, (V, u64)>,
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

    fn get(&mut self, key: &K) -> Option<&V> {
        self.clock += 1;
        let (value, used) = self.entries.get_mut(key)?;
        self.order.remove(used);
        *used = self.clock;
        self.order.insert(self.clock, key.clone());
        Some(value)
    }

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

#[cfg(test)]
mod tests;
