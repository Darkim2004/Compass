use crate::catalog::Catalog;
use crate::query_syntax::{self, Context, Plan};
use compass_core::condition::code;
use compass_core::{Condition, Entry, Scorer, SearchRequest, Severity};
use compass_service::{Reply, Request, Unreachable};
use serde::Serialize;
use std::cmp::Reverse;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

pub const APPS_FOLDER: &str = "shell:AppsFolder\\";
const START_MENU: &str = "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs";

const REPLY_DEADLINE: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(rename = "Entry"))]
pub struct Row {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub attributes: u32,
    pub modified: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub app: bool,
}

impl From<Entry> for Row {
    fn from(entry: Entry) -> Self {
        Self {
            path: entry.path,
            name: entry.name,
            is_dir: entry.is_dir,
            attributes: entry.attributes,
            modified: entry.modified,
            app: false,
        }
    }
}

pub(crate) fn is_file_search(query: &str) -> bool {
    has_wildcard(query)
        || query.rsplit_once('.').is_some_and(|(stem, extension)| {
            !stem.trim().is_empty()
                && (1..=10).contains(&extension.len())
                && extension
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric())
                && extension
                    .chars()
                    .any(|character| character.is_ascii_alphabetic())
        })
}

fn words(name: &str) -> impl Iterator<Item = &str> {
    let mut words: Vec<&str> = name
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    if words.len() < 2 {
        words.clear();
    }
    words.into_iter()
}

