use crate::appearance::{Appearance, Look};
use crate::catalog::discover::CatalogHandle;
use crate::layout;
use crate::rates::CurrencyRates;
use crate::resize;
use crate::search::{Answer, LiveOptions, Options, Searcher};
use crate::season;
use crate::settings::editor::{start_notice, Start, WindowKeys};
use crate::settings::{self, Field, Settings};
use crate::shell_icon::Icons;
use crate::update::Updates;
use crate::windows_settings::load::Loaded as WindowsSettingsLoader;
use chrono::NaiveDate;
use compass_core::Severity;
use std::sync::{Arc, Mutex};
use tauri::window::{Effect, EffectsBuilder};
use tauri::{AppHandle, Emitter, Manager, RunEvent, WindowEvent};
use tauri_plugin_notification::NotificationExt;

mod commands;
mod preferences;
mod probe;
mod tray;
mod window;

use commands::Bar;
use preferences::{HotkeyGate, KeySnapshot, SettingsWorker};
use tray::{is_installed_copy, register_hotkey, sync_autostart, tray};
use window::{
    allow_dragging, create_window, forbid_resizing, hide_window, remove_border, show, stay_open,
    Geometry, WindowView,
};

const HIDDEN_ARGUMENT: &str = compass_service::startup::HIDDEN_ARGUMENT;

const WINDOWS_11_BUILD: u32 = 22000;

#[cfg(test)]
pub(crate) fn payload_declarations(config: &ts_rs::Config) -> [String; 4] {
    use ts_rs::TS;
    [
        WindowView::decl(config),
        crate::update::UpdateStatus::decl(config),
        crate::update::UpdateSnapshot::decl(config),
        crate::update::CheckOutcome::decl(config),
    ]
}

pub(crate) use window::hide_for_install;

fn change_look(app: &AppHandle, change: impl FnOnce(&mut Look, NaiveDate) -> Option<Appearance>) {
    let Some(look) = app.try_state::<Mutex<Look>>() else {
        return;
    };
    let today = chrono::Local::now().date_naive();
    let changed = change(
        &mut look.lock().unwrap_or_else(|lock| lock.into_inner()),
        today,
    );
    if let Some(appearance) = changed {
        let _ = app.emit("compass://appearance", appearance);
    }
}

fn fixed_today() -> Option<NaiveDate> {
    let value = std::env::var(season::TODAY_VARIABLE).ok();
    season::fixed_today(value.as_deref()).unwrap_or_else(|problem| {
        compass_log::warn(&problem);
        None
    })
}

pub(crate) fn flush_settings(app: &AppHandle, attempt: u64) -> Result<(), String> {
    match app.try_state::<SettingsWorker>() {
        Some(worker) => worker.flush(attempt),
        None => Ok(()),
    }
}

pub(crate) fn unseal_settings(app: &AppHandle, attempt: u64) {
    if let Some(worker) = app.try_state::<SettingsWorker>() {
        worker.unseal(attempt);
    }
}

struct SettingsFile {
    path: std::path::PathBuf,
    saved: Mutex<Settings>,
}

impl SettingsFile {
    fn saved(&self) -> Settings {
        self.saved
            .lock()
            .unwrap_or_else(|lock| lock.into_inner())
            .clone()
    }

    fn remember(&self, settings: &Settings) {
        *self.saved.lock().unwrap_or_else(|lock| lock.into_inner()) = settings.clone();
    }
}

pub(crate) fn notify(app: &AppHandle, severity: Severity, code: Option<&str>, message: &str) {
    for line in message.lines() {
        compass_log::write(severity, code, line);
    }
    let _ = app
        .notification()
        .builder()
        .title("Compass")
        .body(message)
        .show();
}

