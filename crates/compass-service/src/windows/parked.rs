//! Volumes that went away, kept on disk for when they come back (issue
//! #94).
//!
//! When a drive followed through its change journal goes away (removed
//! while the service runs, or missing at a start), what the store holds of
//! it is moved out of `index.db` into a file of its own in the `parked`
//! folder of the data directory: its entries, file names, journal position,
//! note and denied paths (`Store::export_volume`). Nothing of it is in
//! memory. When the same volume comes back with its journal still holding
//! every change since, the file is moved back (`Store::import_volume`) and
//! the journal replayed, instead of scanning the volume again. It is found
//! by its fingerprint (issue #39), on whatever letter it comes back on, and
//! its paths are moved to that letter as it is read back; a file parked
//! before fingerprints were kept is found only on its own letter, by its
//! journal.
//!
//! A parked volume is kept for 30 days after it went away, and all of them
//! together in at most 500 MiB of files: past that, the oldest departures
//! are deleted first (user decision, 2026-11-26). One file per volume makes
//! the budget the files' real sizes, and deleting one gives its space back
//! at once, which rows deleted inside one database would not (SQLite keeps
//! their pages for reuse).

use super::drives::Fingerprint;
use super::persistence::UnitNote;
use super::scope::identity;
use crate::log;
use anyhow::{anyhow, Context, Result};
use compass_core::{Checkpoint, Store};
use std::path::{Path, PathBuf};

/// How long a parked volume is kept after it went away.
pub(super) const MAX_AGE_SECS: i64 = 30 * 24 * 60 * 60;
/// How many bytes of parked volumes are kept at most, all together.
pub(super) const BUDGET_BYTES: u64 = 500 * 1024 * 1024;

// The notes a parked volume is saved with.
const DEPARTED: &str = "parked.departed_unix";
const NOTE: &str = "parked.note";

/// One parked volume, as its file describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Parked {
    pub(super) path: PathBuf,
    /// The volume's name in the store (its unit's key, `e:`), root ID,
    /// journal ID and the position its journal had reached.
    pub(super) checkpoint: Checkpoint,
    /// Its unit's note when it went away.
    pub(super) note: UnitNote,
    /// When it went away, in seconds since the Unix epoch.
    pub(super) departed_unix: i64,
    pub(super) bytes: u64,
}

/// The folder of the parked volumes, beside the store at `store`.
pub(super) fn folder(store: &Path) -> Option<PathBuf> {
    store.parent().map(|data| data.join("parked"))
}

/// The file a volume is parked in: one per unit key and journal, so a
/// volume found again by its letter and journal finds its file.
pub(super) fn file_name(key: &str, journal_id: u64) -> String {
    let letter: String = key.chars().filter(char::is_ascii_alphanumeric).collect();
    format!("{letter}-{journal_id:016x}.db")
}

/// The notes to park a volume with.
pub(super) fn notes(note: &UnitNote, departed_unix: i64) -> Vec<(&'static str, String)> {
    vec![
        (
            NOTE,
            serde_json::to_string(note).expect("a unit note is plain strings and flags"),
        ),
        (DEPARTED, departed_unix.to_string()),
    ]
}

/// Read the parked volume at `path`.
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

/// Every parked volume in `folder`. A file that is not one (a leftover of
/// an interrupted write, another schema) is deleted: it can never be
/// resumed from.
pub(super) fn list(folder: &Path) -> Vec<Parked> {
    let Ok(files) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut parked = Vec::new();
    for file in files.flatten() {
        let path = file.path();
        match read(&path) {
            Ok(volume) if path.extension().is_some_and(|ext| ext == "db") => parked.push(volume),
            Ok(_) | Err(_) => {
                log::info(&format!("deleting {}: not a parked volume", path.display()));
                remove(&path);
            }
        }
    }
    parked
}

/// The parked volume of the unit `key` with the journal `journal_id`.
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

/// The parked volume whose note says it is `fingerprint`, on whatever
/// letter it was parked from (issue #39). Two such files say nothing: none
/// is found.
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

/// Delete the parked volumes that are `fingerprint`, but `keep`: a volume
/// parked anew replaces what was parked of it before.
pub(super) fn remove_others(folder: &Path, fingerprint: &Fingerprint, keep: &Path) {
    for parked in list(folder) {
        if parked.note.volume.as_ref() == Some(fingerprint) && parked.path != keep {
            remove(&parked.path);
        }
    }
}

/// Delete a parked volume's file.
pub(super) fn remove(path: &Path) {
    if let Err(error) = std::fs::remove_file(path) {
        if error.kind() != std::io::ErrorKind::NotFound {
            log::warn(&format!("cannot delete {}: {error}", path.display()));
        }
    }
}

/// What to do with the parked volumes at `now` (seconds since the Unix
/// epoch), each given as when it went away and its size.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Expiry {
    /// The volumes to delete, by position: those gone for `max_age` or
    /// more, then the oldest departures until the rest fit in `budget`.
    pub(super) delete: Vec<usize>,
    /// Volumes whose departure lies in the future (the clock was set
    /// back): they count as gone now, which is written down, so that no
    /// clock change keeps one for ever.
    pub(super) restamp: Vec<usize>,
}

/// Decide `Expiry` at `now`. A volume gone for less than `max_age` is
/// kept (budget allowing); one gone for exactly `max_age` is not.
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
    // The oldest departures go first; of two that left at the same time,
    // the larger.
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

/// Apply `expiry` at `now` to the parked volumes in `folder`, with the
/// age and budget of `MAX_AGE_SECS` and `BUDGET_BYTES`. Returns how many
/// were deleted.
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
        if let Err(error) = restamp(&parked[at].path, now) {
            log::warn(&format!(
                "cannot correct the departure time of {}: {error:#}",
                parked[at].path.display()
            ));
        }
    }
    for &at in &expiry.delete {
        let volume = &parked[at];
        log::info(&format!(
            "deleting the parked state of {} ({} bytes, gone since {})",
            volume.checkpoint.volume, volume.bytes, volume.departed_unix
        ));
        remove(&volume.path);
    }
    expiry.delete.len()
}

/// Record `now` as when the volume parked at `path` went away.
fn restamp(path: &Path, now: i64) -> Result<()> {
    Store::note_exported(path, DEPARTED, &now.to_string())
}

/// The drive root of the unit `key` (`e:` gives `E:\`).
pub(super) fn volume_of(key: &str) -> PathBuf {
    PathBuf::from(format!("{}\\", key.to_ascii_uppercase()))
}

/// Whether `key` is the unit key of a drive root, as parking needs.
pub(super) fn is_drive_key(key: &str) -> bool {
    identity(&volume_of(key)) == key && key.len() == 2
}

/// The drive letter of the unit `key` of a drive root (`e:` gives `e`).
pub(super) fn letter_of(key: &str) -> Option<char> {
    is_drive_key(key).then(|| key.chars().next()).flatten()
}

/// `scope`, a unit's scope note (`Scanner::scope_note`), with every path
/// on the volume of the unit `from` moved to the volume of the unit `to`
/// (issue #39): what was indexed on a volume parked from one letter, as it
/// would read on another. Paths of other volumes, and the rest of the note,
/// are left as they are.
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
