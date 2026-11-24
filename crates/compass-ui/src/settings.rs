//! The launcher's settings: `%APPDATA%\Compass\ui-settings.json`, in the
//! user's profile and written by the launcher itself (never by the service).
//! A missing file is created with the defaults, so "Open settings file" has
//! something to open; a missing or invalid field takes its default, and an
//! unreadable file leaves every default in place and says why.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Hotkeys tried, in order, after the configured one cannot be registered.
pub const FALLBACK_HOTKEYS: [&str; 2] = ["Win+Alt+Space", "Ctrl+Alt+Space"];

/// The most results the launcher asks for. The list is plain DOM, not
/// virtualized, so a larger reply would only make it slow.
pub const MAX_LIMIT: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// The shortcut that shows the window, as `Alt+Space` or `Ctrl+Shift+K`.
    pub hotkey: String,
    /// `system`, `light` or `dark`.
    pub theme: Theme,
    /// Results asked of the service per search, 1 to `MAX_LIMIT` (200).
    pub limit: usize,
    /// Start the launcher at login (an installed copy only).
    pub autostart: bool,
    /// Tolerate typos in plain query text of 3 characters or more.
    pub fuzzy: bool,
    /// Remember the flag values used, to offer them first. Off, nothing is
    /// recorded or read; the history file is left alone.
    pub history: bool,
    /// Check for a new version at startup and daily (an installed copy
    /// only), download it and offer it from the tray. Off, only the tray's
    /// "Check for updates" looks.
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
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    /// The theme to force, or `None` to follow Windows.
    pub fn forced(self) -> Option<&'static str> {
        match self {
            Theme::System => None,
            Theme::Light => Some("light"),
            Theme::Dark => Some("dark"),
        }
    }
}

/// Where the settings live: `<APPDATA>\Compass\ui-settings.json`.
pub fn path(app_data: &Path) -> PathBuf {
    app_data.join("Compass").join("ui-settings.json")
}

/// The settings, and a problem to report if they could not all be read.
pub fn load(path: &Path) -> (Settings, Option<String>) {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text).unwrap_or_else(|problem| {
            (
                Settings::default(),
                Some(format!("{}: {problem}; using the defaults", path.display())),
            )
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let settings = Settings::default();
            let problem = write(path, &settings)
                .err()
                .map(|error| format!("cannot create {}: {error:#}", path.display()));
            (settings, problem)
        }
        Err(error) => (
            Settings::default(),
            Some(format!("cannot read {}: {error}", path.display())),
        ),
    }
}

/// Parse a settings file. A field with an invalid value takes its default
/// and is reported; a file that is not a JSON object is an error.
fn parse(text: &str) -> Result<(Settings, Option<String>), String> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let serde_json::Value::Object(fields) = value else {
        return Err("not a JSON object".into());
    };
    let mut settings = Settings::default();
    let mut problems = Vec::new();
    for (name, value) in fields {
        let mut one = serde_json::Map::new();
        one.insert(name.clone(), value);
        match serde_json::from_value::<Settings>(serde_json::Value::Object(one)) {
            Ok(parsed) => match name.as_str() {
                "hotkey" => settings.hotkey = parsed.hotkey,
                "theme" => settings.theme = parsed.theme,
                "limit" => settings.limit = parsed.limit,
                "autostart" => settings.autostart = parsed.autostart,
                "fuzzy" => settings.fuzzy = parsed.fuzzy,
                "history" => settings.history = parsed.history,
                "updates" => settings.updates = parsed.updates,
                _ => unreachable!("deny_unknown_fields"),
            },
            Err(error) => problems.push(format!("{name}: {error}")),
        }
    }
    if settings.limit == 0 {
        settings.limit = Settings::default().limit;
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
    std::fs::write(path, text)?;
    Ok(())
}

/// A hotkey in the form the global-shortcut parser takes: `Win` (and
/// `Windows`, `Meta`) become `Super`, spaces around `+` are dropped.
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

/// The configured hotkey, then the fallbacks, without repeats.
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

