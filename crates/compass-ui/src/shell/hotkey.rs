use super::window::toggle;
use crate::platform::hotkeys;
use crate::settings::editor::{start_in_slot, RecordedHotkey, Refusal, Slot, SlotStart};
use crate::settings::{self, HotkeyField};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_global_shortcut::{
    Error as ShortcutError, GlobalShortcutExt, Shortcut, ShortcutEvent, ShortcutState,
};

const ALREADY_REGISTERED: &str = "HotKey already registered: ";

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

    fn accepted_id(&self) -> Option<u32> {
        self.accepted().map(|(id, _)| id)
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

// Windows calls it on the UI thread, where this runs at once; X11 on a thread of the plugin.
pub(super) fn on_hotkey(app: &AppHandle, shortcut: &Shortcut, event: ShortcutEvent) {
    if event.state != ShortcutState::Pressed {
        return;
    }
    let (handle, id) = (app.clone(), shortcut.id());
    let _ = app.run_on_main_thread(move || {
        if !recorded(&handle, id) && handle.state::<HotkeyGate>().accepted_id() == Some(id) {
            toggle(&handle);
        }
    });
}

// The desktop runs the hotkey itself and says only that it was pressed.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn on_desktop_hotkey(app: &AppHandle) {
    let accepted = app.state::<HotkeyGate>().accepted_id();
    if !accepted.is_some_and(|id| recorded(app, id)) {
        toggle(app);
    }
}

fn recorded(app: &AppHandle, id: u32) -> bool {
    let visible = app
        .get_webview_window("main")
        .is_some_and(|window| window.is_visible().unwrap_or(false));
    let recorded = app.state::<HotkeyGate>().recorded(id).filter(|_| visible);
    let is_recorded = recorded.is_some();
    if let Some(recorded) = recorded {
        let _ = app.emit("compass://hotkey-recorded", recorded);
    }
    is_recorded
}

// A desktop may write a combination in a way that is not one of ours: it is shown, not compared.
pub(super) fn id_of(hotkey: &str) -> u32 {
    parse_shortcut(hotkey).map_or(0, |shortcut| shortcut.id())
}

pub(super) fn start(
    app: &AppHandle,
    slot: &mut Option<Box<dyn Slot + Send>>,
    field: HotkeyField,
    configured: &str,
) -> SlotStart {
    let Some(slot) = slot else {
        if hotkeys::of_desktop().is_some() {
            return SlotStart::default();
        }
        let (active, refusal) = register_hotkey(app, configured);
        return SlotStart {
            active,
            refusal,
            ..SlotStart::default()
        };
    };
    let started = start_in_slot(slot.as_mut(), field, configured);
    if let Some(active) = &started.active {
        app.state::<HotkeyGate>().accept(id_of(active), active);
    }
    started
}

fn refusal(error: &ShortcutError) -> Refusal {
    let detail = error.to_string();
    match error {
        // The plugin passes global-hotkey's AlreadyRegistered on as its text only.
        ShortcutError::GlobalHotkey(text) if text.starts_with(ALREADY_REGISTERED) => {
            Refusal::Taken(detail)
        }
        _ => Refusal::Failed(detail),
    }
}

// The one that this copy has taken itself, where programs can.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn grabbed(app: &AppHandle) -> Option<String> {
    hotkeys::usable().ok()?;
    let (_, hotkey) = app.state::<HotkeyGate>().accepted()?;
    Some(hotkey).filter(|hotkey| !hotkey.is_empty())
}

pub(crate) fn unregister(app: &AppHandle, hotkey: &str) -> Result<(), String> {
    let shortcut = parse_shortcut(hotkey)?;
    app.global_shortcut()
        .unregister(shortcut)
        .map_err(|error| error.to_string())
}

pub(crate) fn register(app: &AppHandle, hotkey: &str) -> Result<Shortcut, Refusal> {
    let shortcut = parse_shortcut(hotkey).map_err(Refusal::Failed)?;
    hotkeys::usable().map_err(Refusal::Failed)?;
    app.global_shortcut()
        .on_shortcut(shortcut, on_hotkey)
        .map_err(|error| refusal(&error))?;
    Ok(shortcut)
}

fn register_hotkey(app: &AppHandle, configured: &str) -> (Option<String>, Option<Refusal>) {
    let mut configured_refusal = None;
    for (index, candidate) in settings::hotkey_candidates(configured)
        .into_iter()
        .enumerate()
    {
        match register(app, &candidate) {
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

#[cfg(all(test, windows))]
mod tests;