pub fn merge(rows: Vec<Row>, catalog: &Catalog, scorer: &Scorer, limit: usize) -> Vec<Row> {
    if catalog.apps.is_empty() {
        return rows;
    }
    // Never increasing, so the service's order is kept even where the time
    // of scoring moved a recency bonus by a point.
    let mut previous = i32::MAX;
    let rows: Vec<(i32, Row, Option<usize>)> = rows
        .into_iter()
        .map(|row| {
            let score = scorer
                .score(
                    &row.path,
                    &row.name,
                    row.is_dir,
                    row.attributes,
                    row.modified,
                )
                .unwrap_or(previous)
                .min(previous);
            previous = score;
            let app = if row.is_dir {
                None
            } else {
                catalog.index_of(&row.path)
            };
            (score, row, app)
        })
        .collect();

    let mut apps: HashMap<usize, i32> = HashMap::new();
    for (index, app) in catalog.apps.iter().enumerate() {
        let score_name = |name: &str| {
            let name = format!("{}.lnk", name.replace(['\\', '/'], " "));
            scorer.score(&format!("{START_MENU}\\{name}"), &name, false, 0, None)
        };
        let names = std::iter::once(&app.name).chain(&app.keys);
        let score = names
            .filter_map(|name| score_name(name))
            .max()
            .or_else(|| words(&app.name).filter_map(score_name).max());
        if let Some(score) = score {
            apps.insert(index, score);
        }
    }
    for (score, _, app) in &rows {
        if let Some(index) = app {
            let best = apps.entry(*index).or_insert(*score);
            *best = (*best).max(*score);
        }
    }

    enum Item {
        App(usize),
        Row(Row),
    }
    type Order = (Reverse<i32>, u8, usize, usize);
    let mut items: Vec<(Order, Item)> = apps
        .iter()
        .map(|(&index, &score)| {
            let length = catalog.apps[index].name.chars().count();
            ((Reverse(score), 0, length, index), Item::App(index))
        })
        .collect();
    items.extend(
        rows.into_iter()
            .enumerate()
            .filter(|(_, (_, _, app))| app.is_none_or(|index| !apps.contains_key(&index)))
            .map(|(order, (score, row, _))| ((Reverse(score), 1, order, 0), Item::Row(row))),
    );
    items.sort_by_key(|(order, _)| *order);
    items
        .into_iter()
        .take(limit)
        .map(|(_, item)| match item {
            Item::Row(row) => row,
            Item::App(index) => {
                let app = &catalog.apps[index];
                Row {
                    path: format!("{APPS_FOLDER}{}", app.launch_name),
                    name: app.name.clone(),
                    is_dir: false,
                    attributes: 0,
                    modified: None,
                    app: true,
                }
            }
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Outcome {
    Ok {
        entries: Vec<Row>,
        complete: bool,
        warnings: Vec<String>,
        indexing: bool,
        conditions: Vec<Condition>,
    },
    Empty,
    Invalid {
        message: String,
        severity: Severity,
        code: &'static str,
    },
    NotRunning {
        message: String,
        severity: Severity,
        code: &'static str,
    },
    NotResponding {
        message: String,
        severity: Severity,
        code: &'static str,
    },
    Failed {
        message: String,
        severity: Severity,
        code: &'static str,
    },
}

impl Outcome {
    pub fn invalid(message: String) -> Self {
        Outcome::Invalid {
            message,
            severity: Severity::Error,
            code: code::QUERY_INVALID,
        }
    }

    pub fn not_running(message: String) -> Self {
        Outcome::NotRunning {
            message,
            severity: Severity::Fatal,
            code: code::SERVICE_NOT_RUNNING,
        }
    }

    pub fn not_responding(message: String) -> Self {
        Outcome::NotResponding {
            message,
            severity: Severity::Fatal,
            code: code::SERVICE_NOT_RESPONDING,
        }
    }

    pub fn refused(message: String) -> Self {
        Outcome::Failed {
            message,
            severity: Severity::Fatal,
            code: code::SERVICE_REFUSED,
        }
    }

    pub fn failed(message: String) -> Self {
        Outcome::Failed {
            message,
            severity: Severity::Error,
            code: code::SERVICE_ERROR,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SearchReply {
    pub seq: u64,
    pub generation: u64,
    #[serde(flatten)]
    pub outcome: Outcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    pub limit: usize,
    pub fuzzy: bool,
    pub multi_word: bool,
}

pub struct LiveOptions {
    current: Mutex<(Options, u64)>,
}

impl LiveOptions {
    pub fn new(options: Options) -> Self {
        Self {
            current: Mutex::new((options, 0)),
        }
    }

    pub fn get(&self) -> (Options, u64) {
        *self.current.lock().unwrap_or_else(|lock| lock.into_inner())
    }

    pub fn update(&self, change: impl FnOnce(&mut Options)) -> Option<u64> {
        let mut current = self.current.lock().unwrap_or_else(|lock| lock.into_inner());
        let (options, generation) = &mut *current;
        let before = *options;
        change(options);
        if *options == before {
            return None;
        }
        *generation += 1;
        Some(*generation)
    }
}

pub fn home() -> Option<String> {
    std::env::home_dir().and_then(|home| home.into_os_string().into_string().ok())
}

impl Options {
    pub fn context<'a>(&self, home: Option<&'a str>) -> Context<'a> {
        Context {
            today: chrono::Local::now().date_naive(),
            home,
            fuzzy: self.fuzzy,
            multi_word: self.multi_word,
            limit: self.limit,
        }
    }
}

fn has_wildcard(query: &str) -> bool {
    query
        .chars()
        .any(|character| matches!(character, '*' | '?' | '[' | '{'))
}

fn plan(parsed: query_syntax::Parsed) -> Result<(SearchRequest, bool, Vec<Condition>), Outcome> {
    match parsed.plan {
        Plan::Nothing => Err(Outcome::Empty),
        Plan::Invalid(message) => Err(Outcome::invalid(message)),
        Plan::NoMatch => Err(Outcome::Ok {
            entries: Vec::new(),
            complete: true,
            warnings: Vec::new(),
            indexing: false,
            conditions: parsed.notes,
        }),
        Plan::Search { request, apps } => Ok((*request, apps, parsed.notes)),
    }
}

pub(crate) fn run(
    text: &str,
    settled: bool,
    options: Options,
    catalog: &Catalog,
    service: &mut ServiceLog,
) -> Outcome {
    let home = home();
    let parsed = query_syntax::parse(text, &options.context(home.as_deref()), settled);
    let (request, apps, notes) = match plan(parsed) {
        Ok(planned) => planned,
        Err(outcome) => return outcome,
    };
    let limit = options.limit;
    let scorer = if apps {
        Scorer::new(&request).ok()
    } else {
        None
    };
    let request = Request::Search(Box::new(request));
    let reply = compass_service::request_with_timeout(request, REPLY_DEADLINE);
    service.observe(&reply);
    match reply {
        Ok(Reply::Search(response)) => {
            let mut conditions = response.conditions();
            conditions.extend(notes);
            let rows = response.entries.into_iter().map(Row::from).collect();
            Outcome::Ok {
                entries: match &scorer {
                    Some(scorer) => merge(rows, catalog, scorer, limit),
                    None => rows,
                },
                complete: response.complete,
                warnings: response.warnings,
                indexing: response.indexing,
                conditions,
            }
        }
        Ok(Reply::Error(message)) => Outcome::failed(message),
        Ok(_) => Outcome::failed("unexpected reply from the Compass service".into()),
        Err(error) => failure(&error),
    }
}

fn failure(error: &anyhow::Error) -> Outcome {
    let message = format!("{error:#}");
    match compass_service::unreachable(error) {
        Some(Unreachable::NotRunning) => Outcome::not_running(message),
        Some(Unreachable::NotResponding) => Outcome::not_responding(message),
        Some(Unreachable::Refused) => Outcome::refused(message),
        None => Outcome::failed(message),
    }
}

#[derive(Default)]
pub(crate) struct ServiceLog {
    last: Option<&'static str>,
}

impl ServiceLog {
    fn observe(&mut self, reply: &anyhow::Result<Reply>) {
        let (state, severity, message) = match reply {
            Ok(_) => ("answers", Severity::Info, None),
            Err(error) => {
                let message = format!("{error:#}");
                match compass_service::unreachable(error) {
                    Some(Unreachable::NotRunning) => {
                        (code::SERVICE_NOT_RUNNING, Severity::Fatal, Some(message))
                    }
                    Some(Unreachable::NotResponding) => {
                        (code::SERVICE_NOT_RESPONDING, Severity::Fatal, Some(message))
                    }
                    Some(Unreachable::Refused) => {
                        (code::SERVICE_REFUSED, Severity::Fatal, Some(message))
                    }
                    None => (code::SERVICE_ERROR, Severity::Error, Some(message)),
                }
            }
        };
        if self.last == Some(state) {
            return;
        }
        self.last = Some(state);
        match message {
            None => compass_log::info("the Compass service answers"),
            Some(message) => compass_log::write(severity, Some(state), &message),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ServiceState {
    Ok,
    Down {
        severity: Severity,
        code: &'static str,
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS), ts(rename = "ServiceProbe"))]
pub struct ServiceReply {
    pub seq: u64,
    #[serde(flatten)]
    pub state: ServiceState,
}

fn classify(reply: &anyhow::Result<Reply>) -> ServiceState {
    let Err(error) = reply else {
        return ServiceState::Ok;
    };
    let code = match compass_service::unreachable(error) {
        Some(Unreachable::NotRunning) => code::SERVICE_NOT_RUNNING,
        Some(Unreachable::NotResponding) => code::SERVICE_NOT_RESPONDING,
        Some(Unreachable::Refused) => code::SERVICE_REFUSED,
        None => return ServiceState::Ok,
    };
    ServiceState::Down {
        severity: Severity::Fatal,
        code,
        message: format!("{error:#}"),
    }
}

fn probe(seq: u64, service: &mut ServiceLog) -> ServiceReply {
    let reply = compass_service::request_with_timeout(Request::Status, REPLY_DEADLINE);
    service.observe(&reply);
    ServiceReply {
        seq,
        state: classify(&reply),
    }
}

#[derive(Debug)]
enum Job {
    Search {
        seq: u64,
        text: String,
        settled: bool,
    },
    Probe {
        seq: u64,
    },
}

#[derive(Debug)]
pub enum Answer {
    Search(SearchReply),
    Service(ServiceReply),
}

#[derive(Default)]
struct Waiting {
    search: Option<Job>,
    probe: Option<Job>,
}

impl Waiting {
    fn take(&mut self) -> Option<Job> {
        self.search.take().or_else(|| self.probe.take())
    }
}

type Slot = Arc<(Mutex<Waiting>, Condvar)>;

pub struct Searcher {
    slot: Slot,
}

impl Searcher {
    pub fn start(
        options: Arc<LiveOptions>,
        catalog: impl Fn() -> Arc<Catalog> + Send + 'static,
        deliver: impl Fn(Answer) + Send + 'static,
    ) -> std::io::Result<Self> {
        let mut service = ServiceLog::default();
        Self::with(
            move |job| match job {
                Job::Search { seq, text, settled } => {
                    let (options, generation) = options.get();
                    Answer::Search(SearchReply {
                        seq,
                        generation,
                        outcome: run(&text, settled, options, &catalog(), &mut service),
                    })
                }
                Job::Probe { seq } => Answer::Service(probe(seq, &mut service)),
            },
            deliver,
        )
    }

    fn with(
        mut work: impl FnMut(Job) -> Answer + Send + 'static,
        deliver: impl Fn(Answer) + Send + 'static,
    ) -> std::io::Result<Self> {
        let slot: Slot = Arc::default();
        let worker = Arc::clone(&slot);
        std::thread::Builder::new()
            .name("search".into())
            .spawn(move || loop {
                let job = {
                    let (waiting, arrived) = &*worker;
                    let mut waiting = waiting.lock().unwrap_or_else(|lock| lock.into_inner());
                    loop {
                        if let Some(job) = waiting.take() {
                            break job;
                        }
                        waiting = arrived
                            .wait(waiting)
                            .unwrap_or_else(|lock| lock.into_inner());
                    }
                };
                deliver(work(job));
            })?;
        Ok(Self { slot })
    }

    pub fn submit(&self, seq: u64, text: String, settled: bool) {
        self.put(|waiting| waiting.search = Some(Job::Search { seq, text, settled }));
    }

    pub fn probe(&self, seq: u64) {
        self.put(|waiting| waiting.probe = Some(Job::Probe { seq }));
    }

    fn put(&self, set: impl FnOnce(&mut Waiting)) {
        let (waiting, arrived) = &*self.slot;
        set(&mut waiting.lock().unwrap_or_else(|lock| lock.into_inner()));
        arrived.notify_one();
    }
}

#[cfg(test)]
mod tests;
