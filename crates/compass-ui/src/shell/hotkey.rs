use super::window::toggle;
use crate::platform::hotkeys;
use crate::settings;
use crate::settings::editor::{RecordedHotkey, Refusal};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutEvent, ShortcutState};

pub(super) struct HotkeyGate {
    accepted: Mutex<Option<(u32, String)>>,
    hide_epoch: AtomicU64,
    recording: Mutex<Option<Recording>>,
}

pub(super) struct Recording {
    pub(super) epoch: u64,
    pub(super) session: u64,
    pub(super) attempt: u64,
    pub(super) captured: Vec<(u32, String)>,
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

    pub(super) fn epoch(&self) -> u64 {
        self.hide_epoch.load(Ordering::SeqCst)
    }

    pub(super) fn record(&self, recording: Option<Recording>) {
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

pub(crate) fn parse_shortcut(hotkey: &str) -> Result<Shortcut, String> {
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

pub(super) fn register_hotkey(
    app: &AppHandle,
    configured: &str,
) -> (Option<String>, Option<Refusal>) {
    let mut configured_refusal = None;
    for (index, candidate) in settings::hotkey_candidates(configured)
        .into_iter()
        .enumerate()
    {
        let registered = parse_shortcut(&candidate)
            .map_err(Refusal::Failed)
            .and_then(|shortcut| {
                app.global_shortcut()
                    .on_shortcut(shortcut, on_hotkey)
                    .map(|()| shortcut)
                    .map_err(|error| hotkeys::refusal(&error))
            });
        match registered {
            Ok(shortcut) => {
                app.state::<HotkeyGate>().accept(shortcut.id(), &candidate);
                return (Some(candidate), configured_refusal);
            }
            Err(refusal) => {
                compass_log::warn(&format!(
                    "hotkey {candidate} cannot be registered: {}",
                    refusal.detail()
                ));
                if index == 0 {
                    configured_refusal = Some(refusal);
                }
            }
        }
    }
    (None, configured_refusal)
}
