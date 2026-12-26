use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub mod editor;
pub mod keys;

// Alt+Space opens the window menu on GNOME.
pub const DEFAULT_HOTKEY: &str = if cfg!(windows) {
    "Alt+Space"
} else {
    "Super+Alt+Space"
};

pub const FALLBACK_HOTKEYS: &[&str] = if cfg!(windows) {
    &["Win+Alt+Space", "Ctrl+Alt+Space"]
} else {
    &["Ctrl+Alt+Space"]
};

pub const MAX_LIMIT: usize = 200;

pub const WINDOW_KEYS: [(Field, &str, &str); 3] = [
    (Field::OpenKey, "open_key", "Open"),
    (Field::OpenFolderKey, "open_folder_key", "Open folder"),
    (Field::CopyPathKey, "copy_path_key", "Copy path"),
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub hotkey: String,
    pub theme: Theme,
    pub seasonal: bool,
    pub limit: usize,
    pub autostart: bool,
    pub fuzzy: bool,
    pub multi_word: bool,
    pub currency: bool,
    pub windows_settings: bool,
    pub history: bool,
    pub updates: bool,
    pub open_key: String,
    pub open_folder_key: String,
    pub copy_path_key: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hotkey: DEFAULT_HOTKEY.into(),
            theme: Theme::System,
            seasonal: true,
            limit: 50,
            autostart: true,
            fuzzy: true,
            multi_word: true,
            currency: true,
            windows_settings: true,
            history: true,
            updates: true,
            open_key: "Enter".into(),
            open_folder_key: "Ctrl+Enter".into(),
            copy_path_key: "Ctrl+Shift+C".into(),
        }
    }
}

impl Settings {
    pub fn window_key(&self, field: Field) -> Option<&str> {
        match field {
            Field::OpenKey => Some(&self.open_key),
            Field::OpenFolderKey => Some(&self.open_folder_key),
            Field::CopyPathKey => Some(&self.copy_path_key),
            _ => None,
        }
    }

