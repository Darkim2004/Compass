use super::commands::{self, refresh_searches, Bar};
use super::tray::{autostart, open_settings, open_settings_path};
use super::window::toggle;
use super::{change_look, notify, probe, SettingsFile};
use crate::actions;
use crate::catalog::watch::{self, Timing, Watched};
use crate::rates::CurrencyRates;
use crate::search::LiveOptions;
use crate::settings::editor::{
    Editor, Host, Probe, RecordAnswer, RecordedHotkey, Refusal, Start, View, WindowKeys,
};
use crate::settings::{self, Edit, Field, Settings, Theme};
use crate::update::{CheckOutcome, UpdateSnapshot, Updates};
use crate::windows_settings::load::Loaded as WindowsSettingsLoader;
use compass_core::condition::code;
use compass_core::Severity;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use tauri::menu::MenuItem;
use tauri::{AppHandle, Emitter, Manager, State, Wry};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutEvent, ShortcutState};

pub(super) struct HotkeyGate {
    accepted: Mutex<Option<(u32, String)>>,
    hide_epoch: AtomicU64,
    recording: Mutex<Option<Recording>>,
}

struct Recording {
    epoch: u64,
    session: u64,
    attempt: u64,
    captured: Vec<(u32, String)>,
}

impl Default for HotkeyGate {
    fn default() -> Self {
        Self {
            accepted: Mutex::new(None),
            hide_epoch: AtomicU64::new(1),
            recording: Mutex::new(None),
        }
    }
}

impl HotkeyGate {
    pub(super) fn accept(&self, id: u32, hotkey: &str) {
        *self
            .accepted
            .lock()
            .unwrap_or_else(|lock| lock.into_inner()) = Some((id, hotkey.to_owned()));
    }

    fn accepted(&self) -> Option<(u32, String)> {
        self.accepted
            .lock()
            .unwrap_or_else(|lock| lock.into_inner())
            .clone()
    }

    pub(super) fn hidden(&self) {
        self.hide_epoch.fetch_add(1, Ordering::SeqCst);
    }

    fn epoch(&self) -> u64 {
        self.hide_epoch.load(Ordering::SeqCst)
    }

    fn record(&self, recording: Option<Recording>) {
        *self
            .recording
            .lock()
            .unwrap_or_else(|lock| lock.into_inner()) = recording;
    }

    fn recorded(&self, id: u32) -> Option<RecordedHotkey> {
        let accepted = self.accepted();
        let recording = self
            .recording
            .lock()
            .unwrap_or_else(|lock| lock.into_inner());
        let recording = recording
            .as_ref()
            .filter(|recording| recording.epoch == self.epoch())?;
        let hotkey = accepted
            .into_iter()
            .chain(recording.captured.iter().cloned())
            .find(|(held, _)| *held == id)?
            .1;
        Some(RecordedHotkey {
            session: recording.session,
            attempt: recording.attempt,
            hotkey,
        })
    }
}

pub(super) struct KeySnapshot(Mutex<WindowKeys>);

impl KeySnapshot {
    pub(super) fn new(keys: WindowKeys) -> Self {
        Self(Mutex::new(keys))
    }

    fn replace(&self, keys: WindowKeys) {
        *self.0.lock().unwrap_or_else(|lock| lock.into_inner()) = keys;
    }

    fn current(&self) -> WindowKeys {
        self.0
            .lock()
            .unwrap_or_else(|lock| lock.into_inner())
            .clone()
    }
}

pub(super) struct TrayItems {
    pub(super) show: MenuItem<Wry>,
    pub(super) clear_history: MenuItem<Wry>,
}

pub(super) fn parse_shortcut(hotkey: &str) -> Result<Shortcut, String> {
    settings::hotkey_for_parser(hotkey)
        .parse::<Shortcut>()
        .map_err(|error| error.to_string())
}