/// Whether `executable` lies under one of `installed_in` (compared without
/// regard to ASCII case, as Windows paths are).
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
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    fn only_a_copy_under_an_install_directory_is_installed() {
        let installed_in = [
            PathBuf::from(r"C:\Program Files"),
            PathBuf::from(r"C:\Users\a\AppData\Local\Programs"),
        ];
        let installed = |path: &str| is_installed(Path::new(path), &installed_in);
        assert!(installed(r"C:\Program Files\Compass\compass-ui.exe"));
        assert!(installed(r"c:\program files\Compass\compass-ui.exe"));
        assert!(installed(
            r"C:\Users\a\AppData\Local\Programs\Compass\compass-ui.exe"
        ));
        assert!(!installed(r"C:\work\compass\target\release\compass-ui.exe"));
        assert!(!installed(r"C:\Program Files (x86)\Compass\compass-ui.exe"));
        assert!(!is_installed(Path::new(r"C:\x.exe"), &[]));
    }

    #[test]
    fn missing_fields_take_their_defaults() {
        let (settings, problem) = parse(r#"{ "theme": "dark" }"#).unwrap();
        assert_eq!(problem, None);
        assert_eq!(
            settings,
            Settings {
                theme: Theme::Dark,
                ..Settings::default()
            }
        );
        assert_eq!(parse("{}").unwrap(), (Settings::default(), None));
        let (settings, problem) = parse(r#"{ "fuzzy": false }"#).unwrap();
        assert_eq!((settings.fuzzy, problem), (false, None));
        assert!(Settings::default().fuzzy);
        let (settings, problem) = parse(r#"{ "history": false }"#).unwrap();
        assert_eq!((settings.history, problem), (false, None));
        assert!(Settings::default().history);
        let (settings, problem) = parse(r#"{ "history": "no" }"#).unwrap();
        assert!(settings.history);
        assert!(problem.unwrap().contains("history"));
        let (settings, problem) = parse(r#"{ "updates": false }"#).unwrap();
        assert_eq!((settings.updates, problem), (false, None));
        assert!(Settings::default().updates);
    }

    #[test]
    fn an_invalid_field_is_reported_and_the_others_are_kept() {
        let (settings, problem) =
            parse(r#"{ "theme": "purple", "limit": 0, "hotkey": "Ctrl+K", "colour": 1 }"#).unwrap();
        assert_eq!(settings.theme, Theme::System);
        assert_eq!(settings.limit, 50);
        assert_eq!(settings.hotkey, "Ctrl+K");
        let problem = problem.unwrap();
        for name in ["theme", "limit", "colour"] {
            assert!(problem.contains(name), "{problem}");
        }
        assert!(parse("[1]").is_err());
        assert!(parse("not json").is_err());
    }

    #[test]
    fn a_limit_above_the_maximum_is_capped_and_reported() {
        let (settings, problem) = parse(r#"{ "limit": 5000, "theme": "light" }"#).unwrap();
        assert_eq!(settings.limit, MAX_LIMIT);
        assert_eq!(settings.theme, Theme::Light);
        let problem = problem.unwrap();
        assert!(
            problem.contains("limit: at most 200; using 200"),
            "{problem}"
        );
        let (settings, problem) = parse(r#"{ "limit": 200 }"#).unwrap();
        assert_eq!((settings.limit, problem), (200, None));
    }

    #[test]
    fn a_missing_file_is_created_with_the_defaults() {
        let directory =
            std::env::temp_dir().join(format!("compass-ui-settings-{}", std::process::id()));
        let file = path(&directory);
        let _ = std::fs::remove_dir_all(&directory);
        assert_eq!(load(&file), (Settings::default(), None));
        assert!(file.exists());
        assert_eq!(load(&file), (Settings::default(), None));
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn hotkeys_are_normalized_and_fallbacks_follow_without_repeats() {
        assert_eq!(hotkey_for_parser("Win + Alt + Space"), "Super+Alt+Space");
        assert_eq!(
            hotkey_candidates("Alt+Space"),
            ["Alt+Space", "Win+Alt+Space", "Ctrl+Alt+Space"]
        );
        assert_eq!(
            hotkey_candidates("super+alt+space"),
            ["super+alt+space", "Ctrl+Alt+Space"]
        );
    }
}
