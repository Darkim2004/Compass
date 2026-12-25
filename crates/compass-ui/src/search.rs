use crate::catalog::Catalog;
use crate::frecency;
use crate::opened::{self, Item, Snapshot, Weight};
use crate::query_syntax::{self, Context, Plan};
use crate::windows_settings::{Kind, WindowsSetting, WindowsSettings};
use compass_core::condition::code;
use compass_core::{
    fold, native, path_identity_key, Condition, Entry, Scorer, SearchRequest, Severity, CLASS_STEP,
    MIN_CLASS_GAP,
};
use compass_service::{Reply, Request, Unreachable};
use serde::Serialize;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

pub const APPS_FOLDER: &str = "shell:AppsFolder\\";
const START_MENU: &str = "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs";

pub const REPLY_DEADLINE: Duration = Duration::from_secs(2);

const USE_WEIGHT: f64 = 150.0;
const USE_MAX: i32 = 400;
const PICK_WEIGHT: f64 = 3750.0;
const PICK_MAX: i32 = 3 * CLASS_STEP;

const _: () = assert!(USE_MAX < MIN_CLASS_GAP);

const PAGE_BONUS: i32 = 150;
const SETTING_PENALTY: i32 = 122;
const SEARCH_WORD_PENALTY: i32 = 2 * CLASS_STEP;

const ALSO_BUDGET: usize = 1 << 20;
// JSON escapes a character into at most six, so the rest of the request stays
// well under the pipe's 4 MiB with the paths added.
const ALSO_MAX_TEXT: usize = 256 * 1024;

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
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub setting: Option<SettingRow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct SettingRow {
    pub page: Option<String>,
    pub symbol: Option<char>,
    pub own_font: bool,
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
            setting: None,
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

#[derive(Debug, Default)]
pub struct Lifts(HashMap<Item, i32>);

impl Lifts {
    pub fn new(weights: &[Weight]) -> Self {
        Self(
            weights
                .iter()
                .map(|weight| (weight.item.identity(), lift(weight)))
                .filter(|&(_, lift)| lift > 0)
                .collect(),
        )
    }

    fn of(&self, item: &Item) -> i32 {
        self.0.get(item).copied().unwrap_or(0)
    }

    fn of_path(&self, path: &str) -> i32 {
        self.of(&Item::Path(path_identity_key(path)))
    }
}

fn lift(weight: &Weight) -> i32 {
    let curve = |amount: f64, scale: f64, max: i32| ((scale * amount.ln_1p()) as i32).clamp(0, max);
    curve(weight.uses, USE_WEIGHT, USE_MAX) + curve(weight.picks, PICK_WEIGHT, PICK_MAX)
}

fn also_paths(weights: &[Weight], lifts: &Lifts) -> Vec<String> {
    let mut paths: Vec<(i32, &str)> = weights
        .iter()
        .filter_map(|weight| match &weight.item {
            Item::Path(path) => Some((lifts.of_path(path), path.as_str())),
            Item::App(_) | Item::Setting(_) => None,
        })
        .filter(|&(lift, _)| lift > 0)
        .collect();
    paths.sort_by_key(|&(lift, _)| Reverse(lift));
    let mut budget = ALSO_BUDGET;
    paths
        .into_iter()
        .filter(|(_, path)| {
            let cost = serde_json::to_string(path).map_or(usize::MAX, |text| text.len() + 1);
            let fits = cost <= budget;
            if fits {
                budget -= cost;
            }
            fits
        })
        .map(|(_, path)| path.to_owned())
        .collect()
}

#[derive(Debug)]
pub struct FoundSetting<'a> {
    setting: &'a WindowsSetting,
    name: &'a str,
    score: i32,
}

pub fn find_settings<'a>(
    settings: &'a WindowsSettings,
    scorer: &Scorer,
    request: &SearchRequest,
) -> Vec<FoundSetting<'a>> {
    let literal = Scorer::new(&SearchRequest {
        fuzzy: false,
        ..request.clone()
    })
    .ok();
    let find = |setting| find_setting(setting, scorer, literal.as_ref());
    let mut found: Vec<FoundSetting> = settings.all.iter().filter_map(find).collect();
    if let Some(query) = &request.query {
        put_the_page_before_its_tool(&mut found, &fold(query.trim()));
    }
    found
}

fn put_the_page_before_its_tool(found: &mut [FoundSetting], query: &str) {
    let of_kind = |one: &FoundSetting, kind| one.setting.kind() == kind;
    let is_tool = |one: &FoundSetting| of_kind(one, Kind::Tool) && fold(one.name) == query;
    let Some(tool) = found.iter().position(is_tool) else {
        return;
    };
    let pages = found.iter().enumerate();
    let page = pages
        .filter(|(_, one)| of_kind(one, Kind::Page) && fold(one.name).contains(query))
        .min_by_key(|(_, page)| (Reverse(page.score), page.name.chars().count()));
    let Some((page, best)) = page else {
        return;
    };
    let level = best.score.max(found[tool].score - CLASS_STEP);
    found[page].score = level;
    found[tool].score = level;
}

