//! USN journal replay: translating change records into index deltas.

use super::delta::{rescan_into, Delta};
use super::metadata::entry_from_path;
use super::scope::{identity, Scope};
use super::state::{SharedState, CURSOR_ISSUE, JOURNAL_ISSUE, NON_UNICODE_NOTICE};
use super::volume::{Unplaced, VolumeTree};
use anyhow::{Context, Result};
use compass_windows::{replay_usn_journal, usn_reason, UsnChange, UsnCursor};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub(super) struct VolumeJournal {
    volume: PathBuf,
    cursor: UsnCursor,
    tree: VolumeTree,
    /// IDs since the last full scan whose path could not be resolved.
    unresolved: HashSet<u64>,
    /// IDs since the last full scan skipped for non-Unicode names.
    non_unicode: HashSet<u64>,
}

impl VolumeJournal {
    pub(super) fn new(volume: PathBuf, cursor: UsnCursor, tree: VolumeTree) -> Self {
        Self {
            volume,
            cursor,
            tree,
            unresolved: HashSet::new(),
            non_unicode: HashSet::new(),
        }
    }

    /// Root of the volume this journal belongs to.
    pub(super) fn volume(&self) -> &Path {
        &self.volume
    }
}

#[derive(Serialize, Deserialize)]
struct SavedCursor {
    volume: String,
    journal_id: u64,
    next_usn: i64,
}

/// Read one buffer from every journal; returns the delta and whether any
/// cursor moved (more records may follow).
pub(super) fn replay_journals(
    journals: &mut [VolumeJournal],
    scope: &Scope,
) -> Result<(Delta, bool)> {
    let mut delta = Delta::default();
    let mut cursors_moved = false;
    for journal in journals {
        let before = journal.cursor;
        let changes = replay_usn_journal(&journal.volume, &mut journal.cursor)
            .with_context(|| format!("replay USN journal for {}", journal.volume.display()))?;
        cursors_moved |= journal.cursor != before;
        // Every record in one buffer was written before the buffer was
        // read, so one metadata read per unmoved file reflects them all.
        let mut stat_cache = HashSet::new();
        for change in changes {
            apply_usn_change(journal, &change, scope, &mut delta, &mut stat_cache);
        }
    }
    Ok((delta, cursors_moved))
}

