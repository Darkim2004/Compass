use crate::frecency;
use compass_core::path_identity_key;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

pub const CAP: usize = 200;

const VERSION: u32 = 1;

const PATH_KEY: &str = "in";

const FIXTURE_VARIABLE: &str = "COMPASS_UI_HISTORY_FILE";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Used {
    value: String,
    count: u32,
    last_used: i64,
}

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    values: BTreeMap<String, Vec<Used>>,
}

#[derive(Clone, Debug, Default)]
pub struct History {
    path: Option<PathBuf>,
    values: BTreeMap<String, Vec<Used>>,
}

pub fn default_path() -> Option<PathBuf> {
    path_from(
        std::env::var_os(FIXTURE_VARIABLE),
        std::env::var_os("LOCALAPPDATA"),
    )
}

fn path_from(fixture: Option<OsString>, local: Option<OsString>) -> Option<PathBuf> {
    if let Some(file) = fixture.filter(|file| !file.is_empty()) {
        return Some(PathBuf::from(file));
    }
    let base = local.filter(|base| !base.is_empty())?;
    Some(PathBuf::from(base).join("Compass").join("ui-history.json"))
}

pub fn clear(live: Option<&mut History>, file: Option<&std::path::Path>) -> std::io::Result<()> {
    match (live, file) {
        (Some(history), _) => history.clear(),
        (None, Some(file)) => delete(file),
        (None, None) => Ok(()),
    }
}

fn delete(path: &std::path::Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn identity(key: &str, value: &str) -> String {
    if key == PATH_KEY {
        path_identity_key(value)
    } else {
        value.to_lowercase()
    }
}

fn by_frecency(now: i64) -> impl Fn(&Used, &Used) -> Ordering {
    move |a, b| {
        let a_score = frecency::score(a.count, a.last_used, now);
        let b_score = frecency::score(b.count, b.last_used, now);
        b_score
            .total_cmp(&a_score)
            .then(b.last_used.cmp(&a.last_used))
            .then_with(|| a.value.cmp(&b.value))
    }
}

impl History {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn load(path: PathBuf) -> (Self, Option<String>) {
        let read = match std::fs::read_to_string(&path) {
            Ok(text) => parse(&text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => Err(error.to_string()),
        };
        match read {
            Ok(values) => (
                Self {
                    path: Some(path),
                    values,
                },
                None,
            ),
            Err(problem) => {
                let problem = format!(
                    "The history couldn't be read, so it starts empty: {}: {problem}",
                    path.display()
                );
                (
                    Self {
                        path: Some(path),
                        values: BTreeMap::new(),
                    },
                    Some(problem),
                )
            }
        }
    }

    pub fn record(&mut self, uses: &[(&str, String)], now: i64) -> std::io::Result<()> {
        let mut touched: Vec<&str> = Vec::new();
        for (key, value) in uses {
            let key: &str = key;
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            let id = identity(key, value);
            let stored = if key == PATH_KEY {
                value.to_owned()
            } else {
                id.clone()
            };
            let list = self.values.entry(key.to_owned()).or_default();
            match list
                .iter_mut()
                .find(|used| identity(key, &used.value) == id)
            {
                Some(used) => {
                    used.value = stored;
                    used.count = used.count.saturating_add(1);
                    used.last_used = used.last_used.max(now);
                }
                None => list.push(Used {
                    value: stored,
                    count: 1,
                    last_used: now,
                }),
            }
            if !touched.contains(&key) {
                touched.push(key);
            }
        }
        if touched.is_empty() {
            return Ok(());
        }
        for key in touched {
            if let Some(list) = self.values.get_mut(key) {
                if list.len() > CAP {
                    list.sort_by(by_frecency(now));
                    list.truncate(CAP);
                }
            }
        }
        self.save()
    }

    pub fn ranked(&self, key: &str, now: i64) -> Vec<String> {
        let mut list: Vec<&Used> = self.values.get(key).into_iter().flatten().collect();
        let order = by_frecency(now);
        list.sort_by(|a, b| order(a, b));
        list.into_iter().map(|used| used.value.clone()).collect()
    }

    pub fn clear(&mut self) -> std::io::Result<()> {
        if let Some(path) = &self.path {
            delete(path)?;
        }
        self.values.clear();
        Ok(())
    }

    fn save(&self) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = File {
            version: VERSION,
            values: self.values.clone(),
        };
        let mut text = serde_json::to_string_pretty(&file).map_err(std::io::Error::other)?;
        text.push('\n');
        let mut temporary = path.as_os_str().to_owned();
        temporary.push(".tmp");
        let temporary = PathBuf::from(temporary);
        std::fs::write(&temporary, text)?;
        std::fs::rename(&temporary, path).inspect_err(|_| {
            let _ = std::fs::remove_file(&temporary);
        })
    }
}

fn parse(text: &str) -> Result<BTreeMap<String, Vec<Used>>, String> {
    let file: File = serde_json::from_str(text).map_err(|error| error.to_string())?;
    if file.version != VERSION {
        return Err(format!("unknown version {}", file.version));
    }
    let mut values = file.values;
    for list in values.values_mut() {
        list.retain(|used| !used.value.trim().is_empty());
    }
    Ok(values)
}

#[cfg(test)]
mod tests;
