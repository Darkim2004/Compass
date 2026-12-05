//! USN journal replay: translating change records into index deltas.

use super::delta::{rescan_into, Delta};
use super::metadata::entry_from_path;
use super::scope::{identity, path_is_under, Scope};
use super::state::{IndexCell, SharedState, JOURNAL_ISSUE, NON_UNICODE_NOTICE};
use super::volume::{Link, Unplaced, VolumeTree};
use anyhow::{Context, Result};
use compass_core::condition::code;
use compass_core::{
    attribute, Checkpoint, Condition, Entry, FileName, NameVisitor, SearchIndex, VolumeChange,
    VolumeId,
};
use compass_windows::{
    replay_usn_journal, unreadable, usn_reason, FileIdReader, FileStat, UsnChange, UsnCursor,
    UsnJournal,
};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

pub(super) struct VolumeJournal {
    volume: PathBuf,
    cursor: UsnCursor,
    tree: VolumeTree,
    /// IDs whose latest record could not be placed (since the last full
    /// scan). One leaves the set when a later record places or deletes it.
    unresolved: HashSet<u64>,
    /// Directories renamed, since the last full scan, from a path that
    /// could not be worked out: whatever the index held there is stale,
    /// and only a full scan removes it.
    lost_origins: usize,
    /// IDs since the last full scan skipped for non-Unicode names.
    non_unicode: HashSet<u64>,
    /// The name each in-progress rename started from, taken from its
    /// old-name record until the matching new-name record arrives, possibly
    /// in a later buffer or after a restart: it is saved with the position
    /// (issue #96).
    renaming: HashMap<u64, Link>,
    /// The cursor the store holds for this volume, once it holds one.
    saved: Option<UsnCursor>,
}

impl VolumeJournal {
    pub(super) fn new(volume: PathBuf, cursor: UsnCursor, tree: VolumeTree) -> Self {
        Self {
            volume,
            cursor,
            tree,
            unresolved: HashSet::new(),
            lost_origins: 0,
            non_unicode: HashSet::new(),
            renaming: HashMap::new(),
            saved: None,
        }
    }

    /// A journal picked up where an earlier run of the host left it: the
    /// tree, and the position and renames under way of `checkpoint`, are
    /// the ones the store holds.
    pub(super) fn resumed(volume: PathBuf, checkpoint: &Checkpoint, mut tree: VolumeTree) -> Self {
        tree.track_changes();
        let cursor = UsnCursor {
            journal_id: checkpoint.journal_id,
            next_usn: checkpoint.next_usn,
        };
        Self {
            saved: Some(cursor),
            renaming: checkpoint
                .renames
                .iter()
                .map(|(id, from)| (*id, Link::from_saved(from)))
                .collect(),
            ..Self::new(volume, cursor, tree)
        }
    }

    /// This journal, following its volume in `index` instead, a new index
    /// that already holds the volume's records as they are now (see
    /// `VolumeTree::copy_into`). Its position, the renames in progress and
    /// what could not be placed are kept: nothing about the volume changed.
    /// `None` when `keep_going` said to stop.
    pub(super) fn moved_to(
        mut self,
        index: IndexCell,
        keep_going: impl FnMut() -> bool,
    ) -> Option<Self> {
        self.tree = self.tree.copy_into(index, keep_going)?;
        Some(self)
    }

    /// Root of the volume this journal belongs to.
    pub(super) fn volume(&self) -> &Path {
        &self.volume
    }

    /// The volume as the index knows it, by which its files are found.
    pub(super) fn volume_id(&self) -> VolumeId {
        self.tree.volume_id()
    }

    /// Whether `journal` still holds every record from this one's position
    /// on: the same journal, and nothing after the position discarded.
    pub(super) fn continued_by(&self, journal: &UsnJournal) -> bool {
        journal.continues(&self.cursor)
    }

    /// The name the store knows this volume by.
    pub(super) fn volume_key(volume: &Path) -> String {
        identity(volume)
    }

