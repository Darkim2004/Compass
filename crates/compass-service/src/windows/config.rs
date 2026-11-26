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

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct ServiceConfig {
    #[serde(default)]
    roots: Vec<PathBuf>,
    #[serde(default)]
    exclusions: Vec<PathBuf>,
}

/// What is to be indexed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Roots {
    /// These roots, whether their drives are connected or not.
    Listed(Vec<PathBuf>),
    /// Every fixed drive, as drives are connected and removed (issue #94).
    FixedDrives,
}

/// Absolute roots and exclusions from `config.json` in `dir` (plus the
/// environment overrides in foreground mode). Without configured roots,
/// foreground mode indexes the current directory and the service every
/// fixed drive.
pub(super) fn configured_scopes(dir: &Path, foreground: bool) -> Result<(Roots, Vec<PathBuf>)> {
    resolve_scopes(load_config(dir, foreground)?, foreground)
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

    #[test]
    fn relative_configured_paths_become_absolute() {
        let resolved = absolute(PathBuf::from("data"));
        assert!(resolved.is_absolute());
        assert_eq!(resolved, std::env::current_dir().unwrap().join("data"));
    }
}