pub(super) fn on_hotkey(app: &AppHandle, shortcut: &Shortcut, event: ShortcutEvent) {
    if event.state != ShortcutState::Pressed {
        return;
    }
    let gate = app.state::<HotkeyGate>();
    let visible = app
        .get_webview_window("main")
        .is_some_and(|window| window.is_visible().unwrap_or(false));
    if let Some(recorded) = gate.recorded(shortcut.id()).filter(|_| visible) {
        let _ = app.emit("compass://hotkey-recorded", recorded);
        return;
    }
    if gate.accepted().is_some_and(|(id, _)| id == shortcut.id()) {
        toggle(app);
    }
}

struct ShellHost {
    app: AppHandle,
    path: PathBuf,
}

impl ShellHost {
    fn set_theme(&self, theme: Theme) {
        let Some(window) = self.app.get_webview_window("main") else {
            return;
        };
        let _ = window.set_theme(match theme {
            Theme::System => None,
            Theme::Light => Some(tauri::Theme::Light),
            Theme::Dark => Some(tauri::Theme::Dark),
        });
        change_look(&self.app, |look, _| look.set_theme(theme.forced()));
    }

    fn update_options(&self, change: impl FnOnce(&mut crate::search::Options)) {
        if let Some(generation) = self.app.state::<Arc<LiveOptions>>().update(change) {
            let _ = self.app.emit("compass://options", generation);
        }
    }
}

impl Host for ShellHost {
    fn read(&mut self) -> Result<Option<String>, String> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }

    fn write(&mut self, settings: &Settings) -> Result<(), String> {
        settings::write(&self.path, settings).map_err(|error| format!("{error:#}"))?;
        self.app.state::<SettingsFile>().remember(settings);
        Ok(())
    }

    fn apply(&mut self, field: Field, settings: &Settings) -> Result<Option<String>, String> {
        let mut warning = None;
        match field {
            Field::Hotkey => {}
            Field::Theme => self.set_theme(settings.theme),
            Field::Seasonal => change_look(&self.app, |look, today| {
                look.set_seasonal(settings.seasonal, today)
            }),
            Field::Limit => self.update_options(|options| options.limit = settings.limit),
            Field::Fuzzy => self.update_options(|options| options.fuzzy = settings.fuzzy),
            Field::MultiWord => {
                self.update_options(|options| options.multi_word = settings.multi_word)
            }
            Field::WindowsSettings => {
                if settings.windows_settings {
                    self.app.state::<Arc<WindowsSettingsLoader>>().start();
                }
                self.update_options(|options| options.windows_settings = settings.windows_settings);
            }
            Field::Autostart => autostart(settings.autostart)?,
            Field::Currency => {
                if self
                    .app
                    .state::<Arc<CurrencyRates>>()
                    .set_enabled(settings.currency)
                {
                    let _ = self.app.emit("compass://reparse", ());
                }
            }
            Field::History => {
                warning = self.app.state::<Bar>().set_history(settings.history);
                refresh_searches(&self.app);
                let _ = self
                    .app
                    .state::<TrayItems>()
                    .clear_history
                    .set_enabled(settings.history);
            }
            Field::Updates => self.app.state::<Updates>().set_automatic(settings.updates),
            Field::OpenKey | Field::OpenFolderKey | Field::CopyPathKey => {}
        }
        compass_log::info(&format!("settings: {field:?} applied"));
        Ok(warning)
    }

    fn preview_theme(&mut self, theme: Theme) {
        self.set_theme(theme);
    }

    fn shortcut(&self, hotkey: &str) -> Result<u32, String> {
        parse_shortcut(hotkey).map(|shortcut| shortcut.id())
    }

    fn same_key(&self, hotkey: &str, other: &str) -> bool {
        match (parse_shortcut(hotkey), parse_shortcut(other)) {
            (Ok(hotkey), Ok(other)) => probe::same_key(hotkey.key, other.key),
            _ => false,
        }
    }

    fn same_chord(&self, hotkey: &str, other: &str) -> bool {
        match (parse_shortcut(hotkey), parse_shortcut(other)) {
            (Ok(hotkey), Ok(other)) => probe::same_chord(&hotkey, &other),
            _ => false,
        }
    }

    fn probe(&mut self, hotkey: &str, virtual_key: u32) -> Probe {
        match parse_shortcut(hotkey) {
            Ok(shortcut) => probe::probe(&shortcut, virtual_key),
            Err(error) => Probe::Failed(error),
        }
    }

    fn register(&mut self, hotkey: &str) -> Result<(), Refusal> {
        let shortcut = parse_shortcut(hotkey).map_err(Refusal::Failed)?;
        self.app
            .global_shortcut()
            .on_shortcut(shortcut, on_hotkey)
            .map_err(|error| probe::refusal(&error))
    }

    fn unregister(&mut self, hotkey: &str) -> Result<(), String> {
        let shortcut = parse_shortcut(hotkey)?;
        self.app
            .global_shortcut()
            .unregister(shortcut)
            .map_err(|error| error.to_string())
    }

    fn publish(&mut self, hotkey: &str) {
        if let Ok(shortcut) = parse_shortcut(hotkey) {
            self.app.state::<HotkeyGate>().accept(shortcut.id(), hotkey);
        }
        compass_log::info(&format!("hotkey {hotkey} registered"));
        let _ = self
            .app
            .state::<TrayItems>()
            .show
            .set_accelerator(Some(hotkey));
        if let Some(tray) = self.app.tray_by_id("compass") {
            let _ = tray.set_tooltip(Some(format!("Compass ({hotkey})")));
        }
    }

    fn keys(&mut self, keys: &WindowKeys) {
        let listed: Vec<String> = keys
            .keys
            .iter()
            .map(|key| match key.taken {
                Some(_) => format!("{} (taken)", key.text),
                None => key.text.clone(),
            })
            .collect();
        compass_log::info(&format!("window keys: {}", listed.join(", ")));
        self.app.state::<KeySnapshot>().replace(keys.clone());
        let _ = self.app.emit("compass://keys", keys);
    }

    fn notify(&mut self, message: &str) {
        notify(&self.app, Severity::Warning, None, message);
    }

    fn warn(&mut self, message: &str) {
        compass_log::warn(message);
    }
}

