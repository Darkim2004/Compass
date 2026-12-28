use super::keys::{window_key, Key};
use super::{
    duplicate_window_key, hotkey_candidates, key_label, parse_onto, Edit, Field, FileProblem,
    HotkeyField, Patch, Settings, Theme, WINDOW_KEYS,
};
use serde::Serialize;
use std::collections::BTreeMap;

pub const SYSTEM_CHORDS: [&str; 4] = [
    "Alt+Space",
    "Alt+Shift+Space",
    "Win+Alt+Space",
    "Win+Alt+Shift+Space",
];

const APPLIED_FIELDS: [Field; 13] = [
    Field::Theme,
    Field::Seasonal,
    Field::Limit,
    Field::Autostart,
    Field::Fuzzy,
    Field::MultiWord,
    Field::Currency,
    Field::WindowsSettings,
    Field::History,
    Field::Updates,
    Field::OpenKey,
    Field::OpenFolderKey,
    Field::CopyPathKey,
];

// A desktop's own list of shortcuts, where the hotkey is one entry that may also be changed there.
pub trait Slot {
    fn read(&mut self) -> Result<Option<String>, String>;
    fn replace(&mut self, hotkey: &str) -> Result<String, Refusal>;
    fn remove(&mut self) -> Result<(), String>;
    fn outlives_the_launcher(&self) -> bool {
        true
    }
    // An entry that is gone was removed there, unless the launcher never added one.
    fn was_added(&self) -> bool {
        true
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SlotStart {
    pub active: Option<String>,
    pub save: Option<String>,
    pub refusal: Option<Refusal>,
    pub notice: Option<String>,
}

impl SlotStart {
    // A file that could not be read may say anything of the hotkey.
    pub fn to_save(&self, slot: &dyn Slot, field: HotkeyField) -> Option<String> {
        let was_read = field != HotkeyField::Unknown;
        let is_behind = !was_read && self.refusal.is_none() && slot.outlives_the_launcher();
        let in_force = || self.active.clone().unwrap_or_default();
        self.save.clone().or_else(|| is_behind.then(in_force))
    }
}

pub fn start_in_slot(slot: &mut dyn Slot, field: HotkeyField, configured: &str) -> SlotStart {
    let configured = configured.trim();
    if !slot.outlives_the_launcher() {
        return take_configured(slot, field, configured);
    }
    match slot.read() {
        Err(error) => SlotStart {
            refusal: Some(Refusal::Failed(error)),
            ..SlotStart::default()
        },
        Ok(Some(held)) => SlotStart {
            save: match field {
                HotkeyField::Unknown => None,
                HotkeyField::Set if held == configured => None,
                HotkeyField::Set | HotkeyField::Unset => Some(held.clone()),
            },
            active: Some(held),
            ..SlotStart::default()
        },
        Ok(None) => match field {
            HotkeyField::Unset => fill_slot(slot, configured),
            HotkeyField::Set if configured.is_empty() => SlotStart::default(),
            HotkeyField::Set if !slot.was_added() => fill_slot(slot, configured),
            HotkeyField::Set => SlotStart {
                save: Some(String::new()),
                notice: Some(format!(
                    "{configured} no longer opens Compass: the shortcut was removed from the system's settings. Choose another in Compass's Settings."
                )),
                ..SlotStart::default()
            },
            HotkeyField::Unknown => SlotStart::default(),
        },
    }
}

// The file alone knows it, and keeps it when another one has to do until the next start.
fn take_configured(slot: &mut dyn Slot, field: HotkeyField, configured: &str) -> SlotStart {
    if configured.is_empty() {
        return SlotStart::default();
    }
    let (active, refusal) = first_accepted(slot, configured);
    let is_first = field == HotkeyField::Unset;
    SlotStart {
        save: is_first.then(|| configured.to_owned()),
        notice: (is_first && refusal.is_none())
            .then(|| format!("{configured} opens Compass. Change it in Compass's Settings.")),
        active,
        refusal,
    }
}

fn fill_slot(slot: &mut dyn Slot, configured: &str) -> SlotStart {
    let (active, refusal) = first_accepted(slot, configured);
    let Some(active) = active else {
        return SlotStart {
            refusal,
            ..SlotStart::default()
        };
    };
    SlotStart {
        notice: Some(format!(
            "{active} opens Compass. It is now among the system's shortcuts; change it in Compass's Settings."
        )),
        save: Some(active.clone()),
        active: Some(active),
        refusal: None,
    }
}

fn first_accepted(slot: &mut dyn Slot, configured: &str) -> (Option<String>, Option<Refusal>) {
    let mut first_refusal = None;
    for candidate in hotkey_candidates(configured) {
        match slot.replace(&candidate) {
            Ok(active) => return (Some(active), first_refusal),
            Err(refusal) => {
                compass_log::warn(&format!(
                    "hotkey {candidate} cannot be added: {}",
                    refusal.detail()
                ));
                first_refusal.get_or_insert(refusal);
            }
        }
    }
    (None, first_refusal)
}

// The hotkey of a desktop that assigns it itself and does not let programs change it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "kind", content = "keys", rename_all = "snake_case")]
// Only Linux has such desktops.
#[cfg_attr(windows, allow(dead_code))]
pub enum DesktopHotkey {
    // As the desktop writes them, in the user's language.
    Keys(String),
    NoKeys,
    Unsupported,
}

pub trait Host {
    fn slot(&mut self) -> Option<&mut dyn Slot> {
        None
    }
    fn desktop_hotkey(&self) -> Option<DesktopHotkey> {
        None
    }
    fn has_tray(&self) -> bool;
    fn read(&mut self) -> Result<Option<String>, String>;
    fn write(&mut self, settings: &Settings) -> Result<(), String>;
    fn apply(&mut self, field: Field, settings: &Settings) -> Result<Option<String>, String>;
    fn preview_theme(&mut self, theme: Theme);
    fn shortcut(&self, hotkey: &str) -> Result<u32, String>;
    fn same_key(&self, hotkey: &str, other: &str) -> bool;
    fn same_chord(&self, hotkey: &str, other: &str) -> bool;
    fn register(&mut self, hotkey: &str) -> Result<(), Refusal>;
    fn unregister(&mut self, hotkey: &str) -> Result<(), String>;
    fn probe(&mut self, hotkey: &str, virtual_key: u32) -> Probe;
    fn publish(&mut self, hotkey: &str);
    fn keys(&mut self, keys: &WindowKeys);
    fn notify(&mut self, message: &str);
    fn warn(&mut self, message: &str);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Probe {
    Taken,
    Free,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    Taken(String),
    Failed(String),
}

impl Refusal {
    pub fn detail(&self) -> &str {
        match self {
            Refusal::Taken(detail) | Refusal::Failed(detail) => detail,
        }
    }
}

pub fn refused(hotkey: &str, refusal: &Refusal) -> String {
    let hotkey = match hotkey.trim() {
        "" => "The configured shortcut",
        hotkey => hotkey,
    };
    match refusal {
        Refusal::Taken(_) => format!("{hotkey} is used by another program"),
        Refusal::Failed(_) => format!("{hotkey} couldn't be registered"),
    }
}

pub fn start_notice(configured: &str, refusal: &Refusal, active: Option<&str>) -> String {
    let reason = refused(configured, refusal);
    match active {
        Some(active) => format!("{reason}; {active} is active."),
        None if cfg!(windows) => format!("{reason}; open Compass from its tray icon."),
        None => format!("{reason}; open Compass from the applications menu."),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    Read(String),
    Write(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Read(problem) | Failure::Write(problem) => formatter.write_str(problem),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Start {
    pub file: Option<FileProblem>,
    pub errors: BTreeMap<Field, String>,
    pub warnings: BTreeMap<Field, String>,
    pub hotkey: Option<Refusal>,
    pub hotkey_to_save: Option<String>,
}

impl Start {
    pub fn messages(&self) -> impl Iterator<Item = &String> {
        self.errors.values().chain(self.warnings.values())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "SettingsView"))]
pub struct View {
    pub session: u64,
    pub revision: u64,
    pub settings: Settings,
    pub active_hotkey: Option<String>,
    pub desktop_hotkey: Option<DesktopHotkey>,
    pub hotkey_error: Option<String>,
    pub refused: Option<FieldNote>,
    pub unsaved: Vec<Field>,
    pub errors: Vec<FieldNote>,
    pub warnings: Vec<FieldNote>,
    pub problem: Option<String>,
    pub installed: bool,
    pub tray: bool,
    pub version: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct FieldNote {
    pub field: Field,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct WindowKey {
    pub field: Field,
    pub text: String,
    pub virtual_key: u32,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub taken: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct WindowKeys {
    pub seq: u64,
    pub keys: Vec<WindowKey>,
}

impl WindowKeys {
    pub fn unprobed(settings: &Settings) -> Self {
        Self {
            seq: 0,
            keys: window_keys(settings, |_| None),
        }
    }
}

fn window_keys(
    settings: &Settings,
    mut taken: impl FnMut(&Key) -> Option<String>,
) -> Vec<WindowKey> {
    WINDOW_KEYS
        .iter()
        .filter_map(|(field, _, _)| {
            let key = window_key(settings.window_key(*field)?).ok()?;
            Some(WindowKey {
                field: *field,
                taken: taken(&key),
                text: key.text,
                virtual_key: key.virtual_key,
                ctrl: key.ctrl,
                alt: key.alt,
                shift: key.shift,
            })
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RecordAnswer {
    pub recording: bool,
    pub view: Option<View>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct RecordedHotkey {
    pub session: u64,
    pub attempt: u64,
    pub hotkey: String,
}

pub struct Editor {
    configured: Settings,
    hotkey_to_save: Option<String>,
    stale_hotkey: Option<String>,
    applied: Settings,
    active: Option<String>,
    desktop_hotkey: Option<DesktopHotkey>,
    tray: bool,
    pending: Patch,
    unsaved: bool,
    latest: u64,
    open: bool,
    revision: u64,
    cleanup: Vec<String>,
    capturing: Vec<String>,
    problem: Option<String>,
    failure_told: Option<Failure>,
    errors: BTreeMap<Field, String>,
    warnings: BTreeMap<Field, String>,
    hotkey_error: Option<String>,
    refused: Option<FieldNote>,
    keys: Option<WindowKeys>,
    sealed: Option<u64>,
    installed: bool,
}

enum Base {
    Readable {
        settings: Settings,
        missing: bool,
        stale: bool,
    },
    Unreadable(String),
}

impl Editor {
    pub fn new(settings: Settings, active: Option<String>, installed: bool, start: Start) -> Self {
        let refusal = start.hotkey;
        let failure_told = match &start.file {
            Some(problem @ (FileProblem::Unreadable(_) | FileProblem::Invalid(_))) => {
                Some(Failure::Read(problem.to_string()))
            }
            _ => None,
        };
        let mut editor = Self {
            applied: settings.clone(),
            configured: settings,
            hotkey_to_save: start.hotkey_to_save,
            stale_hotkey: None,
            active,
            desktop_hotkey: None,
            tray: false,
            pending: Patch::default(),
            unsaved: false,
            latest: 0,
            open: false,
            revision: 0,
            cleanup: Vec::new(),
            capturing: Vec::new(),
            problem: start.file.map(|problem| problem.to_string()),
            failure_told,
            errors: start.errors,
            warnings: start.warnings,
            hotkey_error: None,
            refused: None,
            keys: None,
            sealed: None,
            installed,
        };
        if let Some(refusal) = refusal {
            let configured = editor.configured.hotkey.trim().to_owned();
            editor.hotkey_error = Some(editor.unavailable(&configured, &refusal));
        }
        editor
    }

    // Before anything else reads the file: what it says of the hotkey is not what is in force.
    pub fn settle_start(&mut self, host: &mut impl Host) {
        if let Some(hotkey) = self.hotkey_to_save.clone() {
            host.publish(self.active.as_deref().unwrap_or_default());
            self.configured.hotkey = hotkey;
            self.sync(host);
        }
    }

    pub fn open(&mut self, host: &mut impl Host) -> View {
        self.latest += 1;
        self.open = true;
        self.desktop_hotkey = host.desktop_hotkey();
        self.tray = host.has_tray();
        self.follow_slot(host);
        self.sync(host);
        self.view()
    }

    pub fn edit(&mut self, host: &mut impl Host, session: u64, edit: Edit) -> Option<View> {
        if session != self.latest || self.sealed.is_some() {
            compass_log::info(&format!(
                "settings: an edit of an older session or during an installation ignored ({edit:?})"
            ));
            return None;
        }
        self.refused = None;
        if let Some((field, text)) = edit.window_key() {
            match self.checked_key(field, text) {
                Ok(text) => self.pending.set_window_key(field, text),
                Err(message) => self.refuse(field, message),
            }
        } else {
            if let Edit::Theme(theme) = edit {
                host.preview_theme(theme);
            }
            self.pending.set(edit);
        }
        if !self.open {
            self.sync(host);
        }
        Some(self.view())
    }

    pub fn commit(&mut self, host: &mut impl Host, session: u64) -> Option<View> {
        if session != self.latest {
            return None;
        }
        self.sync(host);
        Some(self.view())
    }

    pub fn hide(&mut self, host: &mut impl Host) {
        self.release_captured(host);
        if self.open {
            self.open = false;
            self.sync(host);
        } else {
            self.retry_cleanup(host);
        }
    }

    pub fn close(&mut self, host: &mut impl Host, session: u64) {
        if session == self.latest && self.open {
            self.hide(host);
        }
    }

    pub fn reload(&mut self, host: &mut impl Host) {
        if self.open || !self.pending.is_empty() {
            return;
        }
        let before = self.reported();
        match self.base(host) {
            Base::Readable { missing: true, .. } => return,
            Base::Readable { settings, .. } => {
                self.configured = settings;
                self.adopt_configured_hotkey(host);
                // Each new problem is logged by its notification below.
                self.apply_configured(host);
            }
            Base::Unreadable(problem) => {
                self.failure_told = Some(Failure::Read(problem.clone()));
                self.problem = Some(problem);
            }
        }
        for message in self.reported() {
            if !before.contains(&message) {
                host.notify(&message);
            }
        }
    }

    pub fn recreate(&mut self, host: &mut impl Host) -> Result<(), Failure> {
        if !matches!(host.read(), Ok(None)) {
            return Ok(());
        }
        let saved = self.save(host);
        match host.read() {
            Ok(Some(_)) => {
                if let Err(failure) = saved {
                    self.report(host, failure);
                }
                Ok(())
            }
            _ => Err(saved.err().unwrap_or_else(not_written)),
        }
    }

    pub fn flush(&mut self, host: &mut impl Host, attempt: u64) -> Result<(), Failure> {
        let saved = self.save(host);
        if self.pending.is_empty() {
            if let Err(failure) = saved {
                self.report(host, failure);
            }
            self.sealed = Some(attempt);
            Ok(())
        } else {
            Err(saved.err().unwrap_or_else(not_written))
        }
    }

    pub fn told(&mut self, failure: Failure) {
        self.failure_told = Some(failure);
    }

    pub fn unseal(&mut self, attempt: u64) {
        if self.sealed == Some(attempt) {
            self.sealed = None;
        }
    }

    pub fn is_latest(&self, session: u64) -> bool {
        session == self.latest
    }

    pub fn current(&mut self, session: u64) -> Option<View> {
        (self.is_latest(session) && self.open).then(|| self.view())
    }

    pub fn record(&mut self, host: &mut impl Host, session: u64, on: bool) -> Option<bool> {
        if !self.is_latest(session) {
            return None;
        }
        if on && self.open && self.sealed.is_none() {
            self.refused = None;
            self.capture(host);
            Some(true)
        } else {
            self.release_captured(host);
            Some(false)
        }
    }

    pub fn taken(
        &mut self,
        host: &mut impl Host,
        session: u64,
        field: Field,
        hotkey: &str,
        virtual_key: u32,
    ) -> Option<View> {
        if !self.is_latest(session) || !self.open || self.sealed.is_some() {
            return None;
        }
        let held = self
            .active
            .iter()
            .chain(&self.capturing)
            .chain(&self.cleanup)
            .find(|held| host.same_key(held, hotkey));
        if let Some(held) = held {
            compass_log::info(&format!(
                "settings: a release of {hotkey} not reported, Compass holds {held}"
            ));
            return None;
        }
        match host.probe(hotkey, virtual_key) {
            Probe::Taken => {
                compass_log::info(&format!(
                    "settings: {hotkey} is registered by another program"
                ));
                self.refuse(field, taken_by_another(hotkey));
                Some(self.view())
            }
            Probe::Free => {
                compass_log::info(&format!(
                    "settings: a release of {hotkey} not reported, it is free"
                ));
                None
            }
            Probe::Failed(error) => {
                compass_log::warn(&format!("settings: cannot probe {hotkey}: {error}"));
                None
            }
        }
    }

    pub fn captured(&self, host: &impl Host) -> Vec<(u32, String)> {
        self.capturing
            .iter()
            .filter_map(|chord| Some((host.shortcut(chord).ok()?, chord.clone())))
            .collect()
    }

    pub fn set_hotkey(&mut self, host: &mut impl Host, session: u64, hotkey: &str) -> Option<View> {
        if session != self.latest || self.sealed.is_some() {
            compass_log::info(
                "settings: a hotkey of an older session or during an installation ignored",
            );
            return None;
        }
        self.release_captured(host);
        self.retry_cleanup(host);
        self.change_hotkey(host, hotkey.trim());
        Some(self.view())
    }

    pub fn view(&mut self) -> View {
        self.revision += 1;
        let mut settings = self.pending.over(&self.applied);
        settings.hotkey = self
            .active
            .clone()
            .unwrap_or_else(|| self.configured.hotkey.clone());
        View {
            session: self.latest,
            revision: self.revision,
            settings,
            active_hotkey: self.active.clone(),
            desktop_hotkey: self.desktop_hotkey.clone(),
            hotkey_error: self.hotkey_error.clone(),
            refused: self.refused.clone(),
            unsaved: if self.unsaved {
                self.pending.fields()
            } else {
                Vec::new()
            },
            errors: notes(&self.errors),
            warnings: notes(&self.warnings),
            problem: self.problem.clone(),
            installed: self.installed,
            tray: self.tray,
            version: env!("CARGO_PKG_VERSION").to_owned(),
        }
    }

    fn base(&mut self, host: &mut impl Host) -> Base {
        let base = self.read_base(host);
        if matches!(base, Base::Readable { .. })
            && matches!(self.failure_told, Some(Failure::Read(_)))
        {
            self.failure_told = None;
        }
        base
    }

    fn read_base(&mut self, host: &mut impl Host) -> Base {
        match host.read() {
            Ok(Some(text)) => match parse_onto(&text, &self.configured) {
                Ok((settings, problems)) => {
                    self.problem =
                        problems.map(|problems| FileProblem::Fields(problems).to_string());
                    self.over_stale(settings)
                }
                Err(error) => Base::Unreadable(FileProblem::Invalid(error).to_string()),
            },
            Ok(None) => {
                self.problem = None;
                Base::Readable {
                    settings: self.configured.clone(),
                    missing: true,
                    stale: false,
                }
            }
            Err(error) => Base::Unreadable(FileProblem::Unreadable(error).to_string()),
        }
    }

    // A hotkey the slot has and the file could not be given is not one the user wrote there.
    fn over_stale(&mut self, mut settings: Settings) -> Base {
        let in_file = settings.hotkey.trim().to_owned();
        if self.hotkey_to_save.take().is_some() {
            self.stale_hotkey = Some(in_file.clone());
        }
        let stale = self.stale_hotkey.as_ref() == Some(&in_file);
        if stale {
            settings.hotkey = self.configured.hotkey.clone();
        } else {
            self.stale_hotkey = None;
        }
        Base::Readable {
            settings,
            missing: false,
            stale,
        }
    }

    fn sync(&mut self, host: &mut impl Host) {
        if let Err(failure) = self.save(host) {
            self.report(host, failure);
        }
    }

    fn save(&mut self, host: &mut impl Host) -> Result<(), Failure> {
        self.refused = None;
        self.retry_cleanup(host);
        let (base, unwritten) = match self.base(host) {
            Base::Readable {
                settings,
                missing,
                stale,
            } => (settings, missing || (stale && self.problem.is_none())),
            Base::Unreadable(problem) => {
                return Err(self.keep_unsaved(host, Failure::Read(problem)));
            }
        };
        let mut target = self.pending.over(&base);
        if let Some((first, second, text)) = duplicate_window_key(&target) {
            let dropped = self.pending.take_window_keys();
            target = self.pending.over(&base);
            let message = format!(
                "Your shortcut changes were not saved: with the keys in the settings file, {} and {} would both be {text}.",
                key_label(first),
                key_label(second)
            );
            let row = if dropped.contains(&second) {
                second
            } else {
                first
            };
            self.tell_dropped_keys(host, row, message);
        }
        if unwritten || target != base {
            if let Err(error) = host.write(&target) {
                self.configured = base;
                self.apply_and_log(host);
                let failure = Failure::Write(format!("Not saved: {error}"));
                return Err(self.keep_unsaved(host, failure));
            }
            self.stale_hotkey = None;
            self.hotkey_to_save = None;
        }
        self.failure_told = None;
        self.configured = target;
        self.pending = Patch::default();
        self.unsaved = false;
        self.adopt_configured_hotkey(host);
        self.apply_and_log(host);
        Ok(())
    }

    fn keep_unsaved(&mut self, host: &mut impl Host, failure: Failure) -> Failure {
        if !self.pending.is_empty() {
            self.unsaved = true;
            if !self.open {
                host.preview_theme(self.applied.theme);
            }
        }
        self.problem = Some(failure.to_string());
        failure
    }

    fn report(&mut self, host: &mut impl Host, failure: Failure) {
        if !self.pending.is_empty() && !self.open {
            host.notify(&format!("Your settings could not be saved. {failure}"));
        } else if self.failure_told.as_ref() != Some(&failure) {
            host.warn(&format!("settings: {failure}"));
        }
        self.failure_told = Some(failure);
    }

    fn apply_and_log(&mut self, host: &mut impl Host) {
        for problem in self.apply_configured(host) {
            host.warn(&problem);
        }
    }

    fn apply_configured(&mut self, host: &mut impl Host) -> Vec<String> {
        let mut new = Vec::new();
        for field in APPLIED_FIELDS {
            if same(field, &self.configured, &self.applied) && !self.errors.contains_key(&field) {
                continue;
            }
            match host.apply(field, &self.configured) {
                Ok(warning) => {
                    copy(field, &self.configured, &mut self.applied);
                    self.errors.remove(&field);
                    match warning {
                        Some(warning) => {
                            if self.warnings.get(&field) != Some(&warning) {
                                new.push(format!("settings: {field:?}: {warning}"));
                            }
                            self.warnings.insert(field, warning);
                        }
                        None => {
                            self.warnings.remove(&field);
                        }
                    }
                }
                Err(error) => {
                    if self.errors.get(&field) != Some(&error) {
                        new.push(format!("settings: cannot apply {field:?}: {error}"));
                    }
                    self.errors.insert(field, error);
                }
            }
        }
        self.refresh_keys(host);
        new
    }

    pub fn refresh_keys(&mut self, host: &mut impl Host) {
        let keys = window_keys(&self.applied.clone(), |key| self.key_taken(host, key));
        if self.keys.as_ref().is_some_and(|last| last.keys == keys) {
            return;
        }
        let snapshot = WindowKeys {
            seq: self.keys.as_ref().map_or(1, |last| last.seq + 1),
            keys,
        };
        host.keys(&snapshot);
        self.keys = Some(snapshot);
    }

    fn key_taken(&self, host: &mut impl Host, key: &Key) -> Option<String> {
        if self.holds(host, &key.text) {
            return Some(format!("{} is the hotkey that shows Compass.", key.text));
        }
        match host.probe(&key.text, key.virtual_key) {
            Probe::Taken => Some(taken_by_another(&key.text)),
            Probe::Free | Probe::Failed(_) => None,
        }
    }

    fn checked_key(&self, field: Field, text: &str) -> Result<String, String> {
        let key = window_key(text).map_err(|reason| format!("{reason}."))?;
        let shown = self.pending.over(&self.applied);
        for (other, _, label) in WINDOW_KEYS {
            let collides = other != field
                && shown
                    .window_key(other)
                    .and_then(|text| window_key(text).ok())
                    .is_some_and(|other| other.same_chord(&key));
            if collides {
                return Err(format!("{} is already used for {label}.", key.text));
            }
        }
        Ok(key.text)
    }

    fn refuse(&mut self, field: Field, message: String) {
        self.refused = Some(FieldNote { field, message });
    }

    fn tell_dropped_keys(&mut self, host: &mut impl Host, row: Field, message: String) {
        if self.open {
            host.warn(&format!("settings: {message}"));
            self.refuse(row, message);
        } else {
            host.notify(&message);
        }
    }

    fn adopt_configured_hotkey(&mut self, host: &mut impl Host) {
        if host.desktop_hotkey().is_some() {
            return;
        }
        let configured = self.configured.hotkey.trim().to_owned();
        if host.slot().is_some() {
            self.adopt_in_slot(host, &configured);
            return;
        }
        if let Err(error) = host.shortcut(&configured) {
            self.refuse_configured(&configured, Refusal::Failed(error));
            return;
        }
        if self.holds(host, &configured) {
            self.hotkey_error = None;
            return;
        }
        match host.register(&configured) {
            Ok(()) => {
                self.replace_active(host, configured);
                self.hotkey_error = None;
            }
            Err(refusal) => self.refuse_configured(&configured, refusal),
        }
    }

    fn adopt_in_slot(&mut self, host: &mut impl Host, configured: &str) {
        let in_force = self.active.as_deref().unwrap_or_default();
        if in_force == configured || self.holds(host, configured) {
            self.hotkey_error = None;
            return;
        }
        match fill(host, configured) {
            Ok(active) => {
                self.hold_in_slot(host, active);
                self.hotkey_error = None;
            }
            Err(refusal) => self.refuse_configured(configured, refusal),
        }
    }

    fn hold_in_slot(&mut self, host: &mut impl Host, active: Option<String>) {
        host.publish(active.as_deref().unwrap_or_default());
        self.active = active;
    }

    // The slot first: what it holds is in force whether or not the file can say so, and
    // a file that says otherwise is corrected at the next start.
    fn change_slot(&mut self, host: &mut impl Host, hotkey: &str) {
        let is_listed = host.slot().is_some_and(|slot| slot.outlives_the_launcher());
        if !hotkey.is_empty() && host.shortcut(hotkey).is_err() {
            let message = if is_listed {
                format!("{hotkey} can only be set in the system's keyboard settings.")
            } else {
                format!("{hotkey} can't be the hotkey.")
            };
            self.refuse(Field::Hotkey, message);
            return;
        }
        let base = match self.base(host) {
            Base::Readable { settings, .. } => settings,
            Base::Unreadable(problem) => {
                self.refuse(Field::Hotkey, format!("Not changed: {problem}"));
                return;
            }
        };
        let active = match fill(host, hotkey) {
            Ok(active) => active,
            Err(refusal) => {
                compass_log::warn(&format!(
                    "settings: cannot change the shortcut to {hotkey}: {}",
                    refusal.detail()
                ));
                let message = if is_listed {
                    slot_refused(hotkey, &refusal)
                } else {
                    format!("{}.", refused(hotkey, &refusal))
                };
                self.refuse(Field::Hotkey, message);
                return;
            }
        };
        self.refused = None;
        self.keep_slot(host, base, active);
    }

    // The desktop's own settings may have changed it since, and what they hold is in force.
    fn follow_slot(&mut self, host: &mut impl Host) {
        let Some(Ok(held)) = host.slot().map(Slot::read) else {
            return;
        };
        if held != self.active {
            self.follow_desktop(host, held);
        }
    }

    // A file with a problem is the user's to correct first: a save would replace what is wrong in it.
    fn follow_desktop(&mut self, host: &mut impl Host, held: Option<String>) {
        let mut base = match self.base(host) {
            Base::Readable { settings, .. } if self.problem.is_none() => {
                self.keep_slot(host, settings, held);
                return;
            }
            Base::Readable { settings, .. } => settings,
            Base::Unreadable(_) => self.configured.clone(),
        };
        host.warn("settings: the hotkey is not copied to the settings file, which has a problem");
        let in_file = base.hotkey.trim().to_owned();
        self.stale_hotkey.get_or_insert(in_file);
        base.hotkey = held.clone().unwrap_or_default();
        self.hold_in_slot(host, held);
        self.hotkey_error = None;
        self.configured = base;
        self.apply_and_log(host);
    }

    fn keep_slot(&mut self, host: &mut impl Host, mut base: Settings, active: Option<String>) {
        let in_file = base.hotkey.trim().to_owned();
        let stale = self.stale_hotkey.take().unwrap_or(in_file);
        base.hotkey = active.clone().unwrap_or_default();
        self.hold_in_slot(host, active);
        self.hotkey_error = None;
        if let Err(error) = host.write(&base) {
            self.stale_hotkey = Some(stale);
            host.warn(&format!("settings: the hotkey cannot be saved: {error}"));
            self.refuse(
                Field::Hotkey,
                format!("Changed, but the settings cannot be saved: {error}"),
            );
        } else {
            self.failure_told = None;
            self.hotkey_to_save = None;
        }
        self.configured = base;
        self.apply_and_log(host);
    }

    fn refuse_configured(&mut self, configured: &str, refusal: Refusal) {
        let message = self.unavailable(configured, &refusal);
        if self.hotkey_error.as_ref() != Some(&message) {
            compass_log::warn(&format!(
                "settings: cannot register {configured}: {}",
                refusal.detail()
            ));
        }
        self.hotkey_error = Some(message);
    }

    fn change_hotkey(&mut self, host: &mut impl Host, hotkey: &str) {
        if host.slot().is_some() {
            self.change_slot(host, hotkey);
            return;
        }
        let wanted = match host.shortcut(hotkey) {
            Ok(id) => id,
            Err(error) => {
                compass_log::warn(&format!("settings: cannot register {hotkey}: {error}"));
                self.refuse(Field::Hotkey, format!("{hotkey} couldn't be registered."));
                return;
            }
        };
        let already = self.holds(host, hotkey);
        let mut base = match self.base(host) {
            Base::Readable { settings, .. } => settings,
            Base::Unreadable(problem) => {
                self.refuse(Field::Hotkey, format!("Not changed: {problem}"));
                return;
            }
        };
        if !already {
            if let Err(refusal) = host.register(hotkey) {
                compass_log::warn(&format!(
                    "settings: cannot register {hotkey}: {}",
                    refusal.detail()
                ));
                self.refuse(Field::Hotkey, format!("{}.", refused(hotkey, &refusal)));
                return;
            }
        }
        let file_agrees = host.shortcut(&base.hotkey).ok() == Some(wanted);
        if !file_agrees {
            base.hotkey = hotkey.to_owned();
            if let Err(error) = host.write(&base) {
                if !already {
                    self.release(host, hotkey.to_owned());
                }
                self.refuse(
                    Field::Hotkey,
                    format!("Not changed: cannot save the settings: {error}"),
                );
                return;
            }
            self.failure_told = None;
        }
        self.configured = base;
        if !already {
            self.replace_active(host, hotkey.to_owned());
        }
        self.hotkey_error = None;
        self.refused = None;
        self.apply_and_log(host);
    }

    fn replace_active(&mut self, host: &mut impl Host, hotkey: String) {
        host.publish(&hotkey);
        if let Some(old) = self.active.replace(hotkey) {
            self.release(host, old);
        }
    }

    fn release(&mut self, host: &mut impl Host, hotkey: String) {
        if let Err(error) = host.unregister(&hotkey) {
            compass_log::warn(&format!("settings: cannot release {hotkey}: {error}"));
            self.cleanup.push(hotkey);
        }
    }

    fn capture(&mut self, host: &mut impl Host) {
        self.retry_cleanup(host);
        if host.slot().is_some() {
            return;
        }
        let active = self.active_id(host);
        for chord in SYSTEM_CHORDS {
            let Ok(id) = host.shortcut(chord) else {
                continue;
            };
            if Some(id) == active || self.capturing.iter().any(|held| held == chord) {
                continue;
            }
            match host.register(chord) {
                Ok(()) => self.capturing.push(chord.to_owned()),
                Err(refusal) => compass_log::info(&format!(
                    "settings: {chord} cannot be recorded while it is taken: {}",
                    refusal.detail()
                )),
            }
        }
    }

    fn release_captured(&mut self, host: &mut impl Host) {
        for chord in std::mem::take(&mut self.capturing) {
            self.release(host, chord);
        }
    }

    fn reported(&self) -> Vec<String> {
        self.problem
            .iter()
            .chain(&self.hotkey_error)
            .chain(self.errors.values())
            .chain(self.warnings.values())
            .cloned()
            .collect()
    }

    fn retry_cleanup(&mut self, host: &mut impl Host) {
        self.cleanup
            .retain(|hotkey| host.unregister(hotkey).is_err());
    }

    fn active_id(&self, host: &impl Host) -> Option<u32> {
        self.active
            .as_deref()
            .and_then(|active| host.shortcut(active).ok())
    }

    fn holds(&self, host: &impl Host, hotkey: &str) -> bool {
        self.active
            .as_deref()
            .is_some_and(|active| host.same_chord(active, hotkey))
    }

    fn unavailable(&self, configured: &str, refusal: &Refusal) -> String {
        let reason = refused(configured, refusal);
        match &self.active {
            Some(active) => format!("{reason}; {active} is active."),
            None => format!("{reason}; no shortcut is active."),
        }
    }
}

fn taken_by_another(hotkey: &str) -> String {
    let system = if cfg!(windows) {
        "Windows"
    } else {
        "the system"
    };
    format!("{hotkey} is already used by another program or by {system}.")
}

fn fill(host: &mut impl Host, hotkey: &str) -> Result<Option<String>, Refusal> {
    let Some(slot) = host.slot() else {
        return Err(Refusal::Failed(
            "the desktop has no list of shortcuts".into(),
        ));
    };
    if hotkey.is_empty() {
        slot.remove().map(|()| None).map_err(Refusal::Failed)
    } else {
        slot.replace(hotkey).map(Some)
    }
}

fn slot_refused(hotkey: &str, refusal: &Refusal) -> String {
    match refusal {
        Refusal::Taken(owner) => {
            format!("{hotkey} is already used by the system's shortcut \"{owner}\".")
        }
        Refusal::Failed(_) if hotkey.is_empty() => "The shortcut couldn't be removed.".into(),
        Refusal::Failed(_) => format!("{hotkey} couldn't be added to the system's shortcuts."),
    }
}

fn not_written() -> Failure {
    Failure::Write("the settings file could not be written".into())
}

fn notes(messages: &BTreeMap<Field, String>) -> Vec<FieldNote> {
    messages
        .iter()
        .map(|(field, message)| FieldNote {
            field: *field,
            message: message.clone(),
        })
        .collect()
}

fn same(field: Field, left: &Settings, right: &Settings) -> bool {
    match field {
        Field::Hotkey => left.hotkey == right.hotkey,
        Field::Theme => left.theme == right.theme,
        Field::Seasonal => left.seasonal == right.seasonal,
        Field::Limit => left.limit == right.limit,
        Field::Autostart => left.autostart == right.autostart,
        Field::Fuzzy => left.fuzzy == right.fuzzy,
        Field::MultiWord => left.multi_word == right.multi_word,
        Field::Currency => left.currency == right.currency,
        Field::WindowsSettings => left.windows_settings == right.windows_settings,
        Field::History => left.history == right.history,
        Field::Updates => left.updates == right.updates,
        Field::OpenKey | Field::OpenFolderKey | Field::CopyPathKey => {
            left.window_key(field) == right.window_key(field)
        }
    }
}

fn copy(field: Field, from: &Settings, to: &mut Settings) {
    match field {
        Field::Hotkey => to.hotkey = from.hotkey.clone(),
        Field::Theme => to.theme = from.theme,
        Field::Seasonal => to.seasonal = from.seasonal,
        Field::Limit => to.limit = from.limit,
        Field::Autostart => to.autostart = from.autostart,
        Field::Fuzzy => to.fuzzy = from.fuzzy,
        Field::MultiWord => to.multi_word = from.multi_word,
        Field::Currency => to.currency = from.currency,
        Field::WindowsSettings => to.windows_settings = from.windows_settings,
        Field::History => to.history = from.history,
        Field::Updates => to.updates = from.updates,
        Field::OpenKey | Field::OpenFolderKey | Field::CopyPathKey => {
            to.set_window_key(field, from.window_key(field).unwrap_or_default());
        }
    }
}

#[cfg(test)]
mod tests;
