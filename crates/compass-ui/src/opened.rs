use crate::{frecency, history, json_file};
use compass_core::{fold, path_identity_key};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const CAP: usize = 500;

pub const PICKS_PER_ITEM: usize = 8;

pub const MAX_QUERY_CHARS: usize = 64;

const VERSION: u32 = 1;

const SAME_QUERY: f64 = 1.0;
const LONGER_QUERY: f64 = 0.6;
const SHORTER_QUERY: f64 = 0.4;

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Item {
    Path(String),
    App(String),
    Setting(String),
}

impl Item {
    pub fn identity(&self) -> Item {
        match self {
            Item::Path(path) => Item::Path(path_identity_key(path)),
            Item::App(_) | Item::Setting(_) => self.clone(),
        }
    }

    fn is_valid(&self) -> bool {
        match self {
            Item::Path(value) | Item::App(value) | Item::Setting(value) => !value.trim().is_empty(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Pick {
    query: String,
    count: u32,
    last_used: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Used {
    item: Item,
    count: u32,
    last_used: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    picks: Vec<Pick>,
}

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    items: Vec<Used>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Weight {
    pub item: Item,
    pub uses: f64,
    pub picks: f64,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    items: Vec<Used>,
}

impl Snapshot {
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn weights(&self, query: Option<&str>, now: i64) -> Vec<Weight> {
        let typed = query.and_then(pick_query);
        self.items
            .iter()
            .map(|used| Weight {
                item: used.item.clone(),
                uses: frecency::score(used.count, used.last_used, now),
                picks: typed.as_deref().map_or(0.0, |typed| {
                    used.picks
                        .iter()
                        .map(|pick| {
                            factor(&pick.query, typed)
                                * frecency::score(pick.count, pick.last_used, now)
                        })
                        .sum()
                }),
            })
            .collect()
    }
}

#[derive(Default)]
pub struct Shared(Mutex<(Arc<Snapshot>, Option<u64>)>);

impl Shared {
    fn published(&self) -> std::sync::MutexGuard<'_, (Arc<Snapshot>, Option<u64>)> {
        self.0.lock().unwrap_or_else(|lock| lock.into_inner())
    }

    pub fn current(&self) -> Arc<Snapshot> {
        Arc::clone(&self.published().0)
    }

    pub fn token(&self) -> Option<u64> {
        self.published().1
    }

    pub fn publish(&self, snapshot: Snapshot, token: Option<u64>) {
        let snapshot = Arc::new(snapshot);
        *self.published() = (snapshot, token);
    }
}

#[derive(Clone, Debug, Default)]
pub struct Opened {
    path: Option<PathBuf>,
    items: Vec<Used>,
}

pub fn default_path() -> Option<PathBuf> {
    path_from(
        std::env::var_os(history::FIXTURE_VARIABLE),
        std::env::var_os("LOCALAPPDATA"),
    )
}

fn path_from(fixture: Option<OsString>, local: Option<OsString>) -> Option<PathBuf> {
    if let Some(mut file) = fixture.filter(|file| !file.is_empty()) {
        file.push(".opened.json");
        return Some(PathBuf::from(file));
    }
    let base = local.filter(|base| !base.is_empty())?;
    Some(PathBuf::from(base).join("Compass").join("ui-opened.json"))
}

pub fn clear(live: Option<&mut Opened>, file: Option<&Path>) -> std::io::Result<()> {
    match (live, file) {
        (Some(opened), _) => opened.clear(),
        (None, Some(file)) => json_file::delete(file),
        (None, None) => Ok(()),
    }
}

pub fn pick_query(query: &str) -> Option<String> {
    let query = fold(&query.split_whitespace().collect::<Vec<_>>().join(" "));
    let length = query.chars().count();
    (1..=MAX_QUERY_CHARS).contains(&length).then_some(query)
}

fn factor(picked: &str, typed: &str) -> f64 {
    if picked == typed {
        SAME_QUERY
    } else if picked.starts_with(typed) {
        LONGER_QUERY
    } else if typed.starts_with(picked) {
        SHORTER_QUERY
    } else {
        0.0
    }
}

fn by_frecency<'a, T>(
    now: i64,
    uses: impl Fn(&T) -> (u32, i64) + 'a,
) -> impl Fn(&T, &T) -> Ordering + 'a {
    move |a, b| {
        let (a_count, a_last) = uses(a);
        let (b_count, b_last) = uses(b);
        frecency::score(b_count, b_last, now)
            .total_cmp(&frecency::score(a_count, a_last, now))
            .then(b_last.cmp(&a_last))
    }
}

fn trim(items: &mut Vec<Used>, now: i64) {
    for used in items.iter_mut() {
        if used.picks.len() > PICKS_PER_ITEM {
            used.picks
                .sort_by(by_frecency(now, |pick: &Pick| (pick.count, pick.last_used)));
            used.picks.truncate(PICKS_PER_ITEM);
        }
    }
    if items.len() > CAP {
        items.sort_by(by_frecency(now, |used: &Used| (used.count, used.last_used)));
        items.truncate(CAP);
    }
}

impl Opened {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn load(path: PathBuf, now: i64) -> (Self, Option<String>) {
        let read = match json_file::read(&path) {
            Ok(Some(text)) => parse(&text, now),
            Ok(None) => Ok(Vec::new()),
            Err(error) => Err(error.to_string()),
        };
        match read {
            Ok(items) => (
                Self {
                    path: Some(path),
                    items,
                },
                None,
            ),
            Err(problem) => {
                let problem = format!(
                    "The history of opened items couldn't be read, so it starts empty: {}: {problem}",
                    path.display()
                );
                (
                    Self {
                        path: Some(path),
                        items: Vec::new(),
                    },
                    Some(problem),
                )
            }
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            items: self.items.clone(),
        }
    }

    pub fn record(&mut self, item: Item, query: Option<&str>, now: i64) -> bool {
        if !item.is_valid() {
            return false;
        }
        let identity = item.identity();
        let index = match self
            .items
            .iter()
            .position(|used| used.item.identity() == identity)
        {
            Some(index) => {
                let used = &mut self.items[index];
                used.item = item;
                used.count = used.count.saturating_add(1);
                used.last_used = used.last_used.max(now);
                index
            }
            None => {
                self.items.push(Used {
                    item,
                    count: 1,
                    last_used: now,
                    picks: Vec::new(),
                });
                self.items.len() - 1
            }
        };
        if let Some(query) = query.and_then(pick_query) {
            let picks = &mut self.items[index].picks;
            match picks.iter_mut().find(|pick| pick.query == query) {
                Some(pick) => {
                    pick.count = pick.count.saturating_add(1);
                    pick.last_used = pick.last_used.max(now);
                }
                None => picks.push(Pick {
                    query,
                    count: 1,
                    last_used: now,
                }),
            }
        }
        trim(&mut self.items, now);
        true
    }

    pub fn clear(&mut self) -> std::io::Result<()> {
        if let Some(path) = &self.path {
            json_file::delete(path)?;
        }
        self.items.clear();
        Ok(())
    }

    pub fn save(&self) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let file = File {
            version: VERSION,
            items: self.items.clone(),
        };
        json_file::save(path, &file)
    }
}

fn parse(text: &str, now: i64) -> Result<Vec<Used>, String> {
    let file: File = serde_json::from_str(text).map_err(|error| error.to_string())?;
    if file.version != VERSION {
        return Err(format!("unknown version {}", file.version));
    }
    let mut items = file.items;
    items.retain(|used| used.item.is_valid());
    for used in &mut items {
        used.picks
            .retain(|pick| pick_query(&pick.query).as_deref() == Some(pick.query.as_str()));
    }
    trim(&mut items, now);
    Ok(items)
}

#[cfg(test)]
mod tests;
