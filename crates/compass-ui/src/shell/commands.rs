use super::tray::open_settings;
use super::window::hide_window;
use super::Appearance;
use crate::actions;
use crate::catalog::discover::CatalogHandle;
use crate::completion::{self, Sources};
use crate::folders::Folders;
use crate::history::{self, History};
use crate::query_syntax::{self, View};
use crate::search::{self, Options, Searcher};
use compass_core::condition::code;
use compass_core::Severity;
use std::sync::Mutex;
use tauri::{AppHandle, Manager, State, WebviewWindow};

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
    options: Options,
    home: Option<String>,
    history: Option<Mutex<History>>,
    folders: Option<Folders>,
}

impl Bar {
    pub(super) fn start(options: Options, history_on: bool, notices: &mut Vec<String>) -> Self {
        let history = history_on.then(|| match history::default_path() {
            Some(path) => {
                let (history, problem) = History::load(path);
                notices.extend(problem);
                history
            }
            None => {
                compass_log::warn("LOCALAPPDATA is not set: the history is kept in memory only");
                History::empty()
            }
        });
        let folders = Folders::start()
            .inspect_err(|error| {
                compass_log::warn(&format!("folder suggestions are unavailable: {error}"));
            })
            .ok();
        Self {
            options,
            home: search::home(),
            history: history.map(Mutex::new),
            folders,
        }
    }

    fn remember(&self, text: &str) {
        let Some(history) = &self.history else {
            return;
        };
        let context = self.options.context(self.home.as_deref());
        let uses = query_syntax::used_values(&query_syntax::parse(text, &context, false));
        if uses.is_empty() {
            return;
        }
        let mut history = history.lock().unwrap_or_else(|lock| lock.into_inner());
        if let Err(error) = history.record(&uses, unix_now()) {
            compass_log::warn(&format!("cannot save the history: {error}"));
        }
    }

    pub(super) fn clear_history(&self) {
        if let Some(history) = &self.history {
            let mut history = history.lock().unwrap_or_else(|lock| lock.into_inner());
            match history.clear() {
                Ok(()) => compass_log::info("history cleared"),
                Err(error) => compass_log::warn(&format!("cannot delete the history: {error}")),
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
        match &self.history {
            Some(history) => history
                .lock()
                .unwrap_or_else(|lock| lock.into_inner())
                .ranked(key, unix_now()),
            None => Vec::new(),
        }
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
    let context = bar.options.context(bar.home.as_deref());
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

#[tauri::command(rename = "open_settings")]
pub(super) fn open_settings_file(app: AppHandle) {
    open_settings(&app);
}

#[tauri::command]
pub(super) fn appearance(appearance: tauri::State<'_, Appearance>) -> Appearance {
    *appearance
}