fn find_setting<'a>(
    setting: &'a WindowsSetting,
    scorer: &Scorer,
    literal: Option<&Scorer>,
) -> Option<FoundSetting<'a>> {
    let score = |scorer: &Scorer, text: &str| scorer.score("setting", text, true, 0, None);
    let first = setting.names.first()?;
    let single = setting.kind() == Kind::Single;
    let best_name = |score_of: &dyn Fn(&str) -> Option<i32>| {
        setting
            .names
            .iter()
            .filter_map(|name| Some((score_of(name)?, name)))
            .reduce(|best, other| if other.0 > best.0 { other } else { best })
    };
    let whole = |name: &str| score(scorer, name);
    let one_word = |name: &str| words(name).filter_map(whole).max();
    let (score, name) = best_name(&whole)
        .or_else(|| (!single).then(|| best_name(&one_word))?)
        .or_else(|| {
            let hidden = |word: &String| score(literal?, word);
            let best = setting.words.iter().filter_map(hidden).max()?;
            Some((best - SEARCH_WORD_PENALTY, first))
        })?;
    let place = if single { -SETTING_PENALTY } else { PAGE_BONUS };
    Some(FoundSetting {
        setting,
        name,
        score: score + place,
    })
}

pub fn merge(
    rows: Vec<Row>,
    extras: Vec<Row>,
    catalog: &Catalog,
    settings: &[FoundSetting],
    scorer: &Scorer,
    lifts: &Lifts,
    limit: usize,
) -> Vec<Row> {
    if catalog.apps.is_empty() && settings.is_empty() && lifts.0.is_empty() {
        return rows;
    }
    let app_of = |row: &Row| {
        if row.is_dir {
            None
        } else {
            catalog.index_of(&row.path)
        }
    };
    let score_of = |row: &Row| {
        scorer.score(
            &row.path,
            &row.name,
            row.is_dir,
            row.attributes,
            row.modified,
        )
    };
    let mut seen: HashSet<String> = HashSet::new();
    // Never increasing, so the service's order is kept even where the time
    // of scoring moved a recency bonus by a point.
    let mut previous = i32::MAX;
    let mut rows: Vec<(i32, Row, Option<usize>)> = rows
        .into_iter()
        .map(|row| {
            let score = score_of(&row).unwrap_or(previous).min(previous);
            previous = score;
            seen.insert(path_identity_key(&row.path));
            let app = app_of(&row);
            (score, row, app)
        })
        .collect();
    for row in extras {
        let Some(score) = score_of(&row) else {
            continue;
        };
        if seen.insert(path_identity_key(&row.path)) {
            let app = app_of(&row);
            rows.push((score, row, app));
        }
    }

    let mut apps: HashMap<usize, i32> = HashMap::new();
    for (index, app) in catalog.apps.iter().enumerate() {
        let shortcut = |name: &str| {
            let name = format!("{}.lnk", name.replace(['\\', '/'], " "));
            (format!("{START_MENU}\\{name}"), name)
        };
        let score_name = |name: &str| {
            let (path, name) = shortcut(name);
            scorer.score(&path, &name, false, 0, None)
        };
        let score_initials = |name: &str| {
            let (path, name) = shortcut(name);
            scorer.score_initials(&path, &name)
        };
        let names = || std::iter::once(&app.name).chain(&app.keys);
        let matched = names()
            .filter_map(|name| score_name(name))
            .max()
            .or_else(|| words(&app.name).filter_map(score_name).max());
        let initials = names().filter_map(|name| score_initials(name)).max();
        if let Some(score) = matched.max(initials) {
            apps.insert(index, score);
        }
    }
    for (score, _, app) in &rows {
        if let Some(index) = app {
            let best = apps.entry(*index).or_insert(*score);
            *best = (*best).max(*score);
        }
    }

    enum Shown<'a> {
        App(usize),
        Setting(&'a FoundSetting<'a>),
        Row(Row),
    }
    type Order = (Reverse<i32>, u8, usize, usize);
    let mut shown: Vec<(Order, Shown)> = apps
        .iter()
        .map(|(&index, &score)| {
            let app = &catalog.apps[index];
            let score = score.saturating_add(lifts.of(&Item::App(app.id.clone())));
            let length = app.name.chars().count();
            ((Reverse(score), 0, length, index), Shown::App(index))
        })
        .collect();
    shown.extend(
        rows.into_iter()
            .enumerate()
            .filter(|(_, (_, _, app))| app.is_none_or(|index| !apps.contains_key(&index)))
            .map(|(order, (score, row, _))| {
                let score = score.saturating_add(lifts.of_path(&row.path));
                ((Reverse(score), 3, order, 0), Shown::Row(row))
            }),
    );
    shown.extend(settings.iter().enumerate().map(|(index, found)| {
        let lift = lifts.of(&Item::Setting(found.setting.id.clone()));
        let score = found.score.saturating_add(lift);
        let kind = match found.setting.kind() {
            Kind::Page => 1,
            Kind::Tool => 2,
            Kind::Single => 4,
        };
        let length = found.name.chars().count();
        ((Reverse(score), kind, length, index), Shown::Setting(found))
    }));
    shown.sort_by_key(|(order, _)| *order);
    shown
        .into_iter()
        .take(limit)
        .map(|(_, shown)| match shown {
            Shown::Row(row) => row,
            Shown::Setting(found) => Row {
                path: found.setting.path(),
                name: found.name.to_owned(),
                is_dir: false,
                attributes: 0,
                modified: None,
                app: false,
                setting: Some(SettingRow {
                    page: found.setting.page_name.clone(),
                    symbol: found.setting.symbol.map(|symbol| symbol.glyph),
                    own_font: found.setting.symbol.is_some_and(|symbol| symbol.own_font),
                }),
            },
            Shown::App(index) => {
                let app = &catalog.apps[index];
                Row {
                    path: format!("{APPS_FOLDER}{}", app.launch_name),
                    name: app.name.clone(),
                    is_dir: false,
                    attributes: 0,
                    modified: None,
                    app: true,
                    setting: None,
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
    pub windows_settings: bool,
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

    pub fn refresh(&self) -> u64 {
        let mut current = self.current.lock().unwrap_or_else(|lock| lock.into_inner());
        current.1 += 1;
        current.1
    }
}

pub fn home() -> Option<String> {
    std::env::home_dir().map(|home| native::text(home.as_os_str()).into_owned())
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

#[derive(Debug)]
struct Planned {
    request: SearchRequest,
    apps: bool,
    settings: bool,
    notes: Vec<Condition>,
}

fn plan(parsed: query_syntax::Parsed) -> Result<Planned, Outcome> {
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
        Plan::Search {
            request,
            apps,
            settings,
        } => Ok(Planned {
            request: *request,
            apps,
            settings,
            notes: parsed.notes,
        }),
    }
}

pub(crate) fn run(
    text: &str,
    settled: bool,
    options: Options,
    catalog: &Catalog,
    windows_settings: &WindowsSettings,
    opened: &Snapshot,
    service: &mut ServiceLog,
) -> Outcome {
    let home = home();
    let parsed = query_syntax::parse(text, &options.context(home.as_deref()), settled);
    let Planned {
        mut request,
        apps,
        settings,
        notes,
    } = match plan(parsed) {
        Ok(planned) => planned,
        Err(outcome) => return outcome,
    };
    let limit = options.limit;
    let weights = opened.weights(request.query.as_deref(), frecency::unix_now());
    let lifts = Lifts::new(&weights);
    let scorer = if apps || !lifts.0.is_empty() {
        Scorer::new(&request).ok()
    } else {
        None
    };
    let settings = match &scorer {
        Some(scorer) if settings && options.windows_settings => {
            find_settings(windows_settings, scorer, &request)
        }
        _ => Vec::new(),
    };
    if scorer.is_some() && text.len() <= ALSO_MAX_TEXT {
        request.also = also_paths(&weights, &lifts);
    }
    let shown_catalog;
    let catalog = if apps {
        catalog
    } else {
        shown_catalog = Catalog::default();
        &shown_catalog
    };
    let request = Request::Search(Box::new(request));
    let reply = compass_service::request_with_timeout(request, REPLY_DEADLINE);
    service.observe(&reply);
    match reply {
        Ok(Reply::Search(response)) => {
            let mut conditions = response.conditions();
            conditions.extend(notes);
            let rows = response.entries.into_iter().map(Row::from).collect();
            let extras = response.also.into_iter().map(Row::from).collect();
            Outcome::Ok {
                entries: match &scorer {
                    Some(scorer) => merge(rows, extras, catalog, &settings, scorer, &lifts, limit),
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

pub fn classify(reply: &anyhow::Result<Reply>) -> ServiceState {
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
        windows_settings: impl Fn() -> Arc<WindowsSettings> + Send + 'static,
        opened: Arc<opened::Shared>,
        deliver: impl Fn(Answer) + Send + 'static,
    ) -> std::io::Result<Self> {
        let mut service = ServiceLog::default();
        Self::with(
            move |job| match job {
                Job::Search { seq, text, settled } => {
                    let (options, generation) = options.get();
                    let outcome = run(
                        &text,
                        settled,
                        options,
                        &catalog(),
                        &windows_settings(),
                        &opened.current(),
                        &mut service,
                    );
                    Answer::Search(SearchReply {
                        seq,
                        generation,
                        outcome,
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
