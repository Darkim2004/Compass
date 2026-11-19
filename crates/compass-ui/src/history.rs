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
mod tests {
    use super::*;
    use crate::frecency::HALF_LIFE_SECS;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    const NOW: i64 = 1_763_500_000;
    const DAY: i64 = 24 * 3600;

    /// A folder under the system's temporary one, removed when dropped.
    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let directory = std::env::temp_dir().join(format!(
                "compass-ui-history-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&directory);
            Self(directory)
        }

        fn file(&self) -> PathBuf {
            self.0.join("Compass").join("ui-history.json")
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn use_of(key: &'static str, value: &str) -> (&'static str, String) {
        (key, value.to_owned())
    }

    fn record(history: &mut History, key: &'static str, value: &str, now: i64) {
        history.record(&[use_of(key, value)], now).unwrap();
    }

    #[test]
    fn the_most_frecent_value_comes_first() {
        let mut history = History::empty();
        for _ in 0..3 {
            record(&mut history, "type", "pdf", NOW - DAY);
        }
        record(&mut history, "type", "rs", NOW - DAY);
        record(&mut history, "type", "txt", NOW);
        record(&mut history, "kind", "folder", NOW);
        assert_eq!(history.ranked("type", NOW), ["pdf", "txt", "rs"]);
        // Same count: the more recent first; same time as well: by value.
        record(&mut history, "type", "md", NOW);
        assert_eq!(history.ranked("type", NOW), ["pdf", "md", "txt", "rs"]);
        assert_eq!(history.ranked("kind", NOW), ["folder"]);
        assert!(history.ranked("in", NOW).is_empty());
    }

    #[test]
    fn an_old_frequent_value_loses_to_a_recent_one_after_enough_half_lives() {
        let mut history = History::empty();
        for _ in 0..8 {
            record(&mut history, "type", "pdf", NOW);
        }
        record(&mut history, "type", "rs", NOW + 6 * HALF_LIFE_SECS);
        assert_eq!(history.ranked("type", NOW), ["pdf", "rs"]);
        let later = NOW + 6 * HALF_LIFE_SECS;
        assert_eq!(history.ranked("type", later), ["rs", "pdf"]);
    }

    #[test]
    fn type_and_kind_values_merge_whatever_their_case() {
        let mut history = History::empty();
        record(&mut history, "type", "PDF", NOW);
        record(&mut history, "type", "pdf", NOW + 1);
        record(&mut history, "type", "Pdf", NOW + 2);
        record(&mut history, "kind", "Folder", NOW);
        assert_eq!(history.ranked("type", NOW + 2), ["pdf"]);
        assert_eq!(history.ranked("kind", NOW + 2), ["folder"]);
        assert_eq!(history.values["type"][0].count, 3);
    }

    #[test]
    fn folders_merge_by_path_identity_and_keep_the_latest_spelling() {
        let mut history = History::empty();
        record(&mut history, "in", r"C:\Users\A\Docs", NOW);
        record(&mut history, "in", "c:/users/a/docs/", NOW + 1);
        record(&mut history, "in", r"D:\Work", NOW + 1);
        assert_eq!(
            history.ranked("in", NOW + 1),
            ["c:/users/a/docs/".to_owned(), r"D:\Work".to_owned()]
        );
        assert_eq!(history.values["in"][0].count, 2);
    }

    #[test]
    fn empty_values_are_ignored_and_write_nothing() {
        let temp = Temp::new();
        let (mut history, _) = History::load(temp.file());
        history
            .record(&[use_of("type", ""), use_of("in", "  ")], NOW)
            .unwrap();
        assert!(history.ranked("type", NOW).is_empty());
        assert!(history.ranked("in", NOW).is_empty());
        assert!(!temp.file().exists());
    }

    #[test]
    fn a_flag_keeps_at_most_the_cap_and_the_least_frecent_go() {
        let mut history = History::empty();
        for number in 0..=CAP {
            // The first is the oldest, so the least frecent.
            record(
                &mut history,
                "type",
                &format!("t{number:03}"),
                NOW + number as i64,
            );
        }
        let kept = history.ranked("type", NOW + CAP as i64);
        assert_eq!(kept.len(), CAP);
        assert!(!kept.contains(&"t000".to_owned()));
        assert_eq!(kept[0], format!("t{CAP:03}"));
        // The cap is per flag.
        record(&mut history, "kind", "file", NOW);
        assert_eq!(history.ranked("type", NOW + CAP as i64).len(), CAP);
    }

    #[test]
    fn a_frequent_value_survives_the_cap_over_newer_single_uses() {
        let mut history = History::empty();
        for _ in 0..5 {
            record(&mut history, "type", "old", NOW);
        }
        for number in 0..CAP {
            record(&mut history, "type", &format!("t{number:03}"), NOW + 1);
        }
        let kept = history.ranked("type", NOW + 1);
        assert_eq!(kept.len(), CAP);
        assert_eq!(kept[0], "old");
        // Among the equally frecent, the value order decides who goes.
        assert!(!kept.contains(&format!("t{:03}", CAP - 1)));
        assert!(kept.contains(&"t000".to_owned()));
    }

    #[test]
    fn the_history_is_saved_and_loaded_back() {
        let temp = Temp::new();
        let (mut history, problem) = History::load(temp.file());
        assert_eq!(problem, None);
        record(&mut history, "type", "pdf", NOW);
        record(&mut history, "type", "pdf", NOW + 5);
        record(&mut history, "in", r"C:\Work", NOW + 5);
        assert!(temp.file().exists());
        // No temporary file is left behind.
        let leftovers: Vec<_> = std::fs::read_dir(temp.file().parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(leftovers, ["ui-history.json"]);

        let (loaded, problem) = History::load(temp.file());
        assert_eq!(problem, None);
        assert_eq!(loaded.ranked("type", NOW + 5), ["pdf"]);
        assert_eq!(loaded.ranked("in", NOW + 5), [r"C:\Work"]);
        assert_eq!(loaded.values["type"][0].count, 2);
        assert_eq!(loaded.values["type"][0].last_used, NOW + 5);
    }

    #[test]
    fn the_file_has_the_documented_shape() {
        let temp = Temp::new();
        let (mut history, _) = History::load(temp.file());
        record(&mut history, "type", "pdf", NOW);
        let text = std::fs::read_to_string(temp.file()).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&text).unwrap(),
            serde_json::json!({
                "version": 1,
                "values": { "type": [{ "value": "pdf", "count": 1, "last_used": NOW }] }
            })
        );
    }

    #[test]
    fn a_missing_file_is_an_empty_history_without_a_problem() {
        let temp = Temp::new();
        let (history, problem) = History::load(temp.file());
        assert_eq!(problem, None);
        assert!(history.ranked("type", NOW).is_empty());
        assert!(!temp.file().exists());
    }

    #[test]
    fn a_corrupt_file_is_an_empty_history_and_a_problem_until_the_next_save() {
        let temp = Temp::new();
        std::fs::create_dir_all(temp.file().parent().unwrap()).unwrap();
        for text in [
            "not json",
            "[1]",
            r#"{ "version": 1 }"#,
            r#"{ "version": 2, "values": {} }"#,
        ] {
            std::fs::write(temp.file(), text).unwrap();
            let (mut history, problem) = History::load(temp.file());
            let problem = problem.unwrap_or_else(|| panic!("{text}: no problem"));
            assert!(problem.contains("ui-history.json"), "{problem}");
            assert!(history.ranked("type", NOW).is_empty());
            // Left in place until a save replaces it.
            assert_eq!(std::fs::read_to_string(temp.file()).unwrap(), text);
            record(&mut history, "type", "pdf", NOW);
            let (loaded, problem) = History::load(temp.file());
            assert_eq!(
                (loaded.ranked("type", NOW), problem),
                (vec!["pdf".to_owned()], None)
            );
        }
    }

    #[test]
    fn an_unreadable_file_is_a_problem_too() {
        let temp = Temp::new();
        // A folder where the file should be cannot be read as one.
        std::fs::create_dir_all(temp.file()).unwrap();
        let (history, problem) = History::load(temp.file());
        assert!(problem.is_some());
        assert!(history.ranked("type", NOW).is_empty());
    }

    #[test]
    fn clearing_forgets_everything_and_deletes_the_file() {
        let temp = Temp::new();
        let (mut history, _) = History::load(temp.file());
        record(&mut history, "type", "pdf", NOW);
        assert!(temp.file().exists());
        history.clear().unwrap();
        assert!(history.ranked("type", NOW).is_empty());
        assert!(!temp.file().exists());
        // Nothing to delete is fine, with or without a file behind it.
        history.clear().unwrap();
        History::empty().clear().unwrap();
        let (loaded, problem) = History::load(temp.file());
        assert_eq!((loaded.ranked("type", NOW), problem), (Vec::new(), None));
    }

    #[test]
    fn a_failed_save_is_returned_and_memory_is_still_updated() {
        let temp = Temp::new();
        // The parent folder cannot be created: a file is in its way.
        std::fs::create_dir_all(&temp.0).unwrap();
        std::fs::write(temp.0.join("Compass"), "a file").unwrap();
        let (mut history, _) = History::load(temp.file());
        assert!(history.record(&[use_of("type", "pdf")], NOW).is_err());
        assert_eq!(history.ranked("type", NOW), ["pdf"]);
    }

    #[test]
    fn the_default_path_is_under_the_local_app_data_folder() {
        // The environment is shared by the tests: only the shape is checked
        // when it is set.
        if let Some(path) = default_path() {
            assert!(path.ends_with(PathBuf::from("Compass").join("ui-history.json")));
        }
    }
}
