//! The launcher's history of used flag values: `%LOCALAPPDATA%\Compass\
//! ui-history.json`, so that completion can offer the extension or the folder
//! a person uses most before the static lists (issue #63).
//!
//! It is a cache of habits, not a record: it lives in the machine-local
//! profile, never travels with the settings, and is written only by the
//! launcher. A missing file is an empty history; an unreadable or corrupt one
//! is an empty history and a problem to report, and the bad file stays where
//! it is until the next save replaces it.
//!
//! Values are kept per flag (`type`, `kind`, `in`) with a count and the time
//! of the last use; `frecency::score` orders them and decides which go when a
//! flag has more than `CAP`.

use crate::frecency;
use compass_core::path_identity_key;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// The most values kept per flag.
pub const CAP: usize = 200;

/// The format of the file; another number is a file this build cannot read.
const VERSION: u32 = 1;

/// The flag whose values are paths, compared by path identity.
const PATH_KEY: &str = "in";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Used {
    value: String,
    count: u32,
    /// Unix seconds.
    last_used: i64,
}

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    values: BTreeMap<String, Vec<Used>>,
}

/// The values used with each flag (`type`, `kind` or `in`), and the file
/// they are saved in, if any.
#[derive(Clone, Debug, Default)]
pub struct History {
    path: Option<PathBuf>,
    values: BTreeMap<String, Vec<Used>>,
}

/// Where the history lives: `%LOCALAPPDATA%\Compass\ui-history.json`, or
/// `None` when `LOCALAPPDATA` is not set.
pub fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").filter(|base| !base.is_empty())?;
    Some(PathBuf::from(base).join("Compass").join("ui-history.json"))
}

/// What makes two values of a flag the same one: the path identity for
/// folders, the lowercase text otherwise.
fn identity(key: &str, value: &str) -> String {
    if key == PATH_KEY {
        path_identity_key(value)
    } else {
        value.to_lowercase()
    }
}

/// Best frecency first; then the more recent, then the value, so the order
/// never depends on how the values were stored.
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
    /// Empty, not backed by a file (for tests and when history is off).
    pub fn empty() -> Self {
        Self::default()
    }

    /// Read `path`. A missing file is an empty history and no problem; an
    /// unreadable or corrupt one is an empty history and a problem for the
    /// launcher to report.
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
                    "{}: {problem}; starting with an empty history",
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

    /// Record one use of each `(flag, value)` at `now` (unix seconds) and
    /// save. Empty values are ignored. `type` and `kind` values are the same
    /// value whatever their case (kept lowercase); `in` values are the same
    /// folder by path identity (the latest spelling is kept). A flag keeps
    /// at most `CAP` values: the least frecent go. Memory is updated even
    /// when saving fails, and the error is returned.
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

    /// The values of `key`, best frecency first (ties: the more recent, then
    /// the value), as stored.
    pub fn ranked(&self, key: &str, now: i64) -> Vec<String> {
        let mut list: Vec<&Used> = self.values.get(key).into_iter().flatten().collect();
        let order = by_frecency(now);
        list.sort_by(|a, b| order(a, b));
        list.into_iter().map(|used| used.value.clone()).collect()
    }

    /// Forget everything and delete the file (a missing file is fine).
    pub fn clear(&mut self) -> std::io::Result<()> {
        self.values.clear();
        let Some(path) = &self.path else {
            return Ok(());
        };
        match std::fs::remove_file(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// Write a temporary file next to the history and rename it over, so a
    /// crash or a full disk leaves the old file whole.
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

/// The values of a history file, or why it cannot be used.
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