type Reply<T> = SyncSender<T>;

enum Message {
    Open(Reply<View>),
    Edit(u64, Edit, Reply<Option<View>>),
    Commit(u64, Reply<Option<View>>),
    Close(u64, Reply<()>),
    Record(u64, bool, u64, Reply<RecordAnswer>),
    Taken(u64, Field, String, u32, Reply<Option<View>>),
    View(u64, Reply<Option<View>>),
    SetHotkey(u64, String, Reply<Option<View>>),
    Flush(u64, Reply<Result<(), String>>),
    Unseal(u64),
    Shown,
    Hide,
    Reload,
    OpenFile,
}

const RELOAD_TIMING: Timing = Timing {
    settle: std::time::Duration::from_millis(300),
    again: std::time::Duration::from_secs(10),
    retry: std::time::Duration::from_secs(60),
};

pub(super) struct SettingsWorker {
    sender: Mutex<Sender<Message>>,
}

impl SettingsWorker {
    pub(super) fn start(
        app: &AppHandle,
        path: PathBuf,
        settings: Settings,
        active: Option<String>,
        installed: bool,
        start: Start,
    ) -> std::io::Result<Self> {
        let (sender, messages) = mpsc::channel::<Message>();
        let folder = path.parent().map(PathBuf::from);
        let mut host = ShellHost {
            app: app.clone(),
            path,
        };
        let mut editor = Editor::new(settings, active, installed, start);
        std::thread::Builder::new()
            .name("compass-settings".into())
            .spawn(move || {
                let mut session_epoch = 0;
                editor.refresh_keys(&mut host);
                for message in messages {
                    handle(&mut editor, &mut host, &mut session_epoch, message);
                }
            })?;
        if let Some(folder) = folder {
            watch_file(folder, &sender);
        }
        Ok(Self {
            sender: Mutex::new(sender),
        })
    }

    pub(super) fn hidden(&self) {
        self.send(Message::Hide);
    }

    pub(super) fn shown(&self) {
        self.send(Message::Shown);
    }

    pub(super) fn open_file(&self) {
        self.send(Message::OpenFile);
    }