/// Translate one journal record into tree and index changes. Records are
/// processed some time after they were written, so the file may already
/// be gone or renamed; that is normal and later records describe it.
fn apply_usn_change(
    journal: &mut VolumeJournal,
    change: &UsnChange,
    scope: &Scope,
    delta: &mut Delta,
    stat_cache: &mut HashSet<u64>,
) {
    let id = change.file_reference_number;
    let reason = change.reason;
    if reason & usn_reason::RENAME_OLD_NAME != 0 && reason & usn_reason::RENAME_NEW_NAME == 0 {
        // The matching new-name record carries the destination. Until it
        // arrives the tree keeps the source path, which move handling needs.
        return;
    }
    let previous = journal.tree.known_path(id);
    if reason & usn_reason::FILE_DELETE != 0 {
        let path = previous.or_else(|| {
            journal
                .tree
                .resolve(change.parent_file_reference_number, &journal.volume)
                .ok()
                .map(|parent| parent.join(&change.name))
        });
        if let Some(path) = path {
            if scope.contains(&path) {
                delta.remove(&path);
            }
        }
        journal.tree.remove(id);
        stat_cache.remove(&id);
        journal.non_unicode.remove(&id);
        return;
    }

    journal.tree.insert(
        id,
        change.parent_file_reference_number,
        &change.name,
        change.name_is_unicode,
    );
    let path = match journal.tree.resolve(id, &journal.volume) {
        Ok(path) => path,
        Err(unplaced) => {
            match unplaced {
                Unplaced::NonUnicode => journal.non_unicode.insert(id),
                Unplaced::Unknown => journal.unresolved.insert(id),
            };
            if let Some(previous) = previous.filter(|path| scope.contains(path)) {
                delta.remove(&previous);
            }
            stat_cache.remove(&id);
            return;
        }
    };
    journal.non_unicode.remove(&id);
    // Exact comparison, so a case-only rename also re-paths descendants.
    let moved_from = previous.filter(|previous| *previous != path);
    if let Some(previous) = &moved_from {
        stat_cache.remove(&id);
        if scope.contains(previous) {
            delta.remove(previous);
        }
    }
    if !scope.contains(&path) {
        return;
    }
    if !stat_cache.insert(id) && moved_from.is_none() {
        return;
    }
    match entry_from_path(&path, &change.name, change.file_attributes) {
        Ok(entry) => {
            let is_dir = entry.is_dir;
            delta.upsert(entry);
            if is_dir && moved_from.is_some() {
                // Descendants' paths changed (or entered the scope).
                rescan_into(&path, scope, delta);
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => delta.remove(&path),
        Err(error) => {
            delta.remove(&path);
            delta.issue(
                &path,
                format!("metadata unavailable for {}: {error}", path.display()),
            );
        }
    }
}

pub(super) fn record_journal_counts(shared: &SharedState, journals: &[VolumeJournal]) {
    if let Ok(mut state) = shared.write() {
        for journal in journals {
            let volume = identity(&journal.volume);
            state.set_issue(
                format!("{JOURNAL_ISSUE}{volume}"),
                (!journal.unresolved.is_empty()).then(|| {
                    format!(
                        "{} changed entries under {} could not be placed; the next periodic \
                         scan will reconcile them",
                        journal.unresolved.len(),
                        journal.volume.display()
                    )
                }),
            );
            state.set_notice(
                format!("{NON_UNICODE_NOTICE}{volume}"),
                (!journal.non_unicode.is_empty()).then(|| {
                    format!(
                        "skipped {} changed entries with non-Unicode names under {}",
                        journal.non_unicode.len(),
                        journal.volume.display()
                    )
                }),
            );
        }
    }
}

pub(super) fn record_cursor_save(shared: &SharedState, result: Result<()>) {
    if let Ok(mut state) = shared.write() {
        state.set_issue(
            CURSOR_ISSUE,
            result
                .err()
                .map(|err| format!("cannot save USN cursors: {err:#}")),
        );
    }
}

pub(super) fn save_journal_cursors(
    data_directory: &Path,
    journals: &[VolumeJournal],
) -> Result<()> {
    let cursors = journals
        .iter()
        .map(|journal| SavedCursor {
            volume: journal.volume.to_string_lossy().into_owned(),
            journal_id: journal.cursor.journal_id,
            next_usn: journal.cursor.next_usn,
        })
        .collect::<Vec<_>>();
    let bytes = serde_json::to_vec(&cursors).context("serialize USN cursors")?;
    let path = data_directory.join("usn-cursors.json");
    let temporary = data_directory.join("usn-cursors.json.tmp");
    std::fs::write(&temporary, bytes).context("write USN cursor file")?;
    std::fs::rename(&temporary, &path).context("replace USN cursor file")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::scope::path_eq;
    use crate::windows::test_support::TempDir;
    use compass_core::{attribute, path_identity_key};
    use std::sync::atomic::AtomicBool;

    const ROOT_ID: u64 = 1;
    /// A record index far beyond any real MFT, so lookups by ID fail.
    const BOGUS_ID: u64 = 0x0000_ffff_ffff_fff0;
    static NEVER_CANCELLED: AtomicBool = AtomicBool::new(false);

    fn journal_at(root: &Path) -> VolumeJournal {
        VolumeJournal::new(
            root.to_path_buf(),
            UsnCursor {
                journal_id: 0,
                next_usn: 0,
            },
            VolumeTree::new(root.to_path_buf(), ROOT_ID),
        )
    }

    fn change(id: u64, parent: u64, name: &str, reason: u32, directory: bool) -> UsnChange {
        UsnChange {
            file_reference_number: id,
            parent_file_reference_number: parent,
            usn: 0,
            reason,
            file_attributes: if directory { attribute::DIRECTORY } else { 0 },
            name: name.into(),
            name_is_unicode: true,
        }
    }

    /// Apply records against `roots` with no exclusions, one stat cache per call.
    fn apply_all(journal: &mut VolumeJournal, roots: &[PathBuf], records: &[UsnChange]) -> Delta {
        let scope = Scope {
            roots,
            exclusions: &[],
            cancel: &NEVER_CANCELLED,
        };
        let mut delta = Delta::default();
        let mut stat_cache = HashSet::new();
        for record in records {
            apply_usn_change(journal, record, &scope, &mut delta, &mut stat_cache);
        }
        delta
    }

    fn key(path: &Path) -> String {
        identity(path)
    }

    #[test]
    fn non_unicode_names_are_skipped_during_replay() {
        let temp = TempDir::new();
        let mut journal = journal_at(&temp.0);
        let mut lossy = change(30, ROOT_ID, "\u{FFFD}.txt", usn_reason::FILE_CREATE, false);
        lossy.name_is_unicode = false;
        let delta = apply_all(&mut journal, std::slice::from_ref(&temp.0), &[lossy]);
        assert!(delta.is_empty());
        assert_eq!(journal.non_unicode.len(), 1);
        assert!(journal.unresolved.is_empty());
    }

    #[test]
    fn short_lived_and_renamed_directories_do_not_fail_replay() {
        let temp = TempDir::new();
        let root = temp.0.clone();
        std::fs::create_dir_all(root.join("final")).unwrap();
        std::fs::write(root.join("final").join("a.txt"), "a").unwrap();
        let mut journal = journal_at(&root);
        // A directory is created, filled, and renamed before the poll reads the
        // journal, so its original path no longer exists. Then a second
        // directory is created, filled, and deleted entirely.
        let delta = apply_all(
            &mut journal,
            std::slice::from_ref(&root),
            &[
                change(10, ROOT_ID, "tmp", usn_reason::FILE_CREATE, true),
                change(11, 10, "a.txt", usn_reason::FILE_CREATE, false),
                change(10, ROOT_ID, "tmp", usn_reason::RENAME_OLD_NAME, true),
                change(10, ROOT_ID, "final", usn_reason::RENAME_NEW_NAME, true),
                change(20, ROOT_ID, "gone", usn_reason::FILE_CREATE, true),
                change(21, 20, "x.txt", usn_reason::FILE_CREATE, false),
                change(21, 20, "x.txt", usn_reason::FILE_DELETE, false),
                change(20, ROOT_ID, "gone", usn_reason::FILE_DELETE, true),
            ],
        );
        assert!(journal.unresolved.is_empty());
        let parts = delta.finish();
        assert!(parts.path_issues.is_empty(), "{:?}", parts.path_issues);
        let upserted: Vec<String> = parts
            .upserts
            .iter()
            .map(|entry| path_identity_key(&entry.path))
            .collect();
        assert_eq!(
            upserted,
            vec![
                key(&root.join("final")),
                key(&root.join("final").join("a.txt"))
            ]
        );
        assert!(parts
            .removals
            .iter()
            .any(|path| path_eq(Path::new(path), &root.join("tmp"))));
        assert!(!journal.tree.contains(20));
        assert_eq!(
            journal.tree.known_path(11),
            Some(root.join("final").join("a.txt"))
        );
    }

    #[test]
    fn unknown_parents_are_counted_instead_of_failing_replay() {
        let temp = TempDir::new();
        let mut journal = journal_at(&temp.0);
        let record = change(30, BOGUS_ID, "lost.txt", usn_reason::FILE_CREATE, false);
        let delta = apply_all(&mut journal, std::slice::from_ref(&temp.0), &[record]);
        assert_eq!(journal.unresolved.len(), 1);
        assert!(delta.is_empty());
    }

    #[test]
    fn records_outside_the_roots_are_ignored() {
        let temp = TempDir::new();
        let scope = temp.0.join("scope");
        std::fs::create_dir_all(&scope).unwrap();
        std::fs::write(temp.0.join("other.txt"), "x").unwrap();
        std::fs::write(scope.join("in.txt"), "x").unwrap();
        let mut journal = journal_at(&temp.0);
        journal.tree.insert(2, ROOT_ID, "scope", true);
        let roots = vec![scope.clone()];

        let outside = change(40, ROOT_ID, "other.txt", usn_reason::DATA_EXTEND, false);
        assert!(apply_all(&mut journal, &roots, &[outside]).is_empty());

        let inside = change(41, 2, "in.txt", usn_reason::DATA_EXTEND, false);
        let parts = apply_all(&mut journal, &roots, &[inside]).finish();
        assert_eq!(parts.upserts.len(), 1);
        assert!(path_eq(
            Path::new(&parts.upserts[0].path),
            &scope.join("in.txt")
        ));
    }

    #[test]
    fn repeated_records_in_one_buffer_read_metadata_once() {
        let temp = TempDir::new();
        let file = temp.0.join("log.txt");
        std::fs::write(&file, "x").unwrap();
        let mut journal = journal_at(&temp.0);
        let roots = vec![temp.0.clone()];
        let scope = Scope {
            roots: &roots,
            exclusions: &[],
            cancel: &NEVER_CANCELLED,
        };
        let write = change(50, ROOT_ID, "log.txt", usn_reason::DATA_EXTEND, false);
        let mut delta = Delta::default();
        let mut stat_cache = HashSet::new();
        apply_usn_change(&mut journal, &write, &scope, &mut delta, &mut stat_cache);
        // If the second record re-read metadata, it would now see the file gone.
        std::fs::remove_file(&file).unwrap();
        apply_usn_change(&mut journal, &write, &scope, &mut delta, &mut stat_cache);
        let parts = delta.finish();
        assert_eq!(parts.upserts.len(), 1);
        assert!(parts.removals.is_empty());

        // A new buffer reads metadata again.
        let parts = apply_all(&mut journal, &roots, &[write]).finish();
        assert!(parts.upserts.is_empty());
        assert_eq!(parts.removals.len(), 1);
    }
}
