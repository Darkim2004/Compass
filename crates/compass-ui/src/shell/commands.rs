use super::window::{hide_after_drag, hide_showing, hide_window, Showing};
use crate::answer;
use crate::appearance::{Appearance, Look};
use crate::catalog::{self, CatalogHandle};
use crate::completion::{self, Sources};
use crate::folders::Folders;
use crate::frecency::unix_now;
use crate::history::{self, History};
use crate::index_status::{self, DriveName, IndexStatus};
use crate::opened::{self, Item, Opened, Snapshot};
use crate::platform::drag::{self, Outcome};
use crate::platform::settings_pages::Loaded as WindowsSettingsLoader;
use crate::platform::{self, actions, drive_names, folders, region};
use crate::query_syntax::{self, Plan, View};
use crate::rates::CurrencyRates;
use crate::search::{self, LiveOptions, Searcher};
use crate::windows_settings;
use compass_core::condition::code;
use compass_core::Severity;
use compass_log::Recurring;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, TryLockError};
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindow};

#[tauri::command]
pub(super) fn hide(window: WebviewWindow) {
    hide_window(window.app_handle());
}

#[tauri::command]
pub(super) fn search(searcher: State<'_, Searcher>, text: String, seq: u64, settled: Option<bool>) {
    searcher.submit(seq, text, settled.unwrap_or(false));
}

#[tauri::command]
pub(super) fn probe(searcher: State<'_, Searcher>, seq: u64) {
    searcher.probe(seq);
}

const FOLDER_WAIT: std::time::Duration = std::time::Duration::from_millis(100);

pub(super) struct Bar {
    options: Arc<LiveOptions>,
    home: Option<String>,
    data: Option<PathBuf>,
    histories: Mutex<Histories>,
    opened: Arc<opened::Shared>,
    save: Mutex<Recurring>,
    folders: Option<Folders>,
}

#[derive(Default)]
struct Histories {
    values: Option<History>,
    opened: Option<Opened>,
    revision: u64,
}

impl Histories {
    fn snapshot(&self) -> Snapshot {
        self.opened
            .as_ref()
            .map(Opened::snapshot)
            .unwrap_or_default()
    }

    fn token(&self) -> Option<u64> {
        self.values.is_some().then_some(self.revision)
    }

    fn publish(&self, shared: &opened::Shared) {
        shared.publish(self.snapshot(), self.token());
    }
}

fn load_histories(histories: &mut Histories, data: Option<&Path>) -> Option<String> {
    let now = unix_now();
    let (values, values_problem) = match history::path_in(data) {
        Some(path) => {
            compass_log::info(&format!("history read from {}", path.display()));
            History::load(path)
        }
        None => {
            compass_log::warn(&format!(
                "{}: the history is kept in memory only",
                folders::NO_DATA
            ));
            (History::empty(), None)
        }
    };
    let (opened, opened_problem) = match opened::path_in(data) {
        Some(path) => Opened::load(path, now),
        None => (Opened::empty(), None),
    };
    histories.values = Some(values);
    histories.opened = Some(opened);
    let problems: Vec<String> = [values_problem, opened_problem]
        .into_iter()
        .flatten()
        .collect();
    (!problems.is_empty()).then(|| problems.join(" "))
}

pub(super) struct Chosen {
    item: Option<Item>,
    query: Option<String>,
    token: u64,
}

impl Bar {
    pub(super) fn start(
        options: Arc<LiveOptions>,
        opened: Arc<opened::Shared>,
        data: Option<PathBuf>,
        history_on: bool,
    ) -> (Self, Option<String>) {
        let mut histories = Histories::default();
        let problem = history_on
            .then(|| load_histories(&mut histories, data.as_deref()))
            .flatten();
        histories.publish(&opened);
        let folders = Folders::start()
            .inspect_err(|error| {
                compass_log::warn(&format!("folder suggestions are unavailable: {error}"));
            })
            .ok();
        let bar = Self {
            options,
            home: search::home(),
            data,
            histories: Mutex::new(histories),
            opened,
            save: Mutex::new(Recurring::new()),
            folders,
        };
        (bar, problem)
    }