    pub fn set_window_key(&mut self, field: Field, text: &str) {
        let slot = match field {
            Field::OpenKey => &mut self.open_key,
            Field::OpenFolderKey => &mut self.open_folder_key,
            Field::CopyPathKey => &mut self.copy_path_key,
            _ => return,
        };
        text.clone_into(slot);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum ForcedTheme {
    Light,
    Dark,
}

impl Theme {
    pub fn forced(self) -> Option<ForcedTheme> {
        match self {
            Theme::System => None,
            Theme::Light => Some(ForcedTheme::Light),
            Theme::Dark => Some(ForcedTheme::Dark),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum Field {
    Hotkey,
    Theme,
    Seasonal,
    Limit,
    Autostart,
    Fuzzy,
    MultiWord,
    Currency,
    WindowsSettings,
    History,
    Updates,
    OpenKey,
    OpenFolderKey,
    CopyPathKey,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "field", content = "value", rename_all = "snake_case")]
pub enum Edit {
    Theme(Theme),
    Seasonal(bool),
    Limit(usize),
    Autostart(bool),
    Fuzzy(bool),
    MultiWord(bool),
    Currency(bool),
    WindowsSettings(bool),
    History(bool),
    Updates(bool),
    OpenKey(String),
    OpenFolderKey(String),
    CopyPathKey(String),
}

impl Edit {
    pub fn window_key(&self) -> Option<(Field, &str)> {
        match self {
            Edit::OpenKey(text) => Some((Field::OpenKey, text)),
            Edit::OpenFolderKey(text) => Some((Field::OpenFolderKey, text)),
            Edit::CopyPathKey(text) => Some((Field::CopyPathKey, text)),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Patch {
    theme: Option<Theme>,
    seasonal: Option<bool>,
    limit: Option<usize>,
    autostart: Option<bool>,
    fuzzy: Option<bool>,
    multi_word: Option<bool>,
    currency: Option<bool>,
    windows_settings: Option<bool>,
    history: Option<bool>,
    updates: Option<bool>,
    keys: BTreeMap<Field, String>,
}

impl Patch {
    pub fn set(&mut self, edit: Edit) {
        match edit {
            Edit::Theme(theme) => self.theme = Some(theme),
            Edit::Seasonal(on) => self.seasonal = Some(on),
            Edit::Limit(limit) => self.limit = Some(limit.clamp(1, MAX_LIMIT)),
            Edit::Autostart(on) => self.autostart = Some(on),
            Edit::Fuzzy(on) => self.fuzzy = Some(on),
            Edit::MultiWord(on) => self.multi_word = Some(on),
            Edit::Currency(on) => self.currency = Some(on),
            Edit::WindowsSettings(on) => self.windows_settings = Some(on),
            Edit::History(on) => self.history = Some(on),
            Edit::Updates(on) => self.updates = Some(on),
            Edit::OpenKey(text) => self.set_window_key(Field::OpenKey, text),
            Edit::OpenFolderKey(text) => self.set_window_key(Field::OpenFolderKey, text),
            Edit::CopyPathKey(text) => self.set_window_key(Field::CopyPathKey, text),
        }
    }

    pub fn set_window_key(&mut self, field: Field, text: String) {
        self.keys.insert(field, text);
    }

    pub fn over(&self, base: &Settings) -> Settings {
        let mut settings = Settings {
            theme: self.theme.unwrap_or(base.theme),
            seasonal: self.seasonal.unwrap_or(base.seasonal),
            limit: self.limit.unwrap_or(base.limit),
            autostart: self.autostart.unwrap_or(base.autostart),
            fuzzy: self.fuzzy.unwrap_or(base.fuzzy),
            multi_word: self.multi_word.unwrap_or(base.multi_word),
            currency: self.currency.unwrap_or(base.currency),
            windows_settings: self.windows_settings.unwrap_or(base.windows_settings),
            history: self.history.unwrap_or(base.history),
            updates: self.updates.unwrap_or(base.updates),
            ..base.clone()
        };
        for (field, text) in &self.keys {
            settings.set_window_key(*field, text);
        }
        settings
    }

    pub fn fields(&self) -> Vec<Field> {
        [
            (self.theme.is_some(), Field::Theme),
            (self.seasonal.is_some(), Field::Seasonal),
            (self.limit.is_some(), Field::Limit),
            (self.autostart.is_some(), Field::Autostart),
            (self.fuzzy.is_some(), Field::Fuzzy),
            (self.multi_word.is_some(), Field::MultiWord),
            (self.currency.is_some(), Field::Currency),
            (self.windows_settings.is_some(), Field::WindowsSettings),
            (self.history.is_some(), Field::History),
            (self.updates.is_some(), Field::Updates),
        ]
        .into_iter()
        .filter_map(|(set, field)| set.then_some(field))
        .chain(self.keys.keys().copied())
        .collect()
    }

    pub fn take_window_keys(&mut self) -> Vec<Field> {
        std::mem::take(&mut self.keys).into_keys().collect()
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileProblem {
    Unreadable(String),
    Invalid(String),
    Fields(String),
    Uncreatable(String),
}

impl FileProblem {
    pub fn notice(&self) -> String {
        match self {
            FileProblem::Unreadable(_) | FileProblem::Invalid(_) => {
                format!("{self}; using the defaults")
            }
            FileProblem::Fields(_) | FileProblem::Uncreatable(_) => self.to_string(),
        }
    }
}

impl std::fmt::Display for FileProblem {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FileProblem::Unreadable(error) => {
                write!(formatter, "Cannot read the settings file: {error}")
            }
            FileProblem::Invalid(error) => {
                write!(formatter, "The settings file is not valid: {error}")
            }
            FileProblem::Fields(problems) => write!(formatter, "In the settings file: {problems}"),
            FileProblem::Uncreatable(error) => {
                write!(formatter, "Cannot create the settings file: {error}")
            }
        }
    }
}

pub fn path(folder: &Path) -> PathBuf {
    folder.join("ui-settings.json")
}

// Whether the file names the hotkey. A desktop that keeps the hotkey among its own shortcuts
// gets it at the first start, which is over once the file names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyField {
    Unset,
    Set,
    Unknown,
}

pub fn load(path: &Path) -> (Settings, Option<FileProblem>, HotkeyField) {
    let unusable = |problem| (Settings::default(), Some(problem), HotkeyField::Unknown);
    match std::fs::read_to_string(path) {
        Ok(text) => match parse(&text) {
            Ok((settings, problems)) => {
                let field = hotkey_field(&text);
                (settings, problems.map(FileProblem::Fields), field)
            }
            Err(error) => unusable(FileProblem::Invalid(error)),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let settings = Settings::default();
            let field = if cfg!(windows) {
                HotkeyField::Set
            } else {
                HotkeyField::Unset
            };
            let problem = write(path, &settings, field)
                .err()
                .map(|error| FileProblem::Uncreatable(format!("{error:#}")));
            (settings, problem, field)
        }
        Err(error) => unusable(FileProblem::Unreadable(error.to_string())),
    }
}

fn hotkey_field(text: &str) -> HotkeyField {
    let fields: Option<serde_json::Map<String, serde_json::Value>> =
        serde_json::from_str(text).ok();
    if fields.is_some_and(|fields| fields.contains_key("hotkey")) {
        HotkeyField::Set
    } else {
        HotkeyField::Unset
    }
}

fn parse(text: &str) -> Result<(Settings, Option<String>), String> {
    parse_onto(text, &Settings::default())
}

pub fn parse_onto(text: &str, in_effect: &Settings) -> Result<(Settings, Option<String>), String> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let serde_json::Value::Object(fields) = value else {
        return Err("not a JSON object".into());
    };
    let mut settings = Settings::default();
    let mut problems = Vec::new();
    for (name, value) in fields {
        let mut one = serde_json::Map::new();
        one.insert(name.clone(), value);
        let parsed = serde_json::from_value::<Settings>(serde_json::Value::Object(one));
        let (source, problem) = match parsed {
            Ok(parsed) => (parsed, None),
            Err(error) => (in_effect.clone(), Some(format!("{name}: {error}"))),
        };
        match name.as_str() {
            "hotkey" => settings.hotkey = source.hotkey,
            "theme" => settings.theme = source.theme,
            "seasonal" => settings.seasonal = source.seasonal,
            "limit" => settings.limit = source.limit,
            "autostart" => settings.autostart = source.autostart,
            "fuzzy" => settings.fuzzy = source.fuzzy,
            "multi_word" => settings.multi_word = source.multi_word,
            "currency" => settings.currency = source.currency,
            "windows_settings" => settings.windows_settings = source.windows_settings,
            "history" => settings.history = source.history,
            "updates" => settings.updates = source.updates,
            "open_key" => settings.open_key = source.open_key,
            "open_folder_key" => settings.open_folder_key = source.open_folder_key,
            "copy_path_key" => settings.copy_path_key = source.copy_path_key,
            _ => {}
        }
        problems.extend(problem);
    }
    check_window_keys(&mut settings, in_effect, &mut problems);
    if settings.limit == 0 {
        settings.limit = in_effect.limit;
        problems.push("limit: must be at least 1".into());
    } else if settings.limit > MAX_LIMIT {
        settings.limit = MAX_LIMIT;
        problems.push(format!("limit: at most {MAX_LIMIT}; using {MAX_LIMIT}"));
    }
    let problem = (!problems.is_empty()).then(|| problems.join("; "));
    Ok((settings, problem))
}

fn check_window_keys(settings: &mut Settings, in_effect: &Settings, problems: &mut Vec<String>) {
    for (field, name, _) in WINDOW_KEYS {
        let text = settings.window_key(field).unwrap_or_default();
        match keys::window_key(text) {
            Ok(key) => settings.set_window_key(field, &key.text),
            Err(reason) => {
                problems.push(format!("{name}: {reason}"));
                settings.set_window_key(field, in_effect.window_key(field).unwrap_or_default());
            }
        }
    }
    if let Some((first, second, text)) = duplicate_window_key(settings) {
        let (first, second) = (key_name(first), key_name(second));
        problems.push(format!("{first} and {second} are both {text}"));
        for (field, _, _) in WINDOW_KEYS {
            settings.set_window_key(field, in_effect.window_key(field).unwrap_or_default());
        }
    }
}

pub fn duplicate_window_key(settings: &Settings) -> Option<(Field, Field, String)> {
    let parsed: Vec<(Field, keys::Key)> = WINDOW_KEYS
        .iter()
        .filter_map(|(field, _, _)| {
            Some((*field, keys::window_key(settings.window_key(*field)?).ok()?))
        })
        .collect();
    let named: Vec<(Field, &keys::Key)> = parsed.iter().map(|(field, key)| (*field, key)).collect();
    keys::duplicate(&named)
}

pub fn key_name(field: Field) -> &'static str {
    WINDOW_KEYS
        .iter()
        .find_map(|(key, name, _)| (*key == field).then_some(*name))
        .unwrap_or_default()
}

pub fn key_label(field: Field) -> &'static str {
    WINDOW_KEYS
        .iter()
        .find_map(|(key, _, label)| (*key == field).then_some(*label))
        .unwrap_or_default()
}

pub fn write(path: &Path, settings: &Settings, hotkey: HotkeyField) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut text = serde_json::to_string_pretty(settings)?;
    text.push('\n');
    if hotkey == HotkeyField::Unset {
        text = text
            .split_inclusive('\n')
            .filter(|line| !line.starts_with("  \"hotkey\":"))
            .collect();
    }
    let temporary = path.with_extension("json.tmp");
    let written = std::fs::File::create(&temporary).and_then(|mut file| {
        std::io::Write::write_all(&mut file, text.as_bytes())?;
        file.sync_all()
    });
    if let Err(error) = written.and_then(|()| std::fs::rename(&temporary, path)) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error.into());
    }
    Ok(())
}