    /// How far the journal has been applied, with the renames under way
    /// there, for the store.
    pub(super) fn checkpoint(&self) -> Checkpoint {
        let mut renames: Vec<(u64, FileName)> = self
            .renaming
            .iter()
            .map(|(id, from)| (*id, from.saved()))
            .collect();
        renames.sort_by_key(|(id, _)| *id);
        Checkpoint {
            volume: Self::volume_key(&self.volume),
            root_id: self.tree.root_id(),
            journal_id: self.cursor.journal_id,
            next_usn: self.cursor.next_usn,
            renames,
        }
    }

    /// Whether the store is behind: records were read, or names changed,
    /// since this volume was last saved.
    pub(super) fn unsaved(&self) -> bool {
        self.saved != Some(self.cursor) || self.tree.has_changes()
    }

    /// What the records read since the last save changed besides entries.
    /// It is handed over once: the caller saves it with those entries, or
    /// failing that saves the whole volume later.
    pub(super) fn take_change(&mut self) -> VolumeChange {
        self.saved = Some(self.cursor);
        VolumeChange {
            checkpoint: self.checkpoint(),
            files: self.tree.take_changes(),
        }
    }

    /// The whole volume was just saved as it is now.
    pub(super) fn saved_whole(&mut self) {
        self.saved = Some(self.cursor);
        self.tree.track_changes();
    }

    /// Every name of every file on the volume; see `VolumeTree::names_in`.
    pub(super) fn names_in(&self, index: &SearchIndex, visit: &mut NameVisitor<'_>) {
        self.tree.names_in(index, visit);
    }

    /// Whether some record since the last full scan could not be placed, so
    /// that the index may be missing a change until the next one.
    pub(super) fn has_unresolved(&self) -> bool {
        !self.unresolved.is_empty() || self.lost_origins > 0
    }
}

/// Read one buffer from `journal`; returns the delta and whether the cursor
/// moved (more records may follow). `denied` holds the identity keys of the
/// folders that could not be read because access was denied
/// (`State::unreadable_paths`): a record about one of them has it read
/// again in full, since a permission change is such a record.
///
/// One volume at a time, so that each volume's delta is committed with its
/// own position: a read that fails leaves this journal as it was (nothing
/// of the buffer is applied) and every other volume's progress saved, and
/// only this volume has to be scanned again.
pub(super) fn replay_journal(
    journal: &mut VolumeJournal,
    scope: &Scope,
    denied: &HashSet<String>,
) -> Result<(Delta, bool)> {
    let before = journal.cursor;
    let changes = replay_usn_journal(&journal.volume, &mut journal.cursor)
        .with_context(|| format!("replay USN journal for {}", journal.volume.display()))?;
    let moved = journal.cursor != before;
    // Opened at most once per buffer, and only when a directory's entries
    // changed.
    let mut reader = None;
    let volume = journal.volume.clone();
    let mut read_by_id = |id: u64| -> std::io::Result<FileStat> {
        reader
            .get_or_insert_with(|| FileIdReader::open(&volume).map_err(std::io::Error::other))
            .as_ref()
            .map_err(|error| std::io::Error::other(error.to_string()))?
            .metadata(id)
    };
    match apply_buffer(journal, &changes, scope, denied, &mut read_by_id) {
        Some(delta) => Ok((delta, moved)),
        None => {
            // Read again from here at the next start; nothing of the buffer
            // may be saved (see `Interrupted`).
            journal.cursor = before;
            Err(anyhow::Error::new(Interrupted))
        }
    }
}

/// A stop arrived while a buffer was applied. A walk the buffer needed (a
/// moved directory's destination, `rescan_into`) may have been cut short,
/// so its delta is incomplete: it must be neither committed nor saved, its
/// records are read again at the next start. The live tree already holds
/// the buffer's changes, so the caller saves nothing more before stopping.
#[derive(Debug)]
pub(super) struct Interrupted;

impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stopped while a journal buffer was applied")
    }
}

impl std::error::Error for Interrupted {}

