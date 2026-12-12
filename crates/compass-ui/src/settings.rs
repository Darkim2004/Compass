use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub mod editor;

pub const FALLBACK_HOTKEYS: [&str; 2] = ["Win+Alt+Space", "Ctrl+Alt+Space"];

pub const MAX_LIMIT: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub hotkey: String,
    pub theme: Theme,
    pub limit: usize,
    pub autostart: bool,
    pub fuzzy: bool,
    pub history: bool,
    pub updates: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            hotkey: "Alt+Space".into(),
            theme: Theme::System,
            limit: 50,
            autostart: true,
            fuzzy: true,
            history: true,
            updates: true,
        }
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
#[serde(rename_all = "lowercase")]
pub enum Field {
    Hotkey,
    Theme,
    Limit,
    Autostart,
    Fuzzy,
    History,
    Updates,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "field", content = "value", rename_all = "lowercase")]
pub enum Edit {
    Theme(Theme),
    Limit(usize),
    Autostart(bool),
    Fuzzy(bool),
    History(bool),
    Updates(bool),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Patch {
    theme: Option<Theme>,
    limit: Option<usize>,
    autostart: Option<bool>,
    fuzzy: Option<bool>,
    history: Option<bool>,
    updates: Option<bool>,
}

impl Patch {
    pub fn set(&mut self, edit: Edit) {
        match edit {
            Edit::Theme(theme) => self.theme = Some(theme),
            Edit::Limit(limit) => self.limit = Some(limit.clamp(1, MAX_LIMIT)),
            Edit::Autostart(on) => self.autostart = Some(on),
            Edit::Fuzzy(on) => self.fuzzy = Some(on),
            Edit::History(on) => self.history = Some(on),
            Edit::Updates(on) => self.updates = Some(on),
        }
    }

    pub fn over(&self, base: &Settings) -> Settings {
        Settings {
            hotkey: base.hotkey.clone(),
            theme: self.theme.unwrap_or(base.theme),
            limit: self.limit.unwrap_or(base.limit),
            autostart: self.autostart.unwrap_or(base.autostart),
            fuzzy: self.fuzzy.unwrap_or(base.fuzzy),
            history: self.history.unwrap_or(base.history),
            updates: self.updates.unwrap_or(base.updates),
        }
    }

    pub fn fields(&self) -> Vec<Field> {
        [
            (self.theme.is_some(), Field::Theme),
            (self.limit.is_some(), Field::Limit),
            (self.autostart.is_some(), Field::Autostart),
            (self.fuzzy.is_some(), Field::Fuzzy),
            (self.history.is_some(), Field::History),
            (self.updates.is_some(), Field::Updates),
        ]
        .into_iter()
        .filter_map(|(set, field)| set.then_some(field))
        .collect()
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

pub fn path(app_data: &Path) -> PathBuf {
    app_data.join("Compass").join("ui-settings.json")
}

pub fn load(path: &Path) -> (Settings, Option<FileProblem>) {
    match std::fs::read_to_string(path) {
        Ok(text) => match parse(&text) {
            Ok((settings, problems)) => (settings, problems.map(FileProblem::Fields)),
            Err(error) => (Settings::default(), Some(FileProblem::Invalid(error))),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let settings = Settings::default();
            let problem = write(path, &settings)
                .err()
                .map(|error| FileProblem::Uncreatable(format!("{error:#}")));
            (settings, problem)
        }
        Err(error) => (
            Settings::default(),
            Some(FileProblem::Unreadable(error.to_string())),
        ),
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
            "limit" => settings.limit = source.limit,
            "autostart" => settings.autostart = source.autostart,
            "fuzzy" => settings.fuzzy = source.fuzzy,
            "history" => settings.history = source.history,
            "updates" => settings.updates = source.updates,
            _ => {}
        }
        problems.extend(problem);
    }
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

pub fn write(path: &Path, settings: &Settings) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut text = serde_json::to_string_pretty(settings)?;
    text.push('\n');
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
    for hotkey in std::iter::once(configured).chain(FALLBACK_HOTKEYS) {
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
