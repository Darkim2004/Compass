//! Searching from the window: the page's text becomes a ranked request to
//! the service, and the answer goes back to the page as an event.
//!
//! One worker thread sends the requests, one at a time. While it waits for
//! a reply only the newest request is kept: typing ahead of the service
//! costs one search, not one per keystroke, and a request overtaken while
//! waiting is never answered (the page ignores stale answers anyway). The
//! page's probe of whether the service answers (issue #21) goes through the
//! same worker, one waiting at most, and never ahead of a search.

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

/// How an app row's path starts: it is launched through the Shell's app
/// list, `shell:AppsFolder\<launch name>`.
pub const APPS_FOLDER: &str = "shell:AppsFolder\\";
/// Where an app is scored as if its shortcut were: the machine's Start Menu.
/// An app then ranks exactly as its Start Menu shortcut would.
const START_MENU: &str = "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs";

/// The whole budget of one request: waiting for a pipe instance, sending
/// and reading the reply. Past it the page shows "not responding" and the
/// next request is tried.
const REPLY_DEADLINE: Duration = Duration::from_secs(2);

/// What the page shows of an entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Row {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub attributes: u32,
    pub modified: Option<i64>,
    /// An application from the catalog (issue #16): `path` is
    /// `shell:AppsFolder\<launch name>` and `name` its display name.
    /// Serialized only when true.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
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

/// Whether the query asks for files rather than apps: a wildcard, or a
/// name with an extension (`notepad.exe`; an extension has a letter, so
/// `python 3.14` is not one). Such text drops the apps
/// (`query_syntax::shows_apps`, issue #64).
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

/// The words of a name with more than one: runs of letters and digits.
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

/// The service's `rows` with the catalog's apps merged in (issue #16), at
/// most `limit`. Only for a search whose filters keep apps (the plan's
/// `apps`, issue #64).
///
/// Every row is scored with the core's ranking (`Scorer`). An app scores
/// as its Start Menu shortcut would, by its name or any of its keys, and at
/// least as well as any of its duplicates among the rows. A row that
/// verifiably is an app shown is dropped: the app takes its place. The
/// rows keep the service's order among themselves; an app comes before a
/// row with the same score.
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
                .score(&row.path, row.is_dir, row.attributes, row.modified)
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
            let name = name.replace(['\\', '/'], " ");
            scorer.score(&format!("{START_MENU}\\{name}.lnk"), false, 0, None)
        };
        let names = std::iter::once(&app.name).chain(&app.keys);
        let score = names.filter_map(|name| score_name(name)).max().or_else(|| {
            // A typo in one word of a longer name: `chorme` for "Google
            // Chrome", too far from the whole name. Only when the whole name
            // does not match, so a word can match only by a typo (a word
            // containing the query would make the name contain it), never
            // lifting a prefix or substring match.
            words(&app.name).filter_map(score_name).max()
        });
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
    /// Score first; then an app before a row; then shorter app names, or
    /// the service's order.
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

/// How a search ended. Each failure has the severity and code of the
/// condition it is (issue #20), so that the page decides from those and
/// never from `message`, which is for people.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Outcome {
    Ok {
        entries: Vec<Row>,
        complete: bool,
        warnings: Vec<String>,
        /// The service is still indexing: the page asks again within a
        /// second rather than backing off as it does under a lasting
        /// warning (issue #5).
        indexing: bool,
        /// The service's conditions (one legacy warning per message from
        /// an older service).
        conditions: Vec<Condition>,
    },
    /// Nothing to search for; nothing was sent.
    Empty,
    /// Refused before sending (`query.invalid`, an error).
    Invalid {
        message: String,
        severity: Severity,
        code: &'static str,
    },
    /// The service's pipe does not exist (`service.not_running`, fatal).
    NotRunning {
        message: String,
        severity: Severity,
        code: &'static str,
    },
    /// No reply within `REPLY_DEADLINE` (`service.not_responding`, fatal).
    NotResponding {
        message: String,
        severity: Severity,
        code: &'static str,
    },
    /// Any other failure: the pipe is not the service's
    /// (`service.refused`, fatal), or the service's own errors and any
    /// other (`service.error`, an error).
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

/// The answer to the page's request number `seq`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SearchReply {
    pub seq: u64,
    #[serde(flatten)]
    pub outcome: Outcome,
}

/// The launcher's settings for a search, as the parser takes them.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    pub limit: usize,
    pub fuzzy: bool,
}

/// The profile folder, for `~`.
pub fn home() -> Option<String> {
    std::env::home_dir().and_then(|home| home.into_os_string().into_string().ok())
}

