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
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn context() -> Context<'static> {
        Context {
            today: chrono::NaiveDate::from_ymd_opt(2026, 11, 19).unwrap(),
            home: Some("C:\\Users\\A"),
            fuzzy: true,
            limit: 50,
        }
    }

    /// The ranked request plain `query` sends.
    fn build_request(query: &str) -> SearchRequest {
        match plan(query_syntax::parse(query, &context(), false)) {
            Ok((request, _, _)) => request,
            Err(outcome) => panic!("{query:?}: {outcome:?}"),
        }
    }

    #[test]
    fn what_is_not_sent_has_its_outcome() {
        let outcome = |text: &str| plan(query_syntax::parse(text, &context(), false)).unwrap_err();
        assert_eq!(outcome(""), Outcome::Empty);
        assert_eq!(outcome(":typ"), Outcome::Empty);
        assert!(matches!(
            outcome("x :size >1XB y"),
            Outcome::Invalid {
                code: code::QUERY_INVALID,
                ..
            }
        ));
        // Filters that exclude each other: no rows, complete, and the note.
        let Outcome::Ok {
            entries,
            complete,
            conditions,
            ..
        } = outcome("x :kind image :type pdf")
        else {
            panic!();
        };
        assert!(entries.is_empty() && complete);
        assert_eq!(conditions[0].code, code::QUERY_EXTENSIONS_EXCLUDED);
        let (_, apps, notes) = plan(query_syntax::parse(
            "x :kind dir :kind file",
            &context(),
            false,
        ))
        .unwrap();
        assert!(apps);
        assert_eq!(notes[0].code, code::QUERY_FLAG_REPEATED);
    }

    /// The launcher's wildcard test is the core's: a fuzzy request is
    /// refused for exactly these characters.
    #[test]
    fn wildcards_are_the_cores() {
        let index = compass_core::SearchIndex::new(Vec::new());
        for character in ['*', '?', '[', '{'] {
            let mut request = build_request("abc");
            request.query = Some(format!("ab{character}c"));
            assert!(has_wildcard(request.query.as_deref().unwrap()));
            assert!(index.search(&request).is_err(), "{character}");
        }
        assert!(!has_wildcard("a]b}c"));
        assert!(index.search(&build_request("a]b}c")).is_ok());
    }

    /// The code and severity of a failure.
    fn kind(outcome: &Outcome) -> (&'static str, Severity) {
        match outcome {
            Outcome::Invalid { code, severity, .. }
            | Outcome::NotRunning { code, severity, .. }
            | Outcome::NotResponding { code, severity, .. }
            | Outcome::Failed { code, severity, .. } => (code, *severity),
            other => panic!("not a failure: {other:?}"),
        }
    }

    #[test]
    fn failures_are_told_apart_by_type_whatever_their_text() {
        let io = |kind| anyhow::Error::from(std::io::Error::from(kind));
        let missing = io(std::io::ErrorKind::NotFound).context("the pipe has vanished");
        assert!(matches!(failure(&missing), Outcome::NotRunning { .. }));
        assert_eq!(
            kind(&failure(&missing)),
            (code::SERVICE_NOT_RUNNING, Severity::Fatal)
        );
        let stalled = io(std::io::ErrorKind::TimedOut).context("anything at all");
        assert!(matches!(failure(&stalled), Outcome::NotResponding { .. }));
        assert_eq!(
            kind(&failure(&stalled)),
            (code::SERVICE_NOT_RESPONDING, Severity::Fatal)
        );
        // The words the client used to be recognised by mean nothing now.
        let worded = anyhow::anyhow!("the Compass service did not reply within 2 s");
        assert_eq!(
            kind(&failure(&worded)),
            (code::SERVICE_ERROR, Severity::Error)
        );
        let denied = io(std::io::ErrorKind::PermissionDenied);
        assert!(matches!(failure(&denied), Outcome::Failed { .. }));
        assert_eq!(
            kind(&failure(&denied)),
            (code::SERVICE_ERROR, Severity::Error)
        );
        assert_eq!(
            kind(&Outcome::invalid("bad filter".into())),
            (code::QUERY_INVALID, Severity::Error)
        );
        assert_eq!(
            kind(&Outcome::refused("owned by someone else".into())),
            (code::SERVICE_REFUSED, Severity::Fatal)
        );
    }

    #[test]
    fn a_reply_is_one_flat_object_tagged_with_its_status() {
        let reply = SearchReply {
            seq: 7,
            outcome: Outcome::Ok {
                entries: vec![Row {
                    path: r"C:\a\b.txt".into(),
                    name: "b.txt".into(),
                    is_dir: false,
                    attributes: 2,
                    modified: None,
                    app: false,
                }],
                complete: false,
                warnings: vec!["scanning".into()],
                indexing: true,
                conditions: vec![Condition::info(code::INDEX_LOADING, "scanning")],
            },
        };
        assert_eq!(
            serde_json::to_value(&reply).unwrap(),
            serde_json::json!({
                "seq": 7,
                "status": "ok",
                "entries": [{
                    "path": r"C:\a\b.txt", "name": "b.txt", "is_dir": false,
                    "attributes": 2, "modified": null
                }],
                "complete": false,
                "warnings": ["scanning"],
                "indexing": true,
                "conditions": [{
                    "severity": "info", "code": "index.loading", "message": "scanning",
                    "count": 1
                }],
            })
        );
        let reply = SearchReply {
            seq: 8,
            outcome: Outcome::not_running("no pipe".into()),
        };
        assert_eq!(
            serde_json::to_value(&reply).unwrap(),
            serde_json::json!({
                "seq": 8, "status": "not_running", "message": "no pipe",
                "severity": "fatal", "code": "service.not_running"
            })
        );
        let reply = SearchReply {
            seq: 9,
            outcome: Outcome::Empty,
        };
        assert_eq!(
            serde_json::to_value(&reply).unwrap(),
            serde_json::json!({ "seq": 9, "status": "empty" })
        );
    }

    // Merging the application catalog (issue #16).

    use crate::catalog::App;
    use compass_core::path_identity_key;

    const NOTEPAD_EXE: &str = "C:\\Program Files\\WindowsApps\\Microsoft.WindowsNotepad_11.2609.11.0_x64__8wekyb3d8bbwe\\Notepad\\Notepad.exe";
    const NOTEPAD_ALIAS: &str = "C:\\Users\\A\\AppData\\Local\\Microsoft\\WindowsApps\\notepad.exe";

    fn app(name: &str, launch_name: &str, keys: &[&str], duplicates: &[&str]) -> App {
        App {
            id: path_identity_key(launch_name),
            name: name.into(),
            launch_name: launch_name.into(),
            aumid: Some(launch_name.into()),
            packaged: launch_name.contains('!'),
            target: None,
            arguments: String::new(),
            keys: keys.iter().map(|key| (*key).to_owned()).collect(),
            duplicates: duplicates
                .iter()
                .map(|path| path_identity_key(path))
                .collect(),
        }
    }

    fn catalog() -> Catalog {
        Catalog::new(
            vec![
                app(
                    "Blocco note",
                    "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App",
                    &["Notepad"],
                    &[NOTEPAD_EXE, NOTEPAD_ALIAS],
                ),
                app(
                    "Terminale",
                    "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App",
                    &[],
                    &["C:\\Users\\A\\AppData\\Local\\Microsoft\\WindowsApps\\wt.exe"],
                ),
                app("Discord", "com.squirrel.Discord.Discord", &[], &[]),
                app("Google Chrome", "Chrome", &[], &[]),
                app("Impostazioni", "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel", &["settings", "SystemSettings"], &[]),
            ],
            Vec::new(),
        )
    }

    fn scorer(query: &str) -> Scorer {
        Scorer::new(&build_request(query)).unwrap()
    }

    fn file(path: &str) -> Row {
        Row {
            path: path.into(),
            name: path.rsplit('\\').next().unwrap().into(),
            is_dir: false,
            attributes: 0,
            modified: None,
            app: false,
        }
    }

    /// The rows as the service would rank them.
    fn service(query: &str, paths: &[&str]) -> Vec<Row> {
        let scorer = scorer(query);
        let mut rows: Vec<Row> = paths.iter().map(|path| file(path)).collect();
        rows.sort_by_key(|row| Reverse(scorer.score(&row.path, false, 0, None).unwrap()));
        rows
    }

    fn merged(query: &str, paths: &[&str], limit: usize) -> Vec<String> {
        merge(service(query, paths), &catalog(), &scorer(query), limit)
            .into_iter()
            .map(|row| {
                if row.app {
                    format!("app {}", row.name)
                } else {
                    row.path
                }
            })
            .collect()
    }

    #[test]
    fn an_app_takes_the_place_of_its_verified_duplicates_only() {
        let rows = merged(
            "notepad",
            &[
                "C:\\Windows\\System32\\notepad.exe",
                "C:\\Windows\\notepad.exe",
                NOTEPAD_ALIAS,
                NOTEPAD_EXE,
                "C:\\Users\\A\\Documents\\notepad tips.txt",
            ],
            50,
        );
        assert_eq!(
            rows,
            [
                "app Blocco note",
                "C:\\Windows\\notepad.exe",
                "C:\\Windows\\System32\\notepad.exe",
                "C:\\Users\\A\\Documents\\notepad tips.txt",
            ]
        );
    }

    #[test]
    fn an_app_row_launches_through_the_apps_folder() {
        let rows = merge(Vec::new(), &catalog(), &scorer("settings"), 50);
        assert_eq!(
            rows,
            [Row {
                path: "shell:AppsFolder\\windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel".into(),
                name: "Impostazioni".into(),
                is_dir: false,
                attributes: 0,
                modified: None,
                app: true,
            }]
        );
        assert_eq!(
            serde_json::to_value(&rows[0]).unwrap()["app"],
            serde_json::json!(true)
        );
    }

    #[test]
    fn an_app_found_only_through_a_duplicate_takes_its_place() {
        let rows = merged(
            "wt",
            &[
                "C:\\Users\\A\\AppData\\Local\\Microsoft\\WindowsApps\\wt.exe",
                "C:\\Projects\\wt-notes.txt",
            ],
            50,
        );
        assert_eq!(rows, ["app Terminale", "C:\\Projects\\wt-notes.txt"]);
    }

    #[test]
    fn files_without_evidence_stay_files() {
        let paths = [
            "C:\\Users\\A\\AppData\\Local\\Discord\\Update.exe",
            "C:\\Users\\A\\AppData\\Local\\slack\\Update.exe",
        ];
        let rows = merged("update", &paths, 50);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| !row.starts_with("app ")), "{rows:?}");
    }

    #[test]
    fn an_empty_catalog_changes_nothing() {
        let rows = service("notepad", &[NOTEPAD_ALIAS, "C:\\Windows\\notepad.exe"]);
        assert_eq!(
            merge(rows.clone(), &Catalog::default(), &scorer("notepad"), 50),
            rows
        );
    }

    #[test]
    fn the_rows_keep_their_order_and_the_limit_holds() {
        let paths = [
            "C:\\a\\note.txt",
            "C:\\a\\b\\notes.txt",
            "C:\\notepad-plus.exe",
            "C:\\x\\y\\z\\notebook.md",
            "C:\\Windows\\notepad.exe",
        ];
        let service_order: Vec<String> = service("note", &paths)
            .into_iter()
            .map(|row| row.path)
            .collect();
        let rows = merged("note", &paths, 50);
        let files: Vec<&String> = rows.iter().filter(|row| !row.starts_with("app ")).collect();
        assert_eq!(files, service_order.iter().collect::<Vec<_>>());
        assert!(rows.contains(&"app Blocco note".to_owned()), "{rows:?}");
        for limit in [0, 1, 3] {
            assert_eq!(merged("note", &paths, limit).len(), limit);
        }
    }

    #[test]
    fn a_typo_in_one_word_of_an_app_name_finds_it() {
        let apps = |query: &str| -> Vec<String> {
            merge(Vec::new(), &catalog(), &scorer(query), 50)
                .into_iter()
                .map(|row| row.name)
                .collect()
        };
        assert_eq!(apps("chorme"), ["Google Chrome"]);
        assert_eq!(apps("gogle"), ["Google Chrome"]);
        assert_eq!(apps("blocco ntoe"), ["Blocco note"]);
        // Short queries have no typos (ranked fuzzy starts at 3 characters).
        assert!(apps("hc").is_empty());
        assert!(apps("xyzzy").is_empty());
        let words_of = |name| words(name).collect::<Vec<_>>();
        assert_eq!(words_of("Visual Studio Code"), ["Visual", "Studio", "Code"]);
        assert!(words_of("Discord").is_empty());
        assert_eq!(words_of("Python 3.14"), ["Python", "3", "14"]);
    }

    #[test]
    fn file_searches_are_told_from_app_names() {
        for query in ["notepad.exe", "report.PDF", "node.js", "*.rs", "a?c"] {
            assert!(is_file_search(query), "{query}");
        }
        for query in [
            "notepad",
            "python 3.14",
            ".gitignore",
            "v1.2",
            "settings",
            "a. b",
        ] {
            assert!(!is_file_search(query), "{query}");
        }
    }

    /// A worker that records what it starts and holds each job until
    /// released.
    struct Held {
        searcher: Searcher,
        starts: mpsc::Receiver<String>,
        release: mpsc::Sender<()>,
        answers: mpsc::Receiver<Answer>,
    }

    fn held() -> Held {
        let (started, starts) = mpsc::channel::<String>();
        let (release, released) = mpsc::channel::<()>();
        let (delivered, answers) = mpsc::channel::<Answer>();
        let searcher = Searcher::with(
            move |job| {
                let answer = match job {
                    Job::Search { seq, text, .. } => {
                        started.send(text.clone()).unwrap();
                        Answer::Search(SearchReply {
                            seq,
                            outcome: Outcome::invalid(text),
                        })
                    }
                    Job::Probe { seq } => {
                        started.send(format!("probe {seq}")).unwrap();
                        Answer::Service(ServiceReply {
                            seq,
                            state: ServiceState::Ok,
                        })
                    }
                };
                released.recv().unwrap();
                answer
            },
            move |answer| delivered.send(answer).unwrap(),
        )
        .unwrap();
        Held {
            searcher,
            starts,
            release,
            answers,
        }
    }

    const WAIT: Duration = Duration::from_secs(10);

    fn search_seq(answer: Answer) -> (u64, Outcome) {
        match answer {
            Answer::Search(reply) => (reply.seq, reply.outcome),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn only_the_newest_waiting_request_is_run() {
        let held = held();
        held.searcher.submit(1, "d".into(), false);
        assert_eq!(held.starts.recv_timeout(WAIT).unwrap(), "d");
        // Typed while the first is with the service: only the last waits.
        held.searcher.submit(2, "di".into(), false);
        held.searcher.submit(3, "dis".into(), false);
        held.release.send(()).unwrap();
        assert_eq!(search_seq(held.answers.recv_timeout(WAIT).unwrap()).0, 1);
        assert_eq!(held.starts.recv_timeout(WAIT).unwrap(), "dis");
        held.release.send(()).unwrap();
        assert_eq!(
            search_seq(held.answers.recv_timeout(WAIT).unwrap()),
            (3, Outcome::invalid("dis".into()))
        );
        // Nothing ran for the request that was overtaken.
        assert!(held.starts.try_recv().is_err());
        assert!(held.answers.try_recv().is_err());
    }

    #[test]
    fn a_newer_probe_replaces_an_older_waiting_one() {
        let held = held();
        held.searcher.probe(1);
        assert_eq!(held.starts.recv_timeout(WAIT).unwrap(), "probe 1");
        held.searcher.probe(2);
        held.searcher.probe(3);
        held.release.send(()).unwrap();
        assert!(matches!(
            held.answers.recv_timeout(WAIT).unwrap(),
            Answer::Service(ServiceReply { seq: 1, .. })
        ));
        assert_eq!(held.starts.recv_timeout(WAIT).unwrap(), "probe 3");
        held.release.send(()).unwrap();
        assert!(matches!(
            held.answers.recv_timeout(WAIT).unwrap(),
            Answer::Service(ServiceReply { seq: 3, .. })
        ));
        assert!(held.starts.try_recv().is_err());
        assert!(held.answers.try_recv().is_err());
    }

    #[test]
    fn a_waiting_search_runs_before_a_waiting_probe() {
        let held = held();
        held.searcher.submit(1, "first".into(), false);
        assert_eq!(held.starts.recv_timeout(WAIT).unwrap(), "first");
        // The probe came first, the search second: the search still goes
        // first, then the probe, and a search and a probe do not replace
        // each other.
        held.searcher.probe(2);
        held.searcher.submit(3, "second".into(), false);
        held.release.send(()).unwrap();
        assert_eq!(held.starts.recv_timeout(WAIT).unwrap(), "second");
        held.release.send(()).unwrap();
        assert_eq!(held.starts.recv_timeout(WAIT).unwrap(), "probe 2");
        held.release.send(()).unwrap();
        let seqs: Vec<u64> = (0..3)
            .map(|_| match held.answers.recv_timeout(WAIT).unwrap() {
                Answer::Search(reply) => reply.seq,
                Answer::Service(reply) => reply.seq,
            })
            .collect();
        assert_eq!(seqs, [1, 3, 2]);
    }

    #[test]
    fn a_probe_tells_unreachable_from_answering_by_error_type() {
        let io = |kind| anyhow::Error::from(std::io::Error::from(kind));
        let down = |code, error: anyhow::Error| {
            let state = classify(&Err(error));
            let ServiceState::Down {
                severity,
                code: found,
                ..
            } = state
            else {
                panic!("{state:?}");
            };
            assert_eq!((severity, found), (Severity::Fatal, code));
        };
        down(
            code::SERVICE_NOT_RUNNING,
            io(std::io::ErrorKind::NotFound).context("anything"),
        );
        down(
            code::SERVICE_NOT_RESPONDING,
            io(std::io::ErrorKind::TimedOut).context("the pipe has vanished"),
        );
        // Any reply is an answer, an error reply too.
        assert_eq!(classify(&Ok(Reply::Error("busy".into()))), ServiceState::Ok);
        // Not known to be unreachable, whatever the words: a search will
        // report its own error.
        assert_eq!(
            classify(&Err(io(std::io::ErrorKind::PermissionDenied))),
            ServiceState::Ok
        );
        assert_eq!(
            classify(&Err(anyhow::anyhow!("the Compass service is not running"))),
            ServiceState::Ok
        );
    }

    #[test]
    fn a_service_reply_is_one_flat_object_tagged_with_its_state() {
        let up = ServiceReply {
            seq: 4,
            state: ServiceState::Ok,
        };
        assert_eq!(
            serde_json::to_value(&up).unwrap(),
            serde_json::json!({ "seq": 4, "state": "ok" })
        );
        let down = ServiceReply {
            seq: 5,
            state: ServiceState::Down {
                severity: Severity::Fatal,
                code: code::SERVICE_NOT_RESPONDING,
                message: "late".into(),
            },
        };
        assert_eq!(
            serde_json::to_value(&down).unwrap(),
            serde_json::json!({
                "seq": 5, "state": "down", "severity": "fatal",
                "code": "service.not_responding", "message": "late"
            })
        );
    }
}