/// What the records of one buffer have in common.
#[derive(Default)]
struct Buffer {
    /// Files whose metadata was read for this buffer. Every record in one
    /// buffer was written before the buffer was read, so one metadata read
    /// per unmoved file reflects them all.
    stat_cache: HashSet<u64>,
    /// Directories that an entry was added to, removed from, or renamed
    /// into or out of. NTFS changes such a directory's times but journals
    /// only the entry (issue #110), so they are read again after the
    /// buffer (`refresh_parents`).
    parents: BTreeSet<u64>,
    /// Directories whose own records had their metadata read and indexed
    /// for this buffer, which therefore need no second read.
    refreshed: HashSet<u64>,
}

/// Apply one buffer of records: each record, then the directories whose
/// entries they changed. `read_by_id` reads a file's metadata by its ID.
/// `None` when a stop arrived meanwhile (`Interrupted`).
fn apply_buffer(
    journal: &mut VolumeJournal,
    changes: &[UsnChange],
    scope: &Scope,
    denied: &HashSet<String>,
    read_by_id: &mut dyn FnMut(u64) -> std::io::Result<FileStat>,
) -> Option<Delta> {
    let mut delta = Delta::default();
    let mut buffer = Buffer::default();
    for change in changes {
        apply_usn_change(journal, change, scope, &mut delta, &mut buffer, denied);
    }
    if scope.cancelled() {
        return None;
    }
    refresh_parents(journal, &buffer, scope, &mut delta, read_by_id);
    Some(delta)
}

/// Index the current metadata of the directories whose entries the
/// buffer's records changed (`Buffer::parents`), each read by its file ID,
/// so that it is the directory the record named and not whatever has its
/// path now, at the path the tree gives it.
///
/// Only the metadata of a row the index holds is refreshed, never a row
/// added: a directory that cannot be placed, is out of scope, has no row
/// (an earlier buffer removed it, say, while its name stayed in the tree
/// until its rename records come) or is removed by this buffer is left
/// alone, and so is one that is gone, cannot be read or is no longer a
/// directory (a later record or the next scan tells what happened to it).
/// It is never removed and raises no condition. Part of applying the
/// buffer, so not stopped halfway: the delta and the position are
/// committed together.
fn refresh_parents(
    journal: &mut VolumeJournal,
    buffer: &Buffer,
    scope: &Scope,
    delta: &mut Delta,
    read_by_id: &mut dyn FnMut(u64) -> std::io::Result<FileStat>,
) {
    let placed: Vec<(u64, PathBuf)> = buffer
        .parents
        .iter()
        .filter(|id| !buffer.refreshed.contains(id))
        .filter_map(|&id| Some((id, journal.tree.known_path(id)?)))
        .filter(|(_, path)| scope.contains(path) && !ntfs_internal(&journal.volume, path))
        .collect();
    if placed.is_empty() {
        return;
    }
    let pending = journal.tree.with_records(placed);
    // A removed path is stale: whatever is read by ID belongs elsewhere.
    let removed = delta.removed();
    for (id, path) in pending {
        if removed.covers(&path) {
            continue;
        }
        let Ok(stat) = read_by_id(id) else {
            continue;
        };
        if !stat.is_directory() {
            continue;
        }
        // As a scan names it: a volume's root has no name of its own.
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        delta.upsert(Entry {
            path: path.to_string_lossy().into_owned(),
            name,
            size: None,
            created: Some(stat.created),
            modified: Some(stat.modified),
            is_dir: true,
            attributes: stat.attributes,
        });
    }
}

/// Reasons whose record says an entry of the record's parent directory was
/// added, removed or renamed (for an old-name record, of the old parent).
const NAME_CHANGES: u32 = usn_reason::FILE_CREATE
    | usn_reason::FILE_DELETE
    | usn_reason::RENAME_OLD_NAME
    | usn_reason::RENAME_NEW_NAME
    | usn_reason::HARD_LINK_CHANGE;