fn start_log() {
    let Some(local) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let dir = std::path::Path::new(&local).join("Compass").join("logs");
    if let Err(error) = compass_log::init(&dir, "compass-ui.log", cfg!(debug_assertions)) {
        eprintln!("compass-ui: cannot open the launcher log: {error}");
    }
    compass_log::info(&format!(
        "Compass launcher starting (version {})",
        env!("CARGO_PKG_VERSION")
    ));
}

pub fn run() {
    start_log();
    let hidden = std::env::args().any(|argument| argument == HIDDEN_ARGUMENT);
    let stay_open = stay_open();
    let windows_settings = Arc::new(WindowsSettingsLoader::default());
    let icons = Arc::new(Icons::new(Arc::clone(&windows_settings)));
    let app = tauri::Builder::default()
        // First, so a second launch only shows this one's window.
        .plugin(tauri_plugin_single_instance::init(
            |app, _arguments, _cwd| show(app),
        ))
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        // Asynchronous: a synchronous handler runs on the UI thread, where a slow
        // shell extension would freeze typing.
        .register_asynchronous_uri_scheme_protocol("icon", move |_context, request, responder| {
            icons.handle(request, responder)
        })
        .invoke_handler(tauri::generate_handler![
            commands::hide,
            commands::appearance,
            commands::search,
            commands::probe,
            commands::parse,
            window::set_view,
            commands::open,
            commands::reveal,
            commands::copy_path,
            commands::copy_text,
            commands::drag,
            commands::drag_cancel,
            commands::index_status,
            commands::drive_names,
            preferences::open_settings_file,
            preferences::settings_open,
            preferences::settings_edit,
            preferences::settings_commit,
            preferences::settings_close,
            preferences::settings_record,
            preferences::settings_set_hotkey,
            preferences::settings_taken,
            preferences::window_keys,
            preferences::settings_view,
            preferences::clear_history,
            preferences::check_updates,
            preferences::install_update,
            preferences::update_status,
            preferences::open_log_folder
        ])
        .on_window_event(move |window, event| match event {
            WindowEvent::Focused(false) if !stay_open && !crate::drag::carrying() => {
                hide_window(window.app_handle())
            }
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                hide_window(window.app_handle());
            }
            _ => {}
        })
        .setup(move |app| {
            setup(app.handle(), hidden, windows_settings)?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("the launcher could not start");
    app.run(|_app, event| {
        if let RunEvent::ExitRequested { api, code, .. } = event {
            if code.is_none() {
                api.prevent_exit();
            }
        }
    });
}

fn setup(
    app: &AppHandle,
    hidden: bool,
    windows_settings: Arc<WindowsSettingsLoader>,
) -> tauri::Result<()> {
    let app_data = std::env::var_os("APPDATA")
        .map(std::path::PathBuf::from)
        .map_or_else(|| app.path().config_dir(), Ok)?;
    let file = settings::path(&app_data);
    let (settings, file_problem) = settings::load(&file);
    compass_log::info(&format!("settings read from {}", file.display()));
    let mut notices: Vec<String> = file_problem
        .iter()
        .map(|problem| problem.notice())
        .collect();
    app.manage(SettingsFile {
        path: file.clone(),
        saved: Mutex::new(settings.clone()),
    });
    app.manage(HotkeyGate::default());
    app.manage(KeySnapshot::new(WindowKeys::unprobed(&settings)));

    app.manage(Mutex::new(Geometry {
        view: WindowView::Bar,
        expanded_height: layout::expanded_height(layout::MAX_ROWS),
        alert_height: layout::ALERT_HEIGHT,
    }));
    let options = Arc::new(LiveOptions::new(Options {
        limit: settings.limit,
        fuzzy: settings.fuzzy,
        multi_word: settings.multi_word,
        windows_settings: settings.windows_settings,
    }));
    app.manage(Arc::clone(&options));
    let mut start = Start {
        file: file_problem,
        ..Start::default()
    };
    let opened = Arc::new(crate::opened::Shared::default());
    let (bar, history_problem) =
        Bar::start(Arc::clone(&options), Arc::clone(&opened), settings.history);
    app.manage(bar);
    if let Some(problem) = history_problem {
        compass_log::warn(&problem);
        start.warnings.insert(Field::History, problem);
    }
    let local_app_data = std::env::var_os("LOCALAPPDATA").map(std::path::PathBuf::from);
    let rates = Arc::new(CurrencyRates::new(
        settings.currency,
        local_app_data.as_deref(),
    ));
    app.manage(Arc::clone(&rates));
    CurrencyRates::start(rates);

    app.manage(Arc::clone(&windows_settings));
    if settings.windows_settings {
        windows_settings.start();
    }

    let window = create_window(app)?;
    let catalog = match CatalogHandle::start() {
        Ok(catalog) => {
            app.manage(catalog.clone());
            Some(catalog)
        }
        Err(error) => {
            compass_log::warn(&format!("the app catalog cannot start: {error}"));
            None
        }
    };
    let page = window.clone();
    match Searcher::start(
        Arc::clone(&options),
        move || {
            catalog
                .as_ref()
                .map(CatalogHandle::current)
                .unwrap_or_default()
        },
        move || windows_settings.current(),
        opened,
        move |answer| {
            let _ = match answer {
                Answer::Search(reply) => page.emit("compass://results", reply),
                Answer::Service(reply) => page.emit("compass://service", reply),
            };
        },
    ) {
        Ok(searcher) => {
            app.manage(searcher);
        }
        Err(error) => notices.push(format!("searching is unavailable: {error}")),
    }
    let subclassed = forbid_resizing(&window);
    if let Err(error) = &subclassed {
        compass_log::warn(&format!(
            "the window's edges may still resize it, and Alt may swallow the next key: {error}"
        ));
    }
    resize::install(&window, subclassed.is_ok());
    if subclassed.is_ok() {
        crate::fade::install();
    }
    if let Err(error) = allow_dragging(&window) {
        compass_log::warn(&format!("results cannot be dragged: {error}"));
    }
    let backdrop = windows_version::OsVersion::current().build >= WINDOWS_11_BUILD;
    if backdrop {
        window.set_effects(EffectsBuilder::new().effect(Effect::Acrylic).build())?;
        if let Err(error) = remove_border(&window) {
            compass_log::warn(&format!("cannot remove the window border: {error}"));
        }
    }
    let look = Look::new(
        settings.theme.forced(),
        backdrop,
        settings.seasonal,
        fixed_today(),
        chrono::Local::now().date_naive(),
    );
    window.set_theme(match settings.theme {
        settings::Theme::System => None,
        settings::Theme::Light => Some(tauri::Theme::Light),
        settings::Theme::Dark => Some(tauri::Theme::Dark),
    })?;
    let _ = window.emit("compass://appearance", look.current());
    app.manage(Mutex::new(look));

    let (active, refusal) = register_hotkey(app, &settings.hotkey);
    if let Some(active) = &active {
        compass_log::info(&format!("hotkey {active} registered"));
    }
    if let Some(refusal) = &refusal {
        notices.push(start_notice(
            settings.hotkey.trim(),
            refusal,
            active.as_deref(),
        ));
    }
    start.hotkey = refusal;
    tray(app, active.as_deref(), &settings)?;
    if let Some(problem) = sync_autostart(&settings) {
        compass_log::warn(&problem);
        start.errors.insert(Field::Autostart, problem);
    }
    Updates::start(app);
    let kept = start.clone();
    match SettingsWorker::start(app, file, settings, active, is_installed_copy(), start) {
        Ok(worker) => {
            app.manage(worker);
        }
        Err(error) => {
            notices.extend(kept.messages().cloned());
            notices.push(format!("the settings cannot be changed here: {error}"));
        }
    }

    if !notices.is_empty() {
        notify(app, Severity::Warning, None, &notices.join("\n"));
    }
    if !hidden {
        show(app);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