    pub(super) fn flush(&self, attempt: u64) -> Result<(), String> {
        // A rendezvous: the worker's send succeeds only if this call is still waiting.
        let (reply, answer) = mpsc::sync_channel(0);
        if !self.send(Message::Flush(attempt, reply)) {
            return Err("the settings are unavailable".into());
        }
        match answer.recv_timeout(FLUSH_PATIENCE) {
            Ok(saved) => saved,
            Err(_) => {
                self.unseal(attempt);
                Err("the settings did not answer".into())
            }
        }
    }

    pub(super) fn unseal(&self, attempt: u64) {
        self.send(Message::Unseal(attempt));
    }

    fn send(&self, message: Message) -> bool {
        self.sender
            .lock()
            .unwrap_or_else(|lock| lock.into_inner())
            .send(message)
            .is_ok()
    }

    async fn ask<T: Send + 'static>(
        &self,
        message: impl FnOnce(Reply<T>) -> Message,
    ) -> Result<T, String> {
        let (reply, answer) = mpsc::sync_channel(1);
        if !self.send(message(reply)) {
            return Err("the settings are unavailable".into());
        }
        tauri::async_runtime::spawn_blocking(move || answer.recv())
            .await
            .map_err(|error| error.to_string())?
            .map_err(|_| "the settings are unavailable".into())
    }
}

fn handle(editor: &mut Editor, host: &mut ShellHost, session_epoch: &mut u64, message: Message) {
    let app = host.app.clone();
    let gate = app.state::<HotkeyGate>();
    match message {
        Message::Open(reply) => {
            *session_epoch = gate.epoch();
            let _ = reply.send(editor.open(host));
        }
        Message::Edit(session, edit, reply) => {
            let _ = reply.send(editor.edit(host, session, edit));
        }
        Message::Commit(session, reply) => {
            let _ = reply.send(editor.commit(host, session));
        }
        Message::Close(session, reply) => {
            if editor.is_latest(session) {
                gate.record(None);
            }
            editor.close(host, session);
            let _ = reply.send(());
        }
        Message::Record(session, on, attempt, reply) => {
            if !on && editor.is_latest(session) {
                gate.record(None);
            }
            let allowed = editor.record(host, session, on);
            if allowed == Some(true) {
                gate.record(Some(Recording {
                    epoch: *session_epoch,
                    session,
                    attempt,
                    captured: editor.captured(host),
                }));
            }
            let _ = reply.send(RecordAnswer {
                recording: allowed == Some(true),
                view: allowed.map(|_| editor.view()),
            });
        }
        Message::Taken(session, field, hotkey, virtual_key, reply) => {
            let _ = reply.send(editor.taken(host, session, field, &hotkey, virtual_key));
        }
        Message::View(session, reply) => {
            let _ = reply.send(editor.current(session));
        }
        Message::SetHotkey(session, hotkey, reply) => {
            if editor.is_latest(session) {
                gate.record(None);
            }
            let _ = reply.send(editor.set_hotkey(host, session, &hotkey));
        }
        Message::Flush(attempt, reply) => {
            let flushed = editor.flush(host, attempt);
            let delivered = reply
                .send(flushed.clone().map_err(|failure| failure.to_string()))
                .is_ok();
            if let (true, Err(failure)) = (delivered, flushed) {
                editor.told(failure);
            }
        }
        Message::Unseal(attempt) => editor.unseal(attempt),
        Message::Shown => editor.refresh_keys(host),
        Message::Hide => {
            gate.record(None);
            editor.hide(host);
        }
        Message::Reload => editor.reload(host),
        Message::OpenFile => match editor.recreate(host) {
            Ok(()) => open_settings_path(&app, &host.path),
            Err(failure) => {
                notify(
                    &app,
                    Severity::Error,
                    Some(code::ACTION_FAILED),
                    &format!("Cannot recreate {}: {failure}", host.path.display()),
                );
                editor.told(failure);
            }
        },
    }
}

