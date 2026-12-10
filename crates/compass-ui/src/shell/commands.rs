use super::window::hide_window;
use super::Appearance;
use crate::actions;
use crate::catalog::discover::CatalogHandle;
use crate::completion::{self, Sources};
use crate::folders::Folders;
use crate::history::{self, History};
use crate::query_syntax::{self, View};
use crate::search::{self, LiveOptions, Searcher};
use compass_core::condition::code;
use compass_core::Severity;
use compass_log::Recurring;
use std::sync::{Arc, Mutex};
use tauri::{Manager, State, WebviewWindow};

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
    history: Mutex<Option<History>>,
    save: Mutex<Recurring>,
    folders: Option<Folders>,
}

fn load_history() -> (History, Option<String>) {
    match history::default_path() {
        Some(path) => {
            compass_log::info(&format!("history read from {}", path.display()));
            History::load(path)
        }
        None => {
            compass_log::warn("LOCALAPPDATA is not set: the history is kept in memory only");
            (History::empty(), None)
        }
    }
}

impl Bar {
    pub(super) fn start(options: Arc<LiveOptions>, history_on: bool) -> (Self, Option<String>) {
        let (history, problem) = match history_on.then(load_history) {
            Some((history, problem)) => (Some(history), problem),
            None => (None, None),
        };
        let folders = Folders::start()
            .inspect_err(|error| {
                compass_log::warn(&format!("folder suggestions are unavailable: {error}"));
            })
            .ok();
        let bar = Self {
            options,
            home: search::home(),
            history: Mutex::new(history),
            save: Mutex::new(Recurring::new()),
            folders,
        };
        (bar, problem)
    }

    fn history(&self) -> std::sync::MutexGuard<'_, Option<History>> {
        self.history.lock().unwrap_or_else(|lock| lock.into_inner())
    }

    pub(super) fn set_history(&self, on: bool) -> Option<String> {
        let mut history = self.history();
        if !on {
            *history = None;
            return None;
        }
        if history.is_some() {
            return None;
        }
        let (loaded, problem) = load_history();
        *history = Some(loaded);
        problem
    }

    fn remember(&self, text: &str) {
        if self.history().is_none() {
            return;
        }
        let context = self.options.get().0.context(self.home.as_deref());
        let uses = query_syntax::used_values(&query_syntax::parse(text, &context, false));
        if uses.is_empty() {
            return;
        }
        if let Some(history) = self.history().as_mut() {
            let mut save = self.save.lock().unwrap_or_else(|lock| lock.into_inner());
            match history.record(&uses, unix_now()) {
                Ok(()) => {
                    save.recovered();
                }
                Err(error) => {
                    let line = format!("cannot save the history: {error}");
                    if save.failed(&line) {
                        compass_log::warn(&line);
                    }
                }
            }
        }
    }

    pub(super) fn clear_history(&self) -> Result<(), String> {
        let mut history = self.history();
        match history::clear(history.as_mut(), history::default_path().as_deref()) {
            Ok(()) => {
                compass_log::info("history cleared");
                Ok(())
            }
            Err(error) => {
                compass_log::warn(&format!("cannot delete the history: {error}"));
                Err(format!("The history couldn't be deleted: {error}"))
            }
        }
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

impl Sources for Bar {
    fn recent(&self, key: &str) -> Vec<String> {
        self.history()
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
    text: String,
    settled: bool,
) -> Result<View, String> {
    let context = bar.options.get().0.context(bar.home.as_deref());
    let parsed = query_syntax::parse(&text, &context, settled);
    let completion = completion::complete(&text, bar.home.as_deref(), bar.inner());
    Ok(View::new(&text, parsed, completion))
}

async fn act(
    window: WebviewWindow,
    action: fn(&str) -> anyhow::Result<()>,
    path: String,
    query: Option<String>,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || action(&path))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| {
            let message = format!("{error:#}");
            compass_log::write(Severity::Error, Some(code::ACTION_FAILED), &message);
            message
        })?;
    hide_window(window.app_handle());
    if let Some(query) = query {
        let app = window.app_handle().clone();
        tauri::async_runtime::spawn_blocking(move || app.state::<Bar>().remember(&query));
    }
    Ok(())
}

#[tauri::command]
pub(super) async fn open(
    window: WebviewWindow,
    path: String,
    query: Option<String>,
) -> Result<(), String> {
    act(window, actions::open, path, query).await
}

#[tauri::command]
pub(super) async fn reveal(
    window: WebviewWindow,
    path: String,
    query: Option<String>,
) -> Result<(), String> {
    let path = match app_program(&window, &path) {
        AppProgram::NotAnApp => path,
        AppProgram::Program(program) => program,
        AppProgram::NoProgram(name) => {
            return Err(format!(
                "{name} is an app from the Microsoft Store or Windows: it has no folder to show."
            ))
        }
        AppProgram::Unknown => {
            return Err("This app is no longer in the Start menu.".into());
        }
    };
    act(window, actions::reveal, path, query).await
}

#[tauri::command]
pub(super) async fn copy_path(
    window: WebviewWindow,
    path: String,
    query: Option<String>,
) -> Result<(), String> {
    let path = match app_program(&window, &path) {
        AppProgram::Program(program) => program,
        _ => path,
    };
    act(window, actions::copy_path, path, query).await
}

enum AppProgram {
    NotAnApp,
    Program(String),
    NoProgram(String),
    Unknown,
}

fn app_program(window: &WebviewWindow, path: &str) -> AppProgram {
    if !actions::is_app(path) {
        return AppProgram::NotAnApp;
    }
    let Some(catalog) = window.try_state::<CatalogHandle>() else {
        return AppProgram::Unknown;
    };
    let catalog = catalog.current();
    let launch_name = &path[crate::search::APPS_FOLDER.len()..];
    match catalog.by_launch_name(launch_name) {
        Some(app) => match app.program() {
            Some(program) => AppProgram::Program(program.to_owned()),
            None => AppProgram::NoProgram(app.name.clone()),
        },
        None => AppProgram::Unknown,
    }
}

#[tauri::command]
pub(super) fn appearance(appearance: tauri::State<'_, Mutex<Appearance>>) -> Appearance {
    *appearance.lock().unwrap_or_else(|lock| lock.into_inner())
}
