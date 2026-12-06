use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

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
    #[serde(default = "create_journals_by_default")]
    create_journals: bool,
}

fn create_journals_by_default() -> bool {
    true
}

impl Default for ServiceConfig {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            exclusions: Vec::new(),
            create_journals: create_journals_by_default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Settings {
    pub(super) roots: Roots,
    pub(super) exclusions: Vec<PathBuf>,
    pub(super) create_journals: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Roots {
    Listed(Vec<PathBuf>),
    FixedDrives,
}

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
mod tests;