fn watch_file(folder: PathBuf, sender: &Sender<Message>) {
    let (changed, opened) = (sender.clone(), sender.clone());
    let watched = vec![Watched {
        folder,
        subtree: false,
        writes: true,
    }];
    let started = watch::spawn(
        "compass-settings-watch",
        watched,
        RELOAD_TIMING,
        move || {
            let _ = changed.send(Message::Reload);
        },
        // A save made between the start's read and the watch's opening left no notification.
        move || {
            let _ = opened.send(Message::Reload);
            false
        },
    );
    if let Err(error) = started {
        compass_log::warn(&format!(
            "settings: cannot watch the settings file, hand edits apply when Settings opens: {error}"
        ));
    }
}

const STALE: &str = "stale";
const FLUSH_PATIENCE: std::time::Duration = std::time::Duration::from_secs(10);

#[tauri::command]
pub(super) async fn settings_open(worker: State<'_, SettingsWorker>) -> Result<View, String> {
    worker.ask(Message::Open).await
}

#[tauri::command]
pub(super) async fn settings_edit(
    worker: State<'_, SettingsWorker>,
    session: u64,
    edit: Edit,
) -> Result<View, String> {
    worker
        .ask(|reply| Message::Edit(session, edit, reply))
        .await?
        .ok_or_else(|| STALE.into())
}

#[tauri::command]
pub(super) async fn settings_commit(
    worker: State<'_, SettingsWorker>,
    session: u64,
) -> Result<View, String> {
    worker
        .ask(|reply| Message::Commit(session, reply))
        .await?
        .ok_or_else(|| STALE.into())
}

#[tauri::command]
pub(super) async fn settings_close(
    worker: State<'_, SettingsWorker>,
    session: u64,
) -> Result<(), String> {
    worker.ask(|reply| Message::Close(session, reply)).await
}

#[tauri::command]
pub(super) async fn settings_record(
    worker: State<'_, SettingsWorker>,
    session: u64,
    on: bool,
    attempt: u64,
) -> Result<RecordAnswer, String> {
    worker
        .ask(|reply| Message::Record(session, on, attempt, reply))
        .await
}

#[tauri::command]
pub(super) async fn settings_taken(
    worker: State<'_, SettingsWorker>,
    session: u64,
    field: Field,
    hotkey: String,
    virtual_key: u32,
) -> Result<Option<View>, String> {
    worker
        .ask(|reply| Message::Taken(session, field, hotkey, virtual_key, reply))
        .await
}

#[tauri::command]
pub(super) fn window_keys(keys: State<'_, KeySnapshot>) -> WindowKeys {
    keys.current()
}

#[tauri::command]
pub(super) async fn settings_view(
    worker: State<'_, SettingsWorker>,
    session: u64,
) -> Result<Option<View>, String> {
    worker.ask(|reply| Message::View(session, reply)).await
}

#[tauri::command]
pub(super) async fn settings_set_hotkey(
    worker: State<'_, SettingsWorker>,
    session: u64,
    hotkey: String,
) -> Result<View, String> {
    worker
        .ask(|reply| Message::SetHotkey(session, hotkey, reply))
        .await?
        .ok_or_else(|| STALE.into())
}

#[tauri::command]
pub(super) async fn clear_history(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || commands::clear_history(&app))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(super) async fn check_updates(app: AppHandle) -> Result<CheckOutcome, String> {
    tauri::async_runtime::spawn_blocking(move || Updates::check_from_page(&app))
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub(super) async fn install_update(app: AppHandle, version: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || Updates::install_from_page(&app, &version))
        .await
        .map_err(|error| error.to_string())?
}

#[tauri::command]
pub(super) fn update_status(updates: State<'_, Updates>) -> UpdateSnapshot {
    updates.snapshot()
}

#[tauri::command]
pub(super) fn open_settings_file(app: AppHandle) {
    open_settings(&app);
}

#[tauri::command]
pub(super) async fn open_log_folder() -> Result<(), String> {
    let log = std::env::var_os("LOCALAPPDATA")
        .map(|local| {
            PathBuf::from(local)
                .join("Compass")
                .join("logs")
                .join("compass-ui.log")
        })
        .ok_or("LOCALAPPDATA is not set")?;
    let path = log.to_string_lossy().into_owned();
    tauri::async_runtime::spawn_blocking(move || actions::reveal(&path))
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| format!("{error:#}"))
}
