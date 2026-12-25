#[cfg(not(windows))]
use super::scope::path_is_under;
use anyhow::{anyhow, Context, Result};
use compass_core::native;
use serde::{Deserialize, Serialize};
#[cfg(not(windows))]
use std::ffi::OsString;
use std::path::{Path, PathBuf};

const PATH_LIST_SEPARATOR: char = if cfg!(windows) { ';' } else { ':' };

const CHOSEN_DIRECTORY: &str = "COMPASS_DATA_DIR";

type UserFolder = (&'static str, &'static str);

const CONFIG_HOME: UserFolder = ("XDG_CONFIG_HOME", ".config");
const DATA_HOME: UserFolder = ("XDG_DATA_HOME", ".local/share");
#[cfg(not(windows))]
const CACHE_HOME: UserFolder = ("XDG_CACHE_HOME", ".cache");

fn absolute(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        std::path::absolute(&path).unwrap_or(path)
    }
    // It keeps `..` elsewhere, where a link may stand before it.
    #[cfg(not(windows))]
    {
        compass_windows::lexical_absolute(&path)
    }
}

pub(super) fn data_dir(foreground: bool) -> Result<PathBuf> {
    if foreground {
        return foreground_dir(DATA_HOME);
    }
    service_dir("/var/lib/compass")
}

#[cfg(windows)]
fn service_dir(_: &str) -> Result<PathBuf> {
    let program_data = std::env::var_os("ProgramData")
        .ok_or_else(|| anyhow!("ProgramData environment variable is unavailable"))?;
    Ok(PathBuf::from(program_data).join("Compass"))
}

#[cfg(not(windows))]
fn service_dir(on_linux: &str) -> Result<PathBuf> {
    Ok(on_linux.into())
}

pub(super) fn config_dir(foreground: bool) -> Result<PathBuf> {
    if foreground {
        return foreground_dir(CONFIG_HOME);
    }
    service_dir("/etc/compass")
}

#[cfg(windows)]
fn foreground_dir(_: UserFolder) -> Result<PathBuf> {
    match std::env::var_os(CHOSEN_DIRECTORY) {
        Some(chosen) => Ok(absolute(chosen.into())),
        None => Ok(std::env::current_dir()?.join(".compass-dev")),
    }
}

#[cfg(not(windows))]
fn foreground_dir(folder: UserFolder) -> Result<PathBuf> {
    own_dir(folder, std::env::home_dir(), |name| std::env::var_os(name))
}

#[cfg(not(windows))]
fn own_dir(
    folder: UserFolder,
    home: Option<PathBuf>,
    variable: impl Fn(&str) -> Option<OsString>,
) -> Result<PathBuf> {
    if let Some(chosen) = variable(CHOSEN_DIRECTORY) {
        let chosen = absolute(native::text_path(Path::new(&chosen)));
        return Ok(native::path(&chosen).into_owned());
    }
    user_folder(folder, home.as_deref(), variable)
        .map(|folder| folder.join("compass"))
        .ok_or_else(|| anyhow!("the home folder is not known: set HOME, or {CHOSEN_DIRECTORY}"))
}

#[cfg(not(windows))]
fn user_folder(
    (name, default): UserFolder,
    home: Option<&Path>,
    variable: impl Fn(&str) -> Option<OsString>,
) -> Option<PathBuf> {
    let home = || Some(home.filter(|home| home.is_absolute())?.join(default));
    variable(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(home)
        .map(absolute)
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
            config.roots = split_paths(&native::typed(&roots));
        }
        if let Some(exclusions) = std::env::var_os("COMPASS_EXCLUSIONS") {
            config
                .exclusions
                .extend(split_paths(&native::typed(&exclusions)));
        }
    }
    // The system may have put the current folder before it, which need not be Unicode.
    let indexed = |path| PathBuf::from(native::typed(absolute(path).as_os_str()).into_owned());
    config.roots = config.roots.into_iter().map(indexed).collect();
    config.exclusions = config.exclusions.into_iter().map(indexed).collect();
    Ok(config)
}

fn split_paths(value: &str) -> Vec<PathBuf> {
    value
        .split(PATH_LIST_SEPARATOR)
        .filter(|part| !part.trim().is_empty())
        .map(PathBuf::from)
        .collect()
}

fn resolve_scopes(config: ServiceConfig, foreground: bool) -> Result<(Roots, Vec<PathBuf>)> {
    let mut exclusions = config.exclusions;
    let roots = if !config.roots.is_empty() {
        Roots::Listed(config.roots)
    } else if foreground {
        let (root, left_out) = foreground_scope()?;
        exclusions.extend(left_out);
        Roots::Listed(vec![root])
    } else {
        exclusions.extend(left_out_of_the_disks());
        Roots::FixedDrives
    };
    Ok((roots, exclusions))
}

#[cfg(windows)]
fn left_out_of_the_disks() -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(not(windows))]
fn left_out_of_the_disks() -> Vec<PathBuf> {
    // As the index has them: on some systems /home is a link.
    let real = |folder: &str| std::fs::canonicalize(folder).ok();
    let homes = real("/home").and_then(|homes| std::fs::read_dir(homes).ok());
    let homes = homes
        .into_iter()
        .flatten()
        .flatten()
        .map(|home| native::text_path(&home.path()));
    caches_and_snapshots(homes.chain(real("/root")))
}

#[cfg(not(windows))]
fn caches_and_snapshots(homes: impl Iterator<Item = PathBuf>) -> Vec<PathBuf> {
    let of_home = |home: PathBuf| {
        [
            home.join(CACHE_HOME.1),
            home.join(DATA_HOME.1).join("Trash"),
        ]
    };
    ["/var/cache", "/timeshift"]
        .map(PathBuf::from)
        .into_iter()
        .chain(homes.flat_map(of_home))
        .collect()
}

#[cfg(windows)]
fn foreground_scope() -> Result<(PathBuf, Vec<PathBuf>)> {
    let root = std::env::current_dir().context("get current directory for foreground scan")?;
    Ok((native::text_path(&root), Vec::new()))
}

#[cfg(not(windows))]
fn foreground_scope() -> Result<(PathBuf, Vec<PathBuf>)> {
    home_scope(std::env::home_dir(), |name| std::env::var_os(name))
}

#[cfg(not(windows))]
fn home_scope(
    home: Option<PathBuf>,
    variable: impl Fn(&str) -> Option<OsString>,
) -> Result<(PathBuf, Vec<PathBuf>)> {
    let home = home
        .filter(|home| home.is_absolute())
        .map(|home| absolute(native::text_path(&home)))
        .ok_or_else(|| {
            anyhow!("the home folder is not known: set HOME, or list the folders to index")
        })?;
    let variable = |name: &str| Some(native::text(&variable(name)?).into_owned().into());
    let left_out = [
        user_folder(CACHE_HOME, Some(&home), variable),
        user_folder(DATA_HOME, Some(&home), variable).map(|data| data.join("Trash")),
    ]
    .into_iter()
    .flatten()
    .filter(|path| !path_is_under(&home, path))
    .collect();
    Ok((home, left_out))
}

#[cfg(test)]
mod tests;