/// Translate one journal record into tree and index changes, and note the
/// directories whose entries it changed. Records are processed some time
/// after they were written, so the file may already be gone or renamed;
/// that is normal and later records describe it.
fn apply_usn_change(
    journal: &mut VolumeJournal,
    change: &UsnChange,
    scope: &Scope,
    delta: &mut Delta,
    buffer: &mut Buffer,
    denied: &HashSet<String>,
) {
    if change.reason & NAME_CHANGES == 0 {
        apply_record(journal, change, scope, delta, buffer, denied);
        return;
    }
    buffer.parents.insert(change.parent_file_reference_number);
    // A hard link added or removed: the record may carry any of the
    // file's names, so every directory holding one, before and after.
    let hard_link = change.reason & usn_reason::HARD_LINK_CHANGE != 0;
    let id = change.file_reference_number;
    if hard_link {
        buffer
            .parents
            .extend(journal.tree.links(id).iter().map(|link| link.parent));
    }
    apply_record(journal, change, scope, delta, buffer, denied);
    if hard_link {
        buffer
            .parents
            .extend(journal.tree.links(id).iter().map(|link| link.parent));
    }
}

/// Translate one journal record into tree and index changes.
fn apply_record(
    journal: &mut VolumeJournal,
    change: &UsnChange,
    scope: &Scope,
    delta: &mut Delta,
    buffer: &mut Buffer,
    denied: &HashSet<String>,
) {
    let id = change.file_reference_number;
    let reason = change.reason;
    let link = Link::new(
        change.parent_file_reference_number,
        &change.name,
        change.name_is_unicode,
    );
    if reason & usn_reason::RENAME_OLD_NAME != 0 && reason & usn_reason::RENAME_NEW_NAME == 0 {
        // The matching new-name record carries the destination. Remember
        // which name is being renamed; until then the tree keeps the source
        // path, which move handling needs.
        journal.renaming.insert(id, link);
        return;
    }
    if reason & usn_reason::FILE_DELETE != 0 {
        // The file's last name is gone, so every name it had goes with it.
        let mut links = journal.tree.links(id);
        if !links.contains(&link) {
            links.push(link);
        }
        for link in links {
            if let Ok(path) = journal.tree.link_path(&link, &journal.volume) {
                if scope.contains(&path) {
                    delta.remove(&path);
                }
            }
        }
        journal.tree.remove(id);
        buffer.stat_cache.remove(&id);
        // Nothing is left to place: a record that could not be placed
        // earlier described a file that no longer exists.
        journal.unresolved.remove(&id);
        journal.non_unicode.remove(&id);
        journal.renaming.remove(&id);
        return;
    }
    if change.file_attributes & attribute::DIRECTORY != 0 {
        apply_directory_change(journal, change, scope, delta, buffer, denied);
    } else {
        apply_file_change(journal, change, link, scope, delta, &mut buffer.stat_cache);
    }
}

/// A file can have several names (hard links), and a journal record carries
/// only one of them, not necessarily the one that changed. So a name the
/// tree did not know is an *additional* name, never a move: moves always
/// come with rename records. Every known name is then refreshed, because
/// all of a file's names share one set of metadata.
fn apply_file_change(
    journal: &mut VolumeJournal,
    change: &UsnChange,
    link: Link,
    scope: &Scope,
    delta: &mut Delta,
    stat_cache: &mut HashSet<u64>,
) {
    let id = change.file_reference_number;
    let reason = change.reason;
    let names_changed = if reason & usn_reason::RENAME_NEW_NAME != 0 {
        let from = journal.renaming.remove(&id).or_else(|| {
            // The old-name record was not seen (it preceded the cursor). A
            // file with a single known name was renamed from that name.
            let mut links = journal.tree.links(id);
            (links.len() == 1).then(|| links.remove(0))
        });
        if let Some(from) = from.filter(|from| *from != link) {
            // Removed from the index even when the tree never knew this
            // name, which happens for names the enumeration did not report.
            if let Ok(old) = journal.tree.link_path(&from, &journal.volume) {
                if scope.contains(&old) {
                    delta.remove(&old);
                }
            }
            journal.tree.remove_link(id, from.parent, &from.name);
        }
        journal.tree.add_link(id, link.clone());
        true
    } else if reason & usn_reason::HARD_LINK_CHANGE != 0 {
        // A name was added or removed, but the record may carry any of the
        // file's names. Refreshing checks every known name against the
        // disk, which drops the removed one and keeps the rest.
        journal.tree.add_link(id, link.clone());
        true
    } else {
        journal.tree.add_link(id, link.clone())
    };
    if !stat_cache.insert(id) && !names_changed {
        return;
    }
    let prune = reason & usn_reason::HARD_LINK_CHANGE != 0;
    refresh_links(journal, change, &link, prune, scope, delta);
}