pub fn hotkey_for_parser(hotkey: &str) -> String {
    hotkey
        .split('+')
        .map(|part| {
            let part = part.trim();
            match part.to_ascii_lowercase().as_str() {
                "win" | "windows" | "meta" => "Super",
                _ => part,
            }
        })
        .collect::<Vec<_>>()
        .join("+")
}

pub fn hotkey_candidates(configured: &str) -> Vec<String> {
    let mut candidates: Vec<String> = Vec::new();
    for hotkey in std::iter::once(configured).chain(FALLBACK_HOTKEYS.iter().copied()) {
        let key = hotkey_for_parser(hotkey).to_ascii_lowercase();
        if !candidates
            .iter()
            .any(|seen| hotkey_for_parser(seen).to_ascii_lowercase() == key)
        {
            candidates.push(hotkey.trim().to_owned());
        }
    }
    candidates
}

pub fn is_installed(executable: &Path, installed_in: &[PathBuf]) -> bool {
    let folded = |path: &Path| {
        path.components()
            .map(|component| component.as_os_str().to_string_lossy().to_ascii_lowercase())
            .collect::<Vec<_>>()
    };
    let executable = folded(executable);
    installed_in.iter().any(|directory| {
        let directory = folded(directory);
        !directory.is_empty() && executable.starts_with(&directory)
    })
}

#[cfg(test)]
mod tests;
