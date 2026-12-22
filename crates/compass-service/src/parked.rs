use super::drives::Fingerprint;
use super::persistence::UnitNote;
use super::scope::identity;
use crate::log;
use anyhow::{anyhow, Context, Result};
use compass_core::{Checkpoint, Store};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

pub(super) const MAX_AGE_SECS: i64 = 30 * 24 * 60 * 60;
pub(super) const BUDGET_BYTES: u64 = 500 * 1024 * 1024;

const DEPARTED: &str = "parked.departed_unix";
const NOTE: &str = "parked.note";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Parked {
    pub(super) path: PathBuf,
    pub(super) checkpoint: Checkpoint,
    pub(super) note: UnitNote,
    pub(super) departed_unix: i64,
    pub(super) bytes: u64,
}

pub(super) fn folder(store: &Path) -> Option<PathBuf> {
    store.parent().map(|data| data.join("parked"))
}

pub(super) fn file_name(key: &str, journal_id: u64) -> String {
    let letter: String = key.chars().filter(char::is_ascii_alphanumeric).collect();
    format!("{letter}-{journal_id:016x}.db")
}

pub(super) fn notes(note: &UnitNote, departed_unix: i64) -> Vec<(&'static str, String)> {
    vec![
        (
            NOTE,
            serde_json::to_string(note).expect("a unit note is plain strings and flags"),
        ),
        (DEPARTED, departed_unix.to_string()),
    ]
}