/// Upsert every in-scope name of the file in `change`. A name that no longer
/// exists is removed from the index; the record's own name is counted when
/// it cannot be placed. Out-of-scope names are never stat-ed.
///
/// With `prune` (a hard link was added or removed) a missing name is also
/// dropped from the tree, as long as another name remains. Otherwise the
/// tree keeps it: records are read after the fact, so a missing path may
/// only mean that a parent directory was renamed since, and the node must
/// stay mapped until a delete record arrives.
fn refresh_links(
    journal: &mut VolumeJournal,
    change: &UsnChange,
    record: &Link,
    prune: bool,
    scope: &Scope,
    delta: &mut Delta,
) {
    let id = change.file_reference_number;
    let mut record_placed = true;
    for link in journal.tree.links(id) {
        let path = match journal.tree.link_path(&link, &journal.volume) {
            Ok(path) => path,
            Err(unplaced) => {
                if link == *record {
                    record_placed = false;
                    match unplaced {
                        Unplaced::NonUnicode => journal.non_unicode.insert(id),
                        Unplaced::Unknown => journal.unresolved.insert(id),
                    };
                }
                continue;
            }
        };
        if !scope.contains(&path) {
            continue;
        }
        if ntfs_internal(&journal.volume, &path) {
            delta.remove(&path);
            continue;
        }
        match entry_from_path(&path, &link.name, change.file_attributes) {
            Ok(entry) => delta.upsert(entry),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                delta.remove(&path);
                if prune && journal.tree.links(id).len() > 1 {
                    journal.tree.remove_link(id, link.parent, &link.name);
                }
            }
            Err(error) => {
                delta.remove(&path);
                delta.issue(
                    &path,
                    unreadable(
                        format!("metadata unavailable for {}: {error}", path.display()),
                        Some(&path),
                        Some(&error),
                    ),
                );
            }
        }
    }
    if record_placed {
        // Whatever could not be placed before, the file is indexed now.
        journal.unresolved.remove(&id);
        journal.non_unicode.remove(&id);
    }
}

/// `$Extend` is NTFS's own directory, which no directory listing shows, so
/// a scan never indexes anything in it. Replay, which can place what is in
/// it by file ID, must not either, or a resumed index would hold paths a
/// rebuilt one lacks (issue #1): the transaction log written at shutdown,
/// for one. Such a path is removed, never indexed and never reported as
/// unreadable.
///
/// It also covers `$Extend\$Deleted`, where NTFS moves a file deleted while
/// still open until its last handle closes. For every other purpose the
/// file is already gone (it cannot even be opened: the attempt fails with
/// access denied), and its delete record follows.
fn ntfs_internal(volume: &Path, path: &Path) -> bool {
    path_is_under(path, &volume.join("$Extend"))
}