impl Options {
    /// The parser's context now: today's local date and the profile folder.
    pub fn context<'a>(&self, home: Option<&'a str>) -> Context<'a> {
        Context {
            today: chrono::Local::now().date_naive(),
            home,
            fuzzy: self.fuzzy,
            limit: self.limit,
        }
    }
}

/// The characters that make a query a wildcard pattern in the core
/// (`contains_glob_meta` there; the tests check the two agree).
fn has_wildcard(query: &str) -> bool {
    query
        .chars()
        .any(|character| matches!(character, '*' | '?' | '[' | '{'))
}

/// What `text` plans without contacting the service: `Err` with the
/// outcome when nothing is sent (nothing to search for, an invalid value,
/// or filters that exclude each other), else the request and whether apps
/// are merged. The parser has validated the request as the service would.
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

/// Parse, send one search, then merge the catalog's apps into the answer
/// when its filters keep them. `settled`: the user paused, so the word being
/// typed counts as finished (`query_syntax`).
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
    // Without the service nothing answers, apps included: the page shows
    // the failure (issue #21).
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

/// Tell a missing pipe, a silent service and a pipe that is not the
/// service's from every other failure, by the error's type (never its
/// text).
fn failure(error: &anyhow::Error) -> Outcome {
    let message = format!("{error:#}");
    match compass_service::unreachable(error) {
        Some(Unreachable::NotRunning) => Outcome::not_running(message),
        Some(Unreachable::NotResponding) => Outcome::not_responding(message),
        Some(Unreachable::Refused) => Outcome::refused(message),
        None => Outcome::failed(message),
    }
}

/// Logs each change of whether the service answers: the launcher's log
/// says when it lost the service and why, without a line per keystroke.
/// Nothing typed is logged: an error the service returns for a request may
/// quote the query, so it only counts as an answer.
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

/// Whether the service can be reached, as the probe found it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ServiceState {
    /// The service answered (or failed in a way that does not say it is
    /// unreachable: a search reports its own error).
    Ok,
    /// Fatal: the service cannot be reached, and why. `code` is what the
    /// page decides from, never `message`.
    Down {
        severity: Severity,
        code: &'static str,
        message: String,
    },
}

/// The answer to the page's probe number `seq`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ServiceReply {
    pub seq: u64,
    #[serde(flatten)]
    pub state: ServiceState,
}

/// What a `Request::Status` reply says of reachability, by the error's type
/// (never its text). Any reply, `Reply::Error` included, means the service
/// answered.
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

/// Ask the service for its status, only to know whether it answers.
fn probe(seq: u64, service: &mut ServiceLog) -> ServiceReply {
    let reply = compass_service::request_with_timeout(Request::Status, REPLY_DEADLINE);
    service.observe(&reply);
    ServiceReply {
        seq,
        state: classify(&reply),
    }
}

/// What the worker is asked to do.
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

/// What the worker delivers: one event per kind of job.
#[derive(Debug)]
pub enum Answer {
    Search(SearchReply),
    Service(ServiceReply),
}

/// The newest search and the newest probe not yet started.
#[derive(Default)]
struct Waiting {
    search: Option<Job>,
    probe: Option<Job>,
}

impl Waiting {
    /// A search first: a probe never overtakes one.
    fn take(&mut self) -> Option<Job> {
        self.search.take().or_else(|| self.probe.take())
    }
}

/// The waiting jobs, and the signal that one arrived.
type Slot = Arc<(Mutex<Waiting>, Condvar)>;

/// Hands the page's searches and probes to the worker thread.
pub struct Searcher {
    slot: Slot,
}

impl Searcher {
    /// Start the worker. `catalog` gives the application catalog as it is
    /// when a reply arrives; `deliver` is called on the worker with each
    /// answer.
    pub fn start(
        options: Options,
        catalog: impl Fn() -> Arc<Catalog> + Send + 'static,
        deliver: impl Fn(Answer) + Send + 'static,
    ) -> std::io::Result<Self> {
        let mut service = ServiceLog::default();
        Self::with(
            move |job| match job {
                Job::Search { seq, text, settled } => Answer::Search(SearchReply {
                    seq,
                    outcome: run(&text, settled, options, &catalog(), &mut service),
                }),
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
        // The worker lives as long as the process, like the window.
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

    /// Search for `text`; a search still waiting for the worker is replaced
    /// and never answered.
    pub fn submit(&self, seq: u64, text: String, settled: bool) {
        self.put(|waiting| waiting.search = Some(Job::Search { seq, text, settled }));
    }

    /// Ask whether the service answers; the answer is a `ServiceReply`. A
    /// probe still waiting is replaced and never answered.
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