pub(super) fn read(path: &Path) -> Result<Parked> {
    let exported = Store::exported_volume(path)?;
    let note = |key: &str| {
        exported
            .meta
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
            .ok_or_else(|| anyhow!("{} has no {key}", path.display()))
    };
    Ok(Parked {
        note: serde_json::from_str(note(NOTE)?).context("read a parked volume's note")?,
        departed_unix: note(DEPARTED)?.parse().context("read a departure time")?,
        checkpoint: exported.checkpoint,
        bytes: std::fs::metadata(path)?.len(),
        path: path.to_path_buf(),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Operation {
    Reason,
    Remove,
    Restamp,
}

struct Reports {
    marks: BTreeMap<(PathBuf, Operation), String>,
}

impl Reports {
    const fn new() -> Self {
        Self {
            marks: BTreeMap::new(),
        }
    }

    fn tell(&mut self, path: &Path, operation: Operation, message: &str) -> bool {
        let key = (path.to_path_buf(), operation);
        if self.marks.get(&key).is_some_and(|told| told == message) {
            return false;
        }
        self.marks.insert(key, message.to_owned());
        true
    }

    fn settle(&mut self, path: &Path, operation: Operation) {
        self.marks.remove(&(path.to_path_buf(), operation));
    }

    fn forget(&mut self, path: &Path) {
        self.marks.retain(|(marked, _), _| marked != path);
    }

    fn keep_listed(&mut self, folder: &Path, listed: &[PathBuf]) {
        self.marks
            .retain(|(marked, _), _| marked.parent() != Some(folder) || listed.contains(marked));
    }
}

static REPORTS: Mutex<Reports> = Mutex::new(Reports::new());

fn reports() -> MutexGuard<'static, Reports> {
    REPORTS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn told(path: &Path, operation: Operation, message: &str) -> bool {
    reports().tell(path, operation, message)
}

pub(super) fn list(folder: &Path) -> Vec<Parked> {
    let Ok(files) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut parked = Vec::new();
    let mut listed = Vec::new();
    let mut whole = true;
    for file in files {
        let Ok(file) = file else {
            whole = false;
            continue;
        };
        let path = file.path();
        listed.push(path.clone());
        match read(&path) {
            Ok(volume) if path.extension().is_some_and(|ext| ext == "db") => parked.push(volume),
            Ok(_) | Err(_) => {
                let reason = format!("deleting {}: not a parked volume", path.display());
                if told(&path, Operation::Reason, &reason) {
                    log::info(&reason);
                }
                remove(&path);
            }
        }
    }
    if whole {
        reports().keep_listed(folder, &listed);
    }
    parked
}

pub(super) fn find(folder: &Path, key: &str, journal_id: u64) -> Option<Parked> {
    let path = folder.join(file_name(key, journal_id));
    if !path.exists() {
        return None;
    }
    match read(&path) {
        Ok(parked) if parked.checkpoint.volume == key => Some(parked),
        _ => {
            remove(&path);
            None
        }
    }
}

pub(super) fn find_volume(folder: &Path, fingerprint: &Fingerprint) -> Option<Parked> {
    let mut found: Vec<Parked> = list(folder)
        .into_iter()
        .filter(|parked| parked.note.volume.as_ref() == Some(fingerprint))
        .collect();
    if found.len() > 1 {
        log::info(&format!(
            "{} parked volumes are {}; none is resumed from",
            found.len(),
            fingerprint.guid
        ));
        return None;
    }
    found.pop()
}

pub(super) fn remove_others(folder: &Path, fingerprint: &Fingerprint, keep: &Path) {
    for parked in list(folder) {
        if parked.note.volume.as_ref() == Some(fingerprint) && parked.path != keep {
            remove(&parked.path);
        }
    }
}

pub(super) fn remove(path: &Path) {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            let message = format!("cannot delete {}: {error}", path.display());
            if told(path, Operation::Remove, &message) {
                log::warn(&message);
            }
        }
        Ok(()) | Err(_) => reports().forget(path),
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Expiry {
    pub(super) delete: Vec<usize>,
    pub(super) restamp: Vec<usize>,
}

pub(super) fn expiry(volumes: &[(i64, u64)], now: i64, max_age: i64, budget: u64) -> Expiry {
    let mut expiry = Expiry::default();
    let mut kept: Vec<(usize, i64, u64)> = Vec::new();
    for (at, &(departed, bytes)) in volumes.iter().enumerate() {
        let departed = if departed > now {
            expiry.restamp.push(at);
            now
        } else {
            departed
        };
        if now - departed >= max_age {
            expiry.delete.push(at);
        } else {
            kept.push((at, departed, bytes));
        }
    }
    kept.sort_by_key(|&(at, departed, bytes)| (departed, std::cmp::Reverse(bytes), at));
    let mut total: u64 = kept.iter().map(|&(_, _, bytes)| bytes).sum();
    for (at, _, bytes) in kept {
        if total <= budget {
            break;
        }
        expiry.delete.push(at);
        total -= bytes;
    }
    expiry.delete.sort_unstable();
    expiry.restamp.retain(|at| !expiry.delete.contains(at));
    expiry
}

pub(super) fn prune(folder: &Path, now: i64) -> usize {
    prune_with(folder, now, MAX_AGE_SECS, BUDGET_BYTES)
}

fn prune_with(folder: &Path, now: i64, max_age: i64, budget: u64) -> usize {
    let parked = list(folder);
    let sizes: Vec<(i64, u64)> = parked
        .iter()
        .map(|volume| (volume.departed_unix, volume.bytes))
        .collect();
    let expiry = expiry(&sizes, now, max_age, budget);
    for &at in &expiry.restamp {
        let path = &parked[at].path;
        match restamp(path, now) {
            Ok(()) => reports().settle(path, Operation::Restamp),
            Err(error) => {
                let message = format!(
                    "cannot correct the departure time of {}: {error:#}",
                    path.display()
                );
                if told(path, Operation::Restamp, &message) {
                    log::warn(&message);
                }
            }
        }
    }
    for &at in &expiry.delete {
        let volume = &parked[at];
        let reason = format!(
            "deleting the parked state of {} ({} bytes, gone since {})",
            volume.checkpoint.volume, volume.bytes, volume.departed_unix
        );
        if told(&volume.path, Operation::Reason, &reason) {
            log::info(&reason);
        }
        remove(&volume.path);
    }
    expiry.delete.len()
}

fn restamp(path: &Path, now: i64) -> Result<()> {
    Store::note_exported(path, DEPARTED, &now.to_string())
}

pub(super) fn volume_of(key: &str) -> PathBuf {
    PathBuf::from(format!("{}\\", key.to_ascii_uppercase()))
}

pub(super) fn is_drive_key(key: &str) -> bool {
    identity(&volume_of(key)) == key && key.len() == 2
}

pub(super) fn letter_of(key: &str) -> Option<char> {
    is_drive_key(key).then(|| key.chars().next()).flatten()
}

pub(super) fn scope_on(scope: &str, from: &str, to: &str) -> String {
    scope
        .split('\n')
        .map(|line| match line.strip_prefix(from) {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{to}{rest}"),
            _ => line.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests;
