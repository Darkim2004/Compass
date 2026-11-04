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
    pub(super) volume: PathBuf,
    pub(super) cursor: UsnCursor,
    pub(super) tree: VolumeTree,
    /// IDs since the last full scan whose path could not be resolved.
    pub(super) unresolved: HashSet<u64>,
    /// IDs since the last full scan skipped for non-Unicode names.
    pub(super) non_unicode: HashSet<u64>,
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
pub(super) fn apply_usn_change(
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
    let previous = journal.tree.path_of(id).ok();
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