    fn histories(&self) -> std::sync::MutexGuard<'_, Histories> {
        self.histories
            .lock()
            .unwrap_or_else(|lock| lock.into_inner())
    }

    pub(super) fn set_history(&self, on: bool) -> Option<String> {
        let mut histories = self.histories();
        if on == histories.values.is_some() {
            return None;
        }
        histories.revision += 1;
        let problem = if on {
            load_histories(&mut histories, self.data.as_deref())
        } else {
            histories.values = None;
            histories.opened = None;
            None
        };
        histories.publish(&self.opened);
        problem
    }

    fn token(&self) -> Option<u64> {
        self.opened.token()
    }

    fn remember(&self, chosen: Chosen) {
        let context = self.options.get().0.context(self.home.as_deref());
        let parsed = chosen
            .query
            .as_deref()
            .map(|text| query_syntax::parse(text, &context, false));
        let values = parsed
            .as_ref()
            .map(query_syntax::used_values)
            .unwrap_or_default();
        let plain = parsed.as_ref().and_then(|parsed| match &parsed.plan {
            Plan::Search { request, .. } => request.query.clone(),
            _ => None,
        });
        let now = unix_now();
        let mut histories = self.histories();
        if histories.revision != chosen.token {
            return;
        }
        let Histories {
            values: history,
            opened,
            ..
        } = &mut *histories;
        let mut saved = Vec::new();
        let mut recorded = None;
        if let (Some(opened), Some(item)) = (opened.as_mut(), chosen.item) {
            if opened.record(item, plain.as_deref(), now) {
                self.opened.publish(opened.snapshot(), Some(chosen.token));
                recorded = Some(opened);
            }
        }
        if let (Some(history), false) = (history.as_mut(), values.is_empty()) {
            saved.push(history.record(&values, now));
        }
        if let Some(opened) = recorded {
            saved.push(opened.save());
        }
        let mut save = self.save.lock().unwrap_or_else(|lock| lock.into_inner());
        match saved.into_iter().find_map(Result::err) {
            None => {
                save.recovered();
            }
            Some(error) => {
                let line = format!("cannot save the history: {error}");
                if save.failed(&line) {
                    compass_log::warn(&line);
                }
            }
        }
    }

    pub(super) fn clear_history(&self) -> Result<(), String> {
        let mut histories = self.histories();
        histories.revision += 1;
        let data = self.data.as_deref();
        let values = history::clear(histories.values.as_mut(), history::path_in(data).as_deref());
        let opened = opened::clear(histories.opened.as_mut(), opened::path_in(data).as_deref());
        histories.publish(&self.opened);
        let mut problems = Vec::new();
        if let Err(error) = values {
            compass_log::warn(&format!("cannot delete the history: {error}"));
            problems.push(format!("The history couldn't be deleted: {error}"));
        }
        if let Err(error) = opened {
            compass_log::warn(&format!(
                "cannot delete the history of opened items: {error}"
            ));
            problems.push(format!(
                "The history of opened items couldn't be deleted: {error}"
            ));
        }
        if problems.is_empty() {
            compass_log::info("history cleared");
            Ok(())
        } else {
            Err(problems.join(" "))
        }
    }
}

pub(super) fn refresh_searches(app: &AppHandle) {
    let generation = app.state::<Arc<LiveOptions>>().refresh();
    let _ = app.emit("compass://options", generation);
}

pub(crate) fn clear_history(app: &AppHandle) -> Result<(), String> {
    let cleared = app.state::<Bar>().clear_history();
    refresh_searches(app);
    cleared
}

impl Sources for Bar {
    fn recent(&self, key: &str) -> Vec<String> {
        // A save or delete holds the lock: this parse goes without recent values.
        let histories = match self.histories.try_lock() {
            Ok(histories) => histories,
            Err(TryLockError::Poisoned(lock)) => lock.into_inner(),
            Err(TryLockError::WouldBlock) => return Vec::new(),
        };
        histories
            .values
            .as_ref()
            .map(|history| history.ranked(key, unix_now()))
            .unwrap_or_default()
    }

