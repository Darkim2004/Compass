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
mod tests {
    use super::*;
    use crate::windows::test_support::TempDir;

    const DAY: i64 = 24 * 60 * 60;
    const MIB: u64 = 1024 * 1024;

    /// A scope moved to another letter names that letter's paths and
    /// nothing else changes: an exclusion configured under the old letter
    /// then reads as one under the new letter, which the configuration does
    /// not have, so the notes differ and the volume is scanned.
    #[test]
    fn a_scope_moves_to_another_letter_path_by_path() {
        let scope = "format 3\nntfs true\nroots\ne:\nexclusions\ne:/tmp\nee:/x";
        assert_eq!(
            scope_on(scope, "e:", "f:"),
            "format 3\nntfs true\nroots\nf:\nexclusions\nf:/tmp\nee:/x"
        );
        // An empty last list keeps its line.
        assert_eq!(
            scope_on("roots\ne:\nexclusions\n", "e:", "f:"),
            "roots\nf:\nexclusions\n"
        );
        assert_eq!(letter_of("e:"), Some('e'));
        assert_eq!(letter_of("c:/mnt/vol"), None);
    }

    #[test]
    fn a_parked_volume_is_kept_for_less_than_thirty_days() {
        let now = 1_800_000_000;
        let volumes = [
            (now - 29 * DAY, MIB),
            (now - 30 * DAY + 1, MIB),
            (now - 30 * DAY, MIB),
            (now - 31 * DAY, MIB),
        ];
        assert_eq!(
            expiry(&volumes, now, MAX_AGE_SECS, BUDGET_BYTES),
            Expiry {
                delete: vec![2, 3],
                restamp: Vec::new()
            }
        );
    }

    #[test]
    fn past_the_budget_the_oldest_departures_go_first() {
        let now = 1_800_000_000;
        // 650 MiB in all: the two oldest go, not the largest.
        let volumes = [
            (now - 3 * DAY, 350 * MIB),
            (now - 10 * DAY, 100 * MIB),
            (now - DAY, 150 * MIB),
            (now - 9 * DAY, 50 * MIB),
        ];
        assert_eq!(
            expiry(&volumes, now, MAX_AGE_SECS, BUDGET_BYTES).delete,
            [1, 3]
        );
        // Exactly the budget is within it.
        let fits = [(now - DAY, 250 * MIB), (now - 2 * DAY, 250 * MIB)];
        assert!(expiry(&fits, now, MAX_AGE_SECS, BUDGET_BYTES)
            .delete
            .is_empty());
        // One volume larger than the budget is not kept either.
        let huge = [(now, 501 * MIB)];
        assert_eq!(expiry(&huge, now, MAX_AGE_SECS, BUDGET_BYTES).delete, [0]);
    }

    #[test]
    fn a_departure_in_the_future_counts_as_now() {
        let now = 1_800_000_000;
        let volumes = [(now + 365 * DAY, MIB), (now - DAY, MIB)];
        let decided = expiry(&volumes, now, MAX_AGE_SECS, BUDGET_BYTES);
        assert_eq!(
            decided,
            Expiry {
                delete: Vec::new(),
                restamp: vec![0]
            }
        );
        // Restamped as now, it goes 30 days later like any other.
        assert_eq!(
            expiry(&[(now, MIB)], now + 30 * DAY, MAX_AGE_SECS, BUDGET_BYTES).delete,
            [0]
        );
    }

    /// Parked files on disk: listed, found by unit and journal, aged out,
    /// restamped, and anything else in the folder deleted.
    #[test]
    fn parked_files_are_found_restamped_and_pruned() {
        let temp = TempDir::new();
        let folder = temp.0.join("parked");
        std::fs::create_dir_all(&folder).unwrap();
        let now = 1_800_000_000;
        let park = |key: &str, journal_id: u64, departed: i64| {
            let mut store = Store::in_memory().unwrap();
            let index = compass_core::SearchIndex::new(vec![crate::test_support::entry(&format!(
                "{}\\a.txt",
                key.to_ascii_uppercase()
            ))]);
            let names = |_: &mut compass_core::NameVisitor<'_>| {};
            store
                .save_index(
                    &index,
                    &[compass_core::VolumeImage {
                        checkpoint: Checkpoint {
                            volume: key.into(),
                            root_id: 5,
                            journal_id,
                            next_usn: 0,
                            renames: Vec::new(),
                        },
                        names: &names,
                    }],
                    &[],
                )
                .unwrap();
            let note = UnitNote {
                scope: "scope".into(),
                resumable: true,
                volume: None,
            };
            let meta = notes(&note, departed);
            let meta: Vec<(&str, &str)> = meta.iter().map(|(k, v)| (*k, v.as_str())).collect();
            let path = folder.join(file_name(key, journal_id));
            store
                .export_volume(key, &[volume_of(key).display().to_string()], &meta, &path)
                .unwrap();
            path
        };
        park("e:", 1, now - 31 * DAY);
        park("f:", 2, now + DAY);
        park("g:", 3, now - DAY);
        std::fs::write(folder.join("leftover.tmp"), "x").unwrap();

        let found = find(&folder, "g:", 3).expect("parked by unit and journal");
        assert_eq!(found.checkpoint.journal_id, 3);
        assert_eq!(found.note.scope, "scope");
        assert!(find(&folder, "g:", 4).is_none());

        assert_eq!(prune_with(&folder, now, MAX_AGE_SECS, BUDGET_BYTES), 1);
        let mut left: Vec<(String, i64)> = list(&folder)
            .into_iter()
            .map(|volume| (volume.checkpoint.volume, volume.departed_unix))
            .collect();
        left.sort();
        assert_eq!(left, [("f:".into(), now), ("g:".into(), now - DAY)]);
        assert!(!folder.join("leftover.tmp").exists());
        // A budget of nothing leaves nothing.
        assert_eq!(prune_with(&folder, now, MAX_AGE_SECS, 0), 2);
        assert!(list(&folder).is_empty());
    }

    #[test]
    fn a_drive_key_names_its_drive_root() {
        assert_eq!(volume_of("e:"), PathBuf::from("E:\\"));
        assert!(is_drive_key("e:"));
        assert!(!is_drive_key("//server/share"));
    }
}