/// Directories have exactly one name, so a changed name is a move.
fn apply_directory_change(
    journal: &mut VolumeJournal,
    change: &UsnChange,
    scope: &Scope,
    delta: &mut Delta,
    buffer: &mut Buffer,
    denied: &HashSet<String>,
) {
    let stat_cache = &mut buffer.stat_cache;
    let id = change.file_reference_number;
    let renamed = change.reason & usn_reason::RENAME_NEW_NAME != 0;
    // Where the directory was. A rename says so itself: its old-name record
    // carries the old parent and name, which locate the old path even when
    // the tree does not know the directory, or knows it below an ancestor
    // it has no path for. Only the old *parent* is ever looked up in the
    // file system. Asking it about the directory itself would return the
    // path the directory has now, after the rename, and the move would go
    // unnoticed.
    let old_name = if renamed {
        journal.renaming.remove(&id)
    } else {
        None
    };
    let mut origin_lost = false;
    let previous = match old_name {
        Some(old) => match journal.tree.link_path(&old, &journal.volume) {
            Ok(path) => Some(path),
            Err(unplaced) => {
                origin_lost = unplaced == Unplaced::Unknown;
                journal.tree.known_path(id)
            }
        },
        None => journal.tree.known_path(id),
    };
    // A renamed directory of unknown origin still has contents that
    // belong at its new path.
    let arrived = renamed && previous.is_none();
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
    journal.unresolved.remove(&id);
    if origin_lost && arrived {
        // Whatever the index holds at the old path cannot be removed.
        journal.lost_origins += 1;
    }
    // Exact comparison, so a case-only rename also re-paths descendants.
    let moved_from = previous.filter(|previous| *previous != path);
    if let Some(previous) = &moved_from {
        stat_cache.remove(&id);
        buffer.refreshed.remove(&id);
        if scope.contains(previous) {
            delta.remove(previous);
        }
    }
    if !scope.contains(&path) {
        // The index moved the directory's records along with it; nothing
        // is indexed where it is now.
        if moved_from.is_some() {
            journal.tree.clear_records(id);
        }
        return;
    }
    if moved_from.is_some() {
        // Its records are indexed again from the disk below; the ones that
        // came along go when that is applied.
        delta.moved(journal.tree.volume_id(), id);
    }
    if ntfs_internal(&journal.volume, &path) {
        delta.remove(&path);
        return;
    }
    let entered = moved_from.is_some() || arrived;
    if !stat_cache.insert(id) && !entered {
        return;
    }
    match entry_from_path(&path, &change.name, change.file_attributes) {
        Ok(entry) => {
            let is_dir = entry.is_dir;
            if is_dir {
                buffer.refreshed.insert(id);
            }
            delta.upsert(entry);
            // Descendants' paths changed (or entered the scope), or the
            // folder could not be read and its permissions may have changed:
            // its own metadata says nothing about what is in it (issue #51).
            if is_dir && (entered || denied.contains(&identity(&path))) {
                rescan_into(&path, scope, delta);
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => delta.remove(&path),
        Err(error) => {
            delta.remove(&path);
            delta.issue(
                &path,
                unreadable(
                    format!("metadata unavailable for {}: {error}", path.display()),
                    Some(&path),
                    Some(&error),
                ),
            );
        }
    }
}

pub(super) fn record_journal_counts<'a>(
    shared: &SharedState,
    journals: impl IntoIterator<Item = &'a VolumeJournal>,
) {
    if let Ok(mut state) = shared.write() {
        for journal in journals {
            let volume = identity(&journal.volume);
            state.set_issue(
                format!("{JOURNAL_ISSUE}{volume}"),
                journal.has_unresolved().then(|| {
                    let count = journal.unresolved.len() + journal.lost_origins;
                    Condition::warning(
                        code::JOURNAL_UNPLACEABLE,
                        format!(
                            "{count} changed entries under {} could not be placed; the next \
                             periodic scan will reconcile them",
                            journal.volume.display()
                        ),
                    )
                    .with_count(u32::try_from(count).unwrap_or(u32::MAX))
                }),
            );
            state.set_issue(
                format!("{NON_UNICODE_NOTICE}{volume}"),
                (!journal.non_unicode.is_empty()).then(|| {
                    let count = journal.non_unicode.len();
                    Condition::info(
                        code::SCAN_NON_UNICODE,
                        format!(
                            "skipped {count} changed entries with non-Unicode names under {}",
                            journal.volume.display()
                        ),
                    )
                    .with_count(u32::try_from(count).unwrap_or(u32::MAX))
                }),
            );
        }
    }
}

#[cfg(test)]
mod tests;