    fn subfolders(&self, parent: &str) -> Option<Vec<String>> {
        self.folders.as_ref()?.subfolders(parent, FOLDER_WAIT)
    }
}

#[tauri::command]
pub(super) async fn parse(
    bar: State<'_, Bar>,
    rates: State<'_, Arc<CurrencyRates>>,
    text: String,
    settled: bool,
) -> Result<View, String> {
    let context = bar.options.get().0.context(bar.home.as_deref());
    let parsed = query_syntax::parse(&text, &context, settled);
    let completion = completion::complete(&text, bar.home.as_deref(), bar.inner());
    let held = rates.current();
    let exchange = held.as_deref().map(|rates| answer::Exchange {
        rates,
        today: chrono::Local::now().date_naive(),
    });
    let answer = answer::answer(&text, region::decimal(), exchange);
    Ok(View::new(&text, parsed, completion, answer))
}

#[tauri::command]
pub(super) async fn copy_text(value: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || actions::copy_text(&value))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| failed(format!("{error:#}")))
}

fn failed(message: String) -> String {
    compass_log::write(Severity::Error, Some(code::ACTION_FAILED), &message);
    message
}

#[tauri::command]
pub(super) async fn index_status() -> Result<IndexStatus, String> {
    tauri::async_runtime::spawn_blocking(index_status::ask)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(super) async fn drive_names(paths: Vec<String>) -> Result<Vec<DriveName>, String> {
    tauri::async_runtime::spawn_blocking(move || drive_names::ask(paths))
        .await
        .map_err(|error| error.to_string())
}

type Action = Box<dyn FnOnce(Showing) -> anyhow::Result<()> + Send>;

struct Act {
    action: Action,
    row: String,
    query: Option<String>,
}

async fn act(window: WebviewWindow, act: Act) -> Result<(), String> {
    let showing = Showing::current();
    let app = window.app_handle().clone();
    let item = chosen_item(&window, &act.row);
    let token = app.state::<Bar>().token();
    tauri::async_runtime::spawn_blocking(move || (act.action)(showing))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| failed(format!("{error:#}")))?;
    hide_showing(&app, showing);
    remember(app, item, act.query, token);
    Ok(())
}

fn remember(app: AppHandle, item: Option<Item>, query: Option<String>, token: Option<u64>) {
    if let Some(token) = token {
        tauri::async_runtime::spawn_blocking(move || {
            app.state::<Bar>().remember(Chosen { item, query, token });
        });
    }
}

#[tauri::command]
pub(super) fn drag_cancel(press: u64) {
    drag::cancel(press);
}

#[tauri::command]
pub(super) async fn drag(
    window: WebviewWindow,
    press: u64,
    path: String,
    query: Option<String>,
) -> Result<(), String> {
    if !drag::draggable(&path) {
        return Err("Only files and folders can be dragged.".into());
    }
    let Some(ticket) = drag::admit(press).map_err(failed)? else {
        return Ok(());
    };
    let app = window.app_handle().clone();
    let token = app.state::<Bar>().token();
    let row = path.clone();
    let item = tauri::async_runtime::spawn_blocking(move || actions::drag_item(&row))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| failed(format!("{error:#}")))?;
    let Some(mut answer) = drag::start(ticket, item).map_err(failed)? else {
        return Ok(());
    };
    // No answer: the drag was given up before it started.
    let Some(answer) = answer.recv().await else {
        return Ok(());
    };
    let dropped = matches!(answer, Outcome::Dropped);
    // Before any error: a target that failed may still have taken the foreground.
    hide_after_drag(&app, ticket.epoch(), dropped);
    match answer {
        Outcome::Failed(result) => Err(failed(drag_failure(&path, result))),
        Outcome::Dropped | Outcome::Kept => {
            if dropped {
                remember(app, Some(Item::Path(path)), query, token);
            }
            Ok(())
        }
    }
}

fn drag_failure(path: &str, result: i32) -> String {
    format!("Cannot drag {path}: error 0x{result:08X}.")
}

