//! Data directory, `config.json`, and the foreground environment overrides.

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Resolve a configured path once against the current directory, so that
/// exclusion and event filtering always compare absolute paths.
fn absolute(path: PathBuf) -> PathBuf {
    std::path::absolute(&path).unwrap_or(path)
}

pub(super) fn data_dir(foreground: bool) -> Result<PathBuf> {
    if foreground {
        if let Some(path) = std::env::var_os("COMPASS_DATA_DIR") {
            return Ok(absolute(PathBuf::from(path)));
        }
        return Ok(std::env::current_dir()?.join(".compass-dev"));
    }
    let program_data = std::env::var_os("ProgramData")
        .ok_or_else(|| anyhow!("ProgramData environment variable is unavailable"))?;
    Ok(PathBuf::from(program_data).join("Compass"))
}

pub(super) fn store_path(dir: &Path) -> PathBuf {
    dir.join("index.db")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ServiceConfig {
    #[serde(default)]
    roots: Vec<PathBuf>,
    #[serde(default)]
    exclusions: Vec<PathBuf>,
    /// Whether the service creates a change journal on an indexed, fixed
    /// NTFS volume that has none (issue #95). On unless the file says
    /// otherwise.
    #[serde(default = "create_journals_by_default")]
    create_journals: bool,
}

fn create_journals_by_default() -> bool {
    true
}

/// Without a `config.json`, what a file with no settings in it says.
impl Default for ServiceConfig {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            exclusions: Vec::new(),
            create_journals: create_journals_by_default(),
        }
    }
}

/// What `config.json` (and the foreground overrides) configure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Settings {
    pub(super) roots: Roots,
    pub(super) exclusions: Vec<PathBuf>,
    /// See `ServiceConfig::create_journals`.
    pub(super) create_journals: bool,
}

/// What is to be indexed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Roots {
    /// These roots, whether their drives are connected or not.
    Listed(Vec<PathBuf>),
    /// Every fixed drive, as drives are connected and removed (issue #94).
    FixedDrives,
}

/// The settings of `config.json` in `dir` (plus the environment overrides
/// in foreground mode), with absolute roots and exclusions. Without
/// configured roots, foreground mode indexes the current directory and the
/// service every fixed drive.
pub(super) fn configured_settings(dir: &Path, foreground: bool) -> Result<Settings> {
    let config = load_config(dir, foreground)?;
    let create_journals = config.create_journals;
    let (roots, exclusions) = resolve_scopes(config, foreground)?;
    Ok(Settings {
        roots,
        exclusions,
        create_journals,
    })
}

fn load_config(dir: &Path, foreground: bool) -> Result<ServiceConfig> {
    let path = dir.join("config.json");
    let mut config = if path.is_file() {
        let bytes = std::fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?
    } else {
        ServiceConfig::default()
    };
    if foreground {
        if let Some(roots) = std::env::var_os("COMPASS_ROOTS") {
            config.roots = split_paths(roots.to_string_lossy().as_ref());
        }
        if let Some(exclusions) = std::env::var_os("COMPASS_EXCLUSIONS") {
            config
                .exclusions
                .extend(split_paths(exclusions.to_string_lossy().as_ref()));
        }
    }
    config.roots = config.roots.into_iter().map(absolute).collect();
    config.exclusions = config.exclusions.into_iter().map(absolute).collect();
    Ok(config)
}

fn split_paths(value: &str) -> Vec<PathBuf> {
    value
        .split(';')
        .filter(|part| !part.trim().is_empty())
        .map(PathBuf::from)
        .collect()
}

fn resolve_scopes(config: ServiceConfig, foreground: bool) -> Result<(Roots, Vec<PathBuf>)> {
    let roots = if !config.roots.is_empty() {
        Roots::Listed(config.roots)
    } else if foreground {
        Roots::Listed(vec![
            std::env::current_dir().context("get current directory for foreground scan")?
        ])
    } else {
        Roots::FixedDrives
    };
    Ok((roots, config.exclusions))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On by default: with no file, a file without the setting, or one
    /// that says so; off only when the file says so (issue #95).
    #[test]
    fn journals_are_created_unless_the_file_turns_it_off() {
        let temp = crate::windows::test_support::TempDir::new();
        let dir = &temp.0;
        let create = || configured_settings(dir, false).unwrap().create_journals;
        assert!(create(), "no config.json");
        for (text, expected) in [
            (r#"{}"#, true),
            (r#"{"exclusions": ["C:\\Temp"]}"#, true),
            (r#"{"create_journals": true}"#, true),
            (r#"{"create_journals": false}"#, false),
        ] {
            std::fs::write(dir.join("config.json"), text).unwrap();
            assert_eq!(create(), expected, "{text}");
        }
        std::fs::write(dir.join("config.json"), r#"{"create_journals": "no"}"#).unwrap();
        assert!(configured_settings(dir, false).is_err());
    }

    #[test]
    fn relative_configured_paths_become_absolute() {
        let resolved = absolute(PathBuf::from("data"));
        assert!(resolved.is_absolute());
        assert_eq!(resolved, std::env::current_dir().unwrap().join("data"));
    }
}