fn chosen_item(window: &WebviewWindow, row: &str) -> Option<Item> {
    if let Some(id) = windows_settings::id_of(row) {
        return Some(Item::Setting(id.to_owned()));
    }
    let Some(launch_name) = catalog::launch_name(row) else {
        return Some(Item::Path(row.to_owned()));
    };
    let catalog = window.try_state::<CatalogHandle>()?.current();
    let app = catalog.by_launch_name(launch_name)?;
    Some(Item::App(app.id.clone()))
}

#[tauri::command]
pub(super) async fn open(
    window: WebviewWindow,
    path: String,
    query: Option<String>,
) -> Result<(), String> {
    let row = path.clone();
    let action: Action = match windows_settings::id_of(&path) {
        Some(id) => {
            let settings = window.state::<Arc<WindowsSettingsLoader>>().current();
            let setting = settings.get(id).ok_or(SETTING_GONE)?.clone();
            Box::new(move |showing| actions::open_setting(&setting, showing))
        }
        None => Box::new(move |showing| actions::open(&path, showing)),
    };
    let act_on = Act { action, row, query };
    act(window, act_on).await
}

#[tauri::command]
pub(super) async fn reveal(
    window: WebviewWindow,
    path: String,
    query: Option<String>,
) -> Result<(), String> {
    if windows_settings::id_of(&path).is_some() {
        return Err(format!(
            "This is a {SYSTEM} setting: it has no folder to show."
        ));
    }
    let row = path.clone();
    let path = match app_program(&window, &path) {
        AppProgram::NotAnApp => path,
        AppProgram::Program(program) => program,
        AppProgram::NoProgram(name) => {
            return Err(if cfg!(windows) {
                format!("{name} is an app from the Microsoft Store or Windows: it has no folder to show.")
            } else {
                format!("{name} has no program file to show.")
            })
        }
        AppProgram::Unknown => {
            return Err(APP_GONE.into());
        }
    };
    let act_on = Act {
        action: Box::new(move |showing| actions::reveal(&path, showing)),
        row,
        query,
    };
    act(window, act_on).await
}

#[tauri::command]
pub(super) async fn copy_path(
    window: WebviewWindow,
    path: String,
    query: Option<String>,
) -> Result<(), String> {
    if windows_settings::id_of(&path).is_some() {
        return Err(format!(
            "This is a {SYSTEM} setting: it has no path to copy."
        ));
    }
    let row = path.clone();
    let path = match app_program(&window, &path) {
        AppProgram::Program(program) => program,
        _ => path,
    };
    let act_on = Act {
        action: Box::new(move |_| actions::copy_text(&path)),
        row,
        query,
    };
    act(window, act_on).await
}

const SYSTEM: &str = if cfg!(windows) { "Windows" } else { "system" };
const SETTING_GONE: &str = if cfg!(windows) {
    "Windows no longer has this setting."
} else {
    "This setting is no longer there."
};
const APP_GONE: &str = if cfg!(windows) {
    "This app is no longer in the Start menu."
} else {
    "This app is no longer installed."
};

enum AppProgram {
    NotAnApp,
    Program(String),
    NoProgram(String),
    Unknown,
}

fn app_program(window: &WebviewWindow, path: &str) -> AppProgram {
    let Some(launch_name) = catalog::launch_name(path) else {
        return AppProgram::NotAnApp;
    };
    let Some(catalog) = window.try_state::<CatalogHandle>() else {
        return AppProgram::Unknown;
    };
    let catalog = catalog.current();
    match catalog.by_launch_name(launch_name) {
        Some(app) => match app.program() {
            Some(program) => AppProgram::Program(program.to_owned()),
            None => AppProgram::NoProgram(app.name.clone()),
        },
        None => AppProgram::Unknown,
    }
}

#[tauri::command]
pub(super) fn appearance(app: AppHandle, look: State<'_, Mutex<Look>>) -> Appearance {
    platform::page_ready(&app);
    look.lock()
        .unwrap_or_else(|lock| lock.into_inner())
        .current()
}

#[cfg(test)]
mod tests;
