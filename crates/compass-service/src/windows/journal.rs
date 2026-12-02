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
mod tests {
    use super::*;
    use crate::windows::scope::path_eq;
    use crate::windows::state::{read_index, write_index};
    use crate::windows::test_support::{rename_with_retry, TempDir};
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
        apply_all_denied(journal, roots, records, &HashSet::new())
    }

    /// `apply_all` with `denied` the folders that could not be read.
    ///
    /// Nothing is read by file ID, since most of these tests make IDs up,
    /// and a made-up ID may well be a real file on the volume (the
    /// `replay_*` helpers read by ID).
    fn apply_all_denied(
        journal: &mut VolumeJournal,
        roots: &[PathBuf],
        records: &[UsnChange],
        denied: &HashSet<String>,
    ) -> Delta {
        let scope = Scope {
            roots,
            exclusions: &[],
            cancel: &NEVER_CANCELLED,
        };
        let mut unread = |_| Err(std::io::ErrorKind::NotFound.into());
        apply_buffer(journal, records, &scope, denied, &mut unread).expect("not stopped")
    }

    /// Apply records as one buffer, reading by file ID on the volume of
    /// `journal` as replay does, with `exclusions`.
    fn replay_excluding(
        journal: &mut VolumeJournal,
        roots: &[PathBuf],
        exclusions: &[PathBuf],
        records: &[UsnChange],
    ) -> Delta {
        let scope = Scope {
            roots,
            exclusions,
            cancel: &NEVER_CANCELLED,
        };
        let reader = FileIdReader::open(&journal.volume).unwrap();
        let mut read_by_id = |id| reader.metadata(id);
        apply_buffer(journal, records, &scope, &HashSet::new(), &mut read_by_id)
            .expect("not stopped")
    }

    fn replay_all(journal: &mut VolumeJournal, roots: &[PathBuf], records: &[UsnChange]) -> Delta {
        replay_excluding(journal, roots, &[], records)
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
    fn a_record_that_could_not_be_placed_is_settled_by_a_later_one() {
        let temp = TempDir::new();
        std::fs::write(temp.0.join("found.txt"), "x").unwrap();
        let mut journal = journal_at(&temp.0);
        let roots = vec![temp.0.clone()];
        // Two files in a directory nothing can place (it was deleted before
        // its records were read, say).
        let lost = |id| file(id, BOGUS_ID, "lost.txt", usn_reason::FILE_CREATE);
        apply_all(&mut journal, &roots, &[lost(60), lost(61)]);
        assert_eq!(journal.unresolved.len(), 2);
        // One is deleted: there is nothing left to place.
        let deleted = file(60, BOGUS_ID, "lost.txt", usn_reason::FILE_DELETE);
        apply_all(&mut journal, &roots, &[deleted]);
        assert_eq!(journal.unresolved.len(), 1);
        // The other turns up somewhere known (a rename without its old
        // name is a move from its one known name) and is indexed there.
        let parts = apply_all(
            &mut journal,
            &roots,
            &[file(61, ROOT_ID, "found.txt", usn_reason::RENAME_NEW_NAME)],
        )
        .finish();
        assert_eq!(upserted(&parts), vec![key(&temp.0.join("found.txt"))]);
        assert!(!journal.has_unresolved());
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

    /// A temporary directory under the path the file system itself gives
    /// for it, which is what resolving a file ID returns (the `TEMP`
    /// variable may hold a short 8.3 spelling).
    fn real_temp() -> (TempDir, PathBuf) {
        let temp = TempDir::new();
        let real = std::fs::canonicalize(&temp.0).unwrap();
        let real = real.to_string_lossy();
        let real = PathBuf::from(real.strip_prefix(r"\\?\").unwrap_or(&real));
        (temp, real)
    }

    fn directory(id: u64, parent: u64, name: &str, reason: u32) -> UsnChange {
        change(id, parent, name, reason, true)
    }

    /// `parent\new\a.txt` on disk: `parent\old` was just renamed. Returns
    /// the root and the real file IDs of `parent` and the renamed
    /// directory.
    fn renamed_directory_fixture() -> (TempDir, PathBuf, u64, u64) {
        use compass_windows::file_reference_number;
        let (temp, root) = real_temp();
        let parent = root.join("parent");
        std::fs::create_dir_all(parent.join("old")).unwrap();
        std::fs::write(parent.join("old").join("a.txt"), "a").unwrap();
        rename_with_retry(parent.join("old"), parent.join("new")).unwrap();
        let parent_id = file_reference_number(&parent).unwrap();
        let moved_id = file_reference_number(&parent.join("new")).unwrap();
        (temp, root, parent_id, moved_id)
    }

    #[test]
    fn a_record_about_a_denied_folder_reads_it_again_in_full() {
        // A permission change on a folder the service could not read: its
        // own metadata settles nothing (issue #51); reading it again does.
        use compass_windows::file_reference_number;
        let (_temp, root) = real_temp();
        let parent = root.join("parent");
        let private = parent.join("private");
        std::fs::create_dir_all(&private).unwrap();
        std::fs::write(private.join("inner.txt"), "a").unwrap();
        let parent_id = file_reference_number(&parent).unwrap();
        let private_id = file_reference_number(&private).unwrap();
        let roots = vec![root.clone()];
        let record = directory(
            private_id,
            parent_id,
            "private",
            usn_reason::SECURITY_CHANGE | usn_reason::CLOSE,
        );

        // Any other folder: its metadata only.
        let mut journal = journal_at(&root);
        let parts = apply_all(&mut journal, &roots, std::slice::from_ref(&record)).finish();
        assert_eq!(upserted(&parts), vec![key(&private)]);
        assert!(parts.rescanned.is_empty());

        // A denied one: read again in full.
        let mut journal = journal_at(&root);
        let denied = HashSet::from([key(&private)]);
        let parts = apply_all_denied(&mut journal, &roots, &[record], &denied).finish();
        assert_eq!(
            upserted(&parts),
            vec![key(&private), key(&private.join("inner.txt"))]
        );
        assert_eq!(
            parts.rescanned,
            vec![private.to_string_lossy().into_owned()]
        );
        assert!(parts.path_issues.is_empty(), "{:?}", parts.path_issues);
    }

    #[test]
    fn a_directory_renamed_below_a_parent_the_tree_cannot_place_is_moved() {
        // The tree knows the directory, but not its parent: the parent's
        // path comes from the file system (an anchor). The directory's old
        // path must come from the rename's old-name record, because the
        // file system only knows where the directory is now.
        let (_temp, root, parent_id, moved_id) = renamed_directory_fixture();
        let mut journal = journal_at(&root);
        journal.tree.insert(moved_id, parent_id, "old", true);
        assert_eq!(journal.tree.known_path(moved_id), None);
        let roots = vec![root.clone()];
        let parts = apply_all(
            &mut journal,
            &roots,
            &[
                directory(moved_id, parent_id, "old", usn_reason::RENAME_OLD_NAME),
                directory(moved_id, parent_id, "new", usn_reason::RENAME_NEW_NAME),
                directory(
                    moved_id,
                    parent_id,
                    "new",
                    usn_reason::RENAME_NEW_NAME | usn_reason::CLOSE,
                ),
            ],
        )
        .finish();
        let parent = root.join("parent");
        assert_eq!(removed(&parts), vec![key(&parent.join("old"))]);
        assert_eq!(
            upserted(&parts),
            vec![
                key(&parent.join("new")),
                key(&parent.join("new").join("a.txt"))
            ]
        );
        assert!(journal.unresolved.is_empty());
        assert!(journal.renaming.is_empty());
        assert_eq!(
            journal.tree.known_path(moved_id).map(|path| key(&path)),
            Some(key(&parent.join("new")))
        );
    }

    /// A batch that ends between the two records of a rename hands the
    /// rename over with its position, and one that ends it hands over none
    /// (issue #96).
    #[test]
    fn a_rename_under_way_goes_with_the_position() {
        let (_temp, root, parent_id, moved_id) = renamed_directory_fixture();
        let roots = vec![root.clone()];
        let mut journal = journal_at(&root);
        journal.tree.insert(moved_id, parent_id, "old", true);
        let old = directory(moved_id, parent_id, "old", usn_reason::RENAME_OLD_NAME);
        let new = directory(moved_id, parent_id, "new", usn_reason::RENAME_NEW_NAME);
        apply_all(&mut journal, &roots, &[old]);
        assert_eq!(
            journal.take_change().checkpoint.renames,
            vec![(
                moved_id,
                FileName {
                    parent: parent_id,
                    name: "old".into(),
                    unicode: true
                }
            )]
        );
        apply_all(&mut journal, &roots, &[new]);
        assert!(journal.take_change().checkpoint.renames.is_empty());
    }

    /// A stop between the two records of a rename (issue #96): the old name
    /// is saved with the position, so the new-name record read after the
    /// restart renames exactly that name, though the tree never knew it.
    /// Without it, the file's one known name would have been taken for the
    /// one renamed, and removed though it still exists.
    #[test]
    fn a_rename_split_by_a_restart_renames_the_name_its_old_name_record_gave() {
        use crate::windows::persistence::{Notes, Persistence};
        use compass_core::Store;

        // The tree knows only `one\a.txt`; `two\b.txt`, a second name the
        // scan did not report, is renamed to `two\c.txt`.
        let (temp, mut journal) = linked_fixture();
        let a = temp.0.join("one").join("a.txt");
        let b = temp.0.join("two").join("b.txt");
        let c = temp.0.join("two").join("c.txt");
        std::fs::hard_link(&a, &c).unwrap();
        let roots = vec![temp.0.clone()];
        let units = unit_notes(&journal, true);
        let notes = Notes {
            units: &units,
            full_scan_unix: Some(42),
            recovery: &[],
        };
        let mut persistence = Persistence::new(Store::in_memory().unwrap());

        // The buffer read before the stop ends with the old-name record.
        let delta = apply_all(
            &mut journal,
            &roots,
            &[file(FILE, TWO, "b.txt", usn_reason::RENAME_OLD_NAME)],
        );
        assert!(delta.is_empty());
        journal.cursor = UsnCursor {
            journal_id: 9,
            next_usn: 2_000,
        };
        let index = journal.tree.index_cell();
        persistence
            .replace_all(
                &read_index(&index),
                std::slice::from_mut(&mut journal),
                &notes,
            )
            .unwrap();

        // The next start resumes from what the store holds.
        let checkpoint = persistence.saved().unwrap().checkpoints[0].clone();
        assert_eq!(
            checkpoint.renames,
            vec![(
                FILE,
                FileName {
                    parent: TWO,
                    name: "b.txt".into(),
                    unicode: true
                }
            )]
        );
        let tree = saved_tree(&mut persistence, &journal);
        let mut resumed = VolumeJournal::resumed(journal.volume.clone(), &checkpoint, tree);
        assert_eq!(resumed.checkpoint(), checkpoint);
        let parts = apply_all(
            &mut resumed,
            &roots,
            &[file(FILE, TWO, "c.txt", usn_reason::RENAME_NEW_NAME)],
        )
        .finish();
        assert_eq!(removed(&parts), vec![key(&b)]);
        assert_eq!(upserted(&parts), vec![key(&a), key(&c)]);
        assert!(resumed.renaming.is_empty());
    }

    #[test]
    fn a_renamed_directory_the_tree_never_knew_is_moved_by_its_rename_records() {
        // Created and renamed before the enumeration reached it, say.
        let (_temp, root, parent_id, moved_id) = renamed_directory_fixture();
        let mut journal = journal_at(&root);
        let roots = vec![root.clone()];
        let parts = apply_all(
            &mut journal,
            &roots,
            &[
                directory(moved_id, parent_id, "old", usn_reason::RENAME_OLD_NAME),
                directory(moved_id, parent_id, "new", usn_reason::RENAME_NEW_NAME),
            ],
        )
        .finish();
        let parent = root.join("parent");
        assert_eq!(removed(&parts), vec![key(&parent.join("old"))]);
        assert_eq!(
            upserted(&parts),
            vec![
                key(&parent.join("new")),
                key(&parent.join("new").join("a.txt"))
            ]
        );
    }

    #[test]
    fn a_renamed_directory_of_unknown_origin_still_has_its_contents_indexed() {
        // Only the new-name record is seen (the old-name record preceded
        // the cursor) and the tree does not know the directory, so there
        // is no old path to remove. Its contents are indexed where it is
        // now, once: the close record that follows repeats the new name.
        let (_temp, root, parent_id, moved_id) = renamed_directory_fixture();
        let mut journal = journal_at(&root);
        let roots = vec![root.clone()];
        let parent = root.join("parent");
        let scope = Scope {
            roots: &roots,
            exclusions: &[],
            cancel: &NEVER_CANCELLED,
        };
        let mut delta = Delta::default();
        let mut buffer = Buffer::default();
        let new_name = directory(moved_id, parent_id, "new", usn_reason::RENAME_NEW_NAME);
        apply_usn_change(
            &mut journal,
            &new_name,
            &scope,
            &mut delta,
            &mut buffer,
            &HashSet::new(),
        );
        let parts = delta.finish();
        assert!(parts.removals.is_empty(), "{:?}", parts.removals);
        assert_eq!(
            upserted(&parts),
            vec![
                key(&parent.join("new")),
                key(&parent.join("new").join("a.txt"))
            ]
        );
        assert!(journal.unresolved.is_empty());

        // The close record finds the directory where the tree has it now.
        std::fs::remove_file(parent.join("new").join("a.txt")).unwrap();
        let mut delta = Delta::default();
        let closed = directory(
            moved_id,
            parent_id,
            "new",
            usn_reason::RENAME_NEW_NAME | usn_reason::CLOSE,
        );
        apply_usn_change(
            &mut journal,
            &closed,
            &scope,
            &mut delta,
            &mut buffer,
            &HashSet::new(),
        );
        assert!(delta.is_empty(), "the directory was walked a second time");
    }

    #[test]
    fn a_rename_from_a_parent_nothing_can_place_is_counted_as_unresolved() {
        let (_temp, root, parent_id, moved_id) = renamed_directory_fixture();
        let mut journal = journal_at(&root);
        let roots = vec![root.clone()];
        let parts = apply_all(
            &mut journal,
            &roots,
            &[
                directory(moved_id, BOGUS_ID, "old", usn_reason::RENAME_OLD_NAME),
                directory(moved_id, parent_id, "new", usn_reason::RENAME_NEW_NAME),
            ],
        )
        .finish();
        // The destination is indexed; the origin is left for a full scan.
        assert!(parts.removals.is_empty(), "{:?}", parts.removals);
        assert_eq!(upserted(&parts).len(), 2);
        assert!(journal.has_unresolved());
        // Later records for the directory do not settle it: the stale
        // entries are at the old path, wherever that was.
        std::fs::remove_dir_all(root.join("parent").join("new")).unwrap();
        let deleted = directory(moved_id, parent_id, "new", usn_reason::FILE_DELETE);
        apply_all(&mut journal, &roots, &[deleted]);
        assert!(journal.has_unresolved());
    }

    #[test]
    fn files_awaiting_deletion_are_dropped_without_a_warning() {
        let temp = TempDir::new();
        let holding = temp.0.join("$Extend").join("$Deleted");
        std::fs::create_dir_all(&holding).unwrap();
        std::fs::create_dir_all(temp.0.join("docs")).unwrap();
        // A file deleted while open is renamed into the holding directory;
        // there it cannot be opened, which used to raise a warning that
        // stayed until the file was finally gone.
        std::fs::write(holding.join("00030000000012AB"), "x").unwrap();
        let mut journal = journal_at(&temp.0);
        journal.tree.insert(2, ROOT_ID, "docs", true);
        journal.tree.insert(3, ROOT_ID, "$Extend", true);
        journal.tree.insert(4, 3, "$Deleted", true);
        journal
            .tree
            .add_link(FILE, Link::new(2, "report.txt", true));
        let roots = vec![temp.0.clone()];
        let parts = apply_all(
            &mut journal,
            &roots,
            &[
                file(FILE, 2, "report.txt", usn_reason::RENAME_OLD_NAME),
                file(FILE, 4, "00030000000012AB", usn_reason::RENAME_NEW_NAME),
                file(FILE, 4, "00030000000012AB", usn_reason::BASIC_INFO_CHANGE),
            ],
        )
        .finish();
        assert!(parts.upserts.is_empty(), "{:?}", parts.upserts);
        assert!(parts.path_issues.is_empty(), "{:?}", parts.path_issues);
        assert!(removed(&parts).contains(&key(&temp.0.join("docs").join("report.txt"))));
    }

    #[test]
    fn ntfs_files_under_extend_are_removed_and_never_indexed() {
        // NTFS writes its transaction log at shutdown. No scan lists it, but
        // replay can place it, and it was the one path a resumed index had
        // that a rebuilt one lacked (issue #1). Unlike the real file, this
        // one can be read, so only the path keeps it out.
        let temp = TempDir::new();
        let txf = temp.0.join("$Extend").join("$RmMetadata").join("$TxfLog");
        std::fs::create_dir_all(&txf).unwrap();
        std::fs::write(txf.join("$TxfLog.blf"), "log").unwrap();
        let mut journal = journal_at(&temp.0);
        journal.tree.insert(3, ROOT_ID, "$Extend", true);
        journal.tree.insert(5, 3, "$RmMetadata", true);
        journal.tree.insert(6, 5, "$TxfLog", true);
        let roots = vec![temp.0.clone()];
        let parts = apply_all(
            &mut journal,
            &roots,
            &[
                file(FILE, 6, "$TxfLog.blf", usn_reason::DATA_EXTEND),
                directory(5, 3, "$RmMetadata", usn_reason::BASIC_INFO_CHANGE),
            ],
        )
        .finish();
        assert!(parts.upserts.is_empty(), "{:?}", parts.upserts);
        assert!(parts.path_issues.is_empty(), "{:?}", parts.path_issues);
        // An entry an older version indexed there goes.
        let removals = removed(&parts);
        assert!(
            removals.contains(&key(&txf.join("$TxfLog.blf"))),
            "{removals:?}"
        );
        assert!(removals.contains(&key(&temp.0.join("$Extend").join("$RmMetadata"))));
    }

    #[test]
    fn only_the_volume_roots_extend_directory_is_ntfs_internal() {
        let volume = Path::new("C:\\");
        for internal in [
            "C:\\$Extend",
            "c:\\$EXTEND\\$deleted\\0003",
            "C:\\$Extend\\$RmMetadata\\$TxfLog\\$TxfLog.blf",
            "C:\\$Extend\\$Deleted-not",
        ] {
            assert!(ntfs_internal(volume, Path::new(internal)), "{internal}");
        }
        for ordinary in [
            "C:\\Users\\$Extend\\$Deleted\\0003",
            "C:\\$Extend-not\\file",
            "C:\\Extend\\file",
        ] {
            assert!(!ntfs_internal(volume, Path::new(ordinary)), "{ordinary}");
        }
    }

    const ONE: u64 = 2;
    const TWO: u64 = 3;
    const FILE: u64 = 30;

    /// `one\a.txt` on disk and in the tree, plus an empty `two`.
    fn linked_fixture() -> (TempDir, VolumeJournal) {
        let temp = TempDir::new();
        std::fs::create_dir_all(temp.0.join("one")).unwrap();
        std::fs::create_dir_all(temp.0.join("two")).unwrap();
        std::fs::write(temp.0.join("one").join("a.txt"), "a").unwrap();
        let mut journal = journal_at(&temp.0);
        journal.tree.insert(ONE, ROOT_ID, "one", true);
        journal.tree.insert(TWO, ROOT_ID, "two", true);
        journal.tree.add_link(FILE, Link::new(ONE, "a.txt", true));
        (temp, journal)
    }

    fn upserted(parts: &crate::windows::delta::DeltaParts) -> Vec<String> {
        let mut keys: Vec<String> = parts
            .upserts
            .iter()
            .map(|entry| path_identity_key(&entry.path))
            .collect();
        keys.sort();
        keys
    }

    fn removed(parts: &crate::windows::delta::DeltaParts) -> Vec<String> {
        let mut keys: Vec<String> = parts
            .removals
            .iter()
            .map(|path| path_identity_key(path))
            .collect();
        keys.sort();
        keys
    }

    fn file(id: u64, parent: u64, name: &str, reason: u32) -> UsnChange {
        change(id, parent, name, reason, false)
    }

    fn saved_tree(
        persistence: &mut crate::windows::persistence::Persistence,
        journal: &VolumeJournal,
    ) -> VolumeTree {
        let saved = persistence.saved().expect("saved state");
        assert_eq!(saved.checkpoints, vec![journal.checkpoint()]);
        let index = crate::windows::state::new_index_cell(SearchIndex::default());
        persistence
            .load_tree(&saved.checkpoints[0], index, journal.volume.clone(), || {
                true
            })
            .unwrap()
            .expect("not interrupted")
    }

    #[test]
    fn a_volume_is_saved_and_restored_with_its_names_and_position() {
        use crate::windows::persistence::{Notes, Persistence};
        use compass_core::Store;

        let (temp, mut journal) = linked_fixture();
        journal.tree.add_link(FILE, Link::new(TWO, "b.txt", true));
        journal
            .tree
            .add_link(40, Link::new(ONE, "\u{FFFD}.bin", false));
        journal.cursor = UsnCursor {
            journal_id: 9,
            next_usn: 1_234,
        };
        assert!(journal.unsaved());
        let mut persistence = Persistence::new(Store::in_memory().unwrap());
        let key = VolumeJournal::volume_key(journal.volume());
        let units = unit_notes(&journal, true);
        let notes = Notes {
            units: &units,
            full_scan_unix: Some(42),
            recovery: &[],
        };
        // The index the journal's volume is known in.
        let index = journal.tree.index_cell();
        write_index(&index).insert(crate::test_support::entry("C:\\one\\a.txt"));
        persistence
            .replace_all(
                &read_index(&index),
                std::slice::from_mut(&mut journal),
                &notes,
            )
            .unwrap();
        assert!(!journal.unsaved());

        let saved = persistence.saved().unwrap();
        assert_eq!(saved.units, units);
        assert_eq!(saved.full_scan_unix, Some(42));
        assert_eq!(saved.checkpoints[0].volume, key);
        assert_eq!(saved.checkpoints[0].next_usn, 1_234);
        assert_eq!(saved.checkpoints[0].root_id, ROOT_ID);
        let restored = saved_tree(&mut persistence, &journal);
        for id in [ONE, TWO, FILE, 40] {
            assert_eq!(restored.links(id), journal.tree.links(id), "names of {id}");
        }
        assert_eq!(
            restored.known_path(FILE),
            Some(temp.0.join("one").join("a.txt"))
        );
        assert_eq!(restored.links(FILE).len(), 2);

        // A scan that left something out on the volume: not to be resumed.
        let incomplete = unit_notes(&journal, false);
        persistence
            .replace_all(
                &read_index(&index),
                std::slice::from_mut(&mut journal),
                &Notes {
                    units: &incomplete,
                    ..notes
                },
            )
            .unwrap();
        assert!(!persistence.saved().unwrap().units[&key].resumable);
        // Saved without its journal, the volume has no position to resume
        // from.
        persistence
            .replace_all(&read_index(&index), &mut [], &notes)
            .unwrap();
        assert!(persistence.saved().unwrap().checkpoints.is_empty());
    }

    /// The notes of `journal`'s volume as the one unit, resumable or not.
    fn unit_notes(
        journal: &VolumeJournal,
        resumable: bool,
    ) -> crate::windows::persistence::UnitNotes {
        let note = crate::windows::persistence::UnitNote {
            scope: "everything".into(),
            resumable,
            volume: None,
        };
        std::collections::BTreeMap::from([(VolumeJournal::volume_key(journal.volume()), note)])
    }

    #[test]
    fn each_batch_is_saved_with_the_names_it_changed_and_the_position_it_reached() {
        use crate::windows::persistence::{commit_delta, Notes, Persistence};
        use crate::windows::state::{State, UnitScan};
        use crate::windows::units::Unit;
        use compass_core::Store;
        use std::sync::{Arc, RwLock};

        let (temp, mut journal) = linked_fixture();
        let a = temp.0.join("one").join("a.txt");
        let b = temp.0.join("two").join("b.txt");
        let roots = vec![temp.0.clone()];
        let key = VolumeJournal::volume_key(journal.volume());
        let units = vec![Unit {
            key: key.clone(),
            volume: journal.volume().to_path_buf(),
            roots: roots.clone(),
        }];
        let shared = Arc::new(RwLock::new(State::new(Vec::new())));
        {
            let mut state = shared.write().unwrap();
            state.set_units(units.clone());
            state.finish_full_scan(crate::windows::state::FullScan {
                // As after a scan: the state serves the index the journal
                // follows its volume in.
                index: journal.tree.index_cell(),
                scanned: vec![(
                    key.clone(),
                    UnitScan {
                        complete: true,
                        conditions: Vec::new(),
                    },
                )],
                whole: true,
                unreadable: Vec::new(),
                rescan_reason: None,
                awaiting: Vec::new(),
            });
        }
        let mut persistence = Persistence::new(Store::in_memory().unwrap());
        let saved_units = unit_notes(&journal, true);
        let notes = Notes {
            units: &saved_units,
            full_scan_unix: Some(42),
            recovery: &[],
        };
        let index = journal.tree.index_cell();
        persistence
            .replace_all(
                &read_index(&index),
                std::slice::from_mut(&mut journal),
                &notes,
            )
            .unwrap();
        let resumable =
            |persistence: &mut Persistence| persistence.saved().unwrap().units[&key].resumable;

        // A batch that adds a hard link: the entries, the file's names and
        // the position are saved together.
        std::fs::hard_link(&a, &b).unwrap();
        let record = file(FILE, TWO, "b.txt", usn_reason::HARD_LINK_CHANGE);
        let delta = apply_all(&mut journal, &roots, &[record]);
        journal.cursor.next_usn = 2_000;
        assert!(journal.unsaved());
        commit_delta(
            &shared,
            &mut persistence,
            delta,
            std::slice::from_mut(&mut journal),
            &units,
        );
        assert!(!journal.unsaved());
        assert_eq!(shared.read().unwrap().status().indexed_entries, 2);
        assert!(resumable(&mut persistence));
        assert_eq!(persistence.saved().unwrap().checkpoints[0].next_usn, 2_000);
        assert_eq!(saved_tree(&mut persistence, &journal).links(FILE).len(), 2);

        // Nothing read, nothing changed: nothing to save.
        commit_delta(
            &shared,
            &mut persistence,
            Delta::default(),
            std::slice::from_mut(&mut journal),
            &units,
        );
        assert_eq!(persistence.saved().unwrap().checkpoints[0].next_usn, 2_000);

        // A batch that changes no entry still moves the position and the
        // names: here the file's last name goes while its paths are
        // already gone from the index.
        std::fs::remove_file(&a).unwrap();
        std::fs::remove_file(&b).unwrap();
        let delta = apply_all(
            &mut journal,
            &roots,
            &[file(FILE, ONE, "a.txt", usn_reason::FILE_DELETE)],
        );
        journal.cursor.next_usn = 3_000;
        commit_delta(
            &shared,
            &mut persistence,
            delta,
            std::slice::from_mut(&mut journal),
            &units,
        );
        assert_eq!(shared.read().unwrap().status().indexed_entries, 0);
        assert!(saved_tree(&mut persistence, &journal)
            .links(FILE)
            .is_empty());
        assert!(resumable(&mut persistence));

        // A record that cannot be placed leaves the index possibly missing
        // a change: the volume's saved state is no longer one to resume
        // from.
        let lost = file(60, BOGUS_ID, "lost.txt", usn_reason::FILE_CREATE);
        let delta = apply_all(&mut journal, &roots, &[lost]);
        assert!(delta.is_empty() && journal.has_unresolved());
        journal.cursor.next_usn = 4_000;
        commit_delta(
            &shared,
            &mut persistence,
            delta,
            std::slice::from_mut(&mut journal),
            &units,
        );
        assert!(!resumable(&mut persistence));
        assert_eq!(persistence.saved().unwrap().checkpoints[0].next_usn, 4_000);
        assert_eq!(saved_tree(&mut persistence, &journal).links(60).len(), 1);

        // Changes from no journal leave the mark alone.
        let mut watched = Delta::default();
        watched.upsert(crate::test_support::entry(
            &temp.0.join("w.txt").to_string_lossy(),
        ));
        commit_delta(&shared, &mut persistence, watched, &mut [], &units);
        assert!(!resumable(&mut persistence));

        // That file is deleted: nothing is outstanding on the volume any
        // more, and it may be resumed again.
        let deleted = file(60, BOGUS_ID, "lost.txt", usn_reason::FILE_DELETE);
        let delta = apply_all(&mut journal, &roots, &[deleted]);
        journal.cursor.next_usn = 5_000;
        commit_delta(
            &shared,
            &mut persistence,
            delta,
            std::slice::from_mut(&mut journal),
            &units,
        );
        assert!(resumable(&mut persistence));
        assert_eq!(persistence.saved().unwrap().checkpoints[0].next_usn, 5_000);
    }

    #[test]
    fn adding_a_hard_link_keeps_the_existing_name() {
        let (temp, mut journal) = linked_fixture();
        let a = temp.0.join("one").join("a.txt");
        let b = temp.0.join("two").join("b.txt");
        std::fs::hard_link(&a, &b).unwrap();
        let roots = vec![temp.0.clone()];
        let record = file(FILE, TWO, "b.txt", usn_reason::HARD_LINK_CHANGE);
        let parts = apply_all(&mut journal, &roots, &[record]).finish();
        assert!(parts.removals.is_empty(), "{:?}", parts.removals);
        assert_eq!(upserted(&parts), vec![key(&a), key(&b)]);
        assert_eq!(journal.tree.links(FILE).len(), 2);
    }

    #[test]
    fn a_record_naming_an_unknown_link_adds_it_instead_of_moving() {
        // The enumeration reported only `one\a.txt`; a later write is
        // journaled under the file's other name.
        let (temp, mut journal) = linked_fixture();
        let a = temp.0.join("one").join("a.txt");
        let b = temp.0.join("two").join("b.txt");
        std::fs::hard_link(&a, &b).unwrap();
        let roots = vec![temp.0.clone()];
        let record = file(FILE, TWO, "b.txt", usn_reason::DATA_EXTEND);
        let parts = apply_all(&mut journal, &roots, &[record]).finish();
        assert!(parts.removals.is_empty(), "{:?}", parts.removals);
        assert_eq!(upserted(&parts), vec![key(&a), key(&b)]);
    }

    #[test]
    fn a_write_refreshes_the_metadata_of_every_name() {
        let (temp, mut journal) = linked_fixture();
        let a = temp.0.join("one").join("a.txt");
        let b = temp.0.join("two").join("b.txt");
        std::fs::hard_link(&a, &b).unwrap();
        journal.tree.add_link(FILE, Link::new(TWO, "b.txt", true));
        std::fs::write(&a, "now eleven!").unwrap();
        let roots = vec![temp.0.clone()];
        let record = file(FILE, ONE, "a.txt", usn_reason::DATA_EXTEND);
        let parts = apply_all(&mut journal, &roots, &[record]).finish();
        assert_eq!(parts.upserts.len(), 2);
        assert!(parts.upserts.iter().all(|entry| entry.size == Some(11)));
    }

    #[test]
    fn removing_a_link_is_detected_even_when_the_record_names_another() {
        // NTFS may journal the removal under any of the file's names.
        let (temp, mut journal) = linked_fixture();
        let a = temp.0.join("one").join("a.txt");
        let b = temp.0.join("two").join("b.txt");
        std::fs::hard_link(&a, &b).unwrap();
        journal.tree.add_link(FILE, Link::new(TWO, "b.txt", true));
        std::fs::remove_file(&b).unwrap();
        let roots = vec![temp.0.clone()];
        let record = file(FILE, ONE, "a.txt", usn_reason::HARD_LINK_CHANGE);
        let parts = apply_all(&mut journal, &roots, &[record]).finish();
        assert_eq!(removed(&parts), vec![key(&b)]);
        assert_eq!(upserted(&parts), vec![key(&a)]);
        assert_eq!(
            journal.tree.links(FILE),
            vec![Link::new(ONE, "a.txt", true)]
        );
    }

    #[test]
    fn renaming_one_link_leaves_the_others() {
        let (temp, mut journal) = linked_fixture();
        let a = temp.0.join("one").join("a.txt");
        let b = temp.0.join("two").join("b.txt");
        let c = temp.0.join("two").join("c.txt");
        std::fs::hard_link(&a, &b).unwrap();
        journal.tree.add_link(FILE, Link::new(TWO, "b.txt", true));
        std::fs::rename(&b, &c).unwrap();
        let roots = vec![temp.0.clone()];
        let parts = apply_all(
            &mut journal,
            &roots,
            &[
                file(FILE, TWO, "b.txt", usn_reason::RENAME_OLD_NAME),
                file(FILE, TWO, "c.txt", usn_reason::RENAME_NEW_NAME),
            ],
        )
        .finish();
        assert_eq!(removed(&parts), vec![key(&b)]);
        assert_eq!(upserted(&parts), vec![key(&a), key(&c)]);
    }

    #[test]
    fn renaming_a_link_the_tree_never_knew_removes_its_old_name() {
        // The index holds `two\b.txt` from the metadata walk, but the tree
        // only knows `one\a.txt`.
        let (temp, mut journal) = linked_fixture();
        let a = temp.0.join("one").join("a.txt");
        let b = temp.0.join("two").join("b.txt");
        let c = temp.0.join("two").join("c.txt");
        std::fs::hard_link(&a, &c).unwrap();
        let roots = vec![temp.0.clone()];
        let parts = apply_all(
            &mut journal,
            &roots,
            &[
                file(FILE, TWO, "b.txt", usn_reason::RENAME_OLD_NAME),
                file(FILE, TWO, "c.txt", usn_reason::RENAME_NEW_NAME),
            ],
        )
        .finish();
        assert_eq!(removed(&parts), vec![key(&b)]);
        assert_eq!(upserted(&parts), vec![key(&a), key(&c)]);
    }

    #[test]
    fn a_single_name_file_is_still_moved_by_a_rename() {
        let (temp, mut journal) = linked_fixture();
        let a = temp.0.join("one").join("a.txt");
        let moved = temp.0.join("two").join("moved.txt");
        std::fs::rename(&a, &moved).unwrap();
        let roots = vec![temp.0.clone()];
        // Also without the old-name record (it preceded the cursor).
        let parts = apply_all(
            &mut journal,
            &roots,
            &[file(FILE, TWO, "moved.txt", usn_reason::RENAME_NEW_NAME)],
        )
        .finish();
        assert_eq!(removed(&parts), vec![key(&a)]);
        assert_eq!(upserted(&parts), vec![key(&moved)]);
        assert_eq!(journal.tree.links(FILE).len(), 1);
    }

    #[test]
    fn deleting_the_last_name_removes_every_name() {
        let (temp, mut journal) = linked_fixture();
        let a = temp.0.join("one").join("a.txt");
        let b = temp.0.join("two").join("b.txt");
        journal.tree.add_link(FILE, Link::new(TWO, "b.txt", true));
        std::fs::remove_file(&a).unwrap();
        let roots = vec![temp.0.clone()];
        let record = file(FILE, ONE, "a.txt", usn_reason::FILE_DELETE);
        let parts = apply_all(&mut journal, &roots, &[record]).finish();
        assert_eq!(removed(&parts), vec![key(&a), key(&b)]);
        assert!(journal.tree.links(FILE).is_empty());
    }

    /// Replays the real journal through the hard-link sequence that broke
    /// live updates, checking the index against the disk after every step.
    #[test]
    #[ignore = "requires an administrator and a local NTFS temporary directory"]
    fn live_hard_links_survive_journal_replay() {
        use compass_core::SearchIndex;
        use compass_windows::{file_reference_number, query_usn_cursor, volume_root};

        let temp = TempDir::new();
        let volume = volume_root(&temp.0).unwrap();
        let root_id = file_reference_number(&volume).unwrap();
        let cursor = query_usn_cursor(&volume).unwrap();
        let mut journal = VolumeJournal::new(
            volume.clone(),
            cursor,
            VolumeTree::new(volume.clone(), root_id),
        );
        let roots = vec![temp.0.clone()];
        let scope = Scope {
            roots: &roots,
            exclusions: &[],
            cancel: &NEVER_CANCELLED,
        };
        let mut index = SearchIndex::new(Vec::new());
        let one = temp.0.join("one");
        let two = temp.0.join("two");

        // Drain the journal up to now, then compare indexed files with disk.
        let mut check = |step: &str, index: &mut SearchIndex| {
            let target = query_usn_cursor(&volume).unwrap().next_usn;
            for _ in 0..4096 {
                let (delta, _) = replay_journal(&mut journal, &scope, &HashSet::new()).unwrap();
                let parts = delta.finish();
                index.apply_changes(parts.upserts, &parts.removals);
                if journal.cursor.next_usn >= target {
                    break;
                }
            }
            let describe = |path: &Path, size: Option<u64>| {
                let relative = path.strip_prefix(&temp.0).unwrap().display().to_string();
                format!("{relative} ({size:?} bytes)")
            };
            let mut indexed: Vec<String> = index
                .active_entries()
                .filter(|entry| !entry.is_dir)
                .map(|entry| describe(Path::new(&entry.path), entry.size))
                .collect();
            let mut on_disk: Vec<String> = [&one, &two]
                .iter()
                .flat_map(|dir| std::fs::read_dir(dir).unwrap())
                .map(|entry| {
                    let entry = entry.unwrap();
                    describe(&entry.path(), Some(entry.metadata().unwrap().len()))
                })
                .collect();
            indexed.sort();
            on_disk.sort();
            assert_eq!(indexed, on_disk, "after: {step}");
        };

        std::fs::create_dir(&one).unwrap();
        std::fs::create_dir(&two).unwrap();
        let a = one.join("a.txt");
        std::fs::write(&a, "a").unwrap();
        check("create one\\a.txt", &mut index);
        std::fs::hard_link(&a, two.join("b.txt")).unwrap();
        check("add hard link two\\b.txt", &mut index);
        let append = |path: &Path| {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            file.write_all(b"more").unwrap();
        };
        append(&a);
        check("append through one\\a.txt", &mut index);
        append(&two.join("b.txt"));
        check("append through two\\b.txt", &mut index);
        std::fs::rename(two.join("b.txt"), two.join("c.txt")).unwrap();
        check("rename two\\b.txt to c.txt", &mut index);
        std::fs::hard_link(&a, one.join("d.txt")).unwrap();
        check("add a third name one\\d.txt", &mut index);
        std::fs::remove_file(two.join("c.txt")).unwrap();
        check("remove link two\\c.txt", &mut index);
        std::fs::remove_file(&a).unwrap();
        check("remove link one\\a.txt", &mut index);
        std::fs::remove_file(one.join("d.txt")).unwrap();
        check("delete the last name one\\d.txt", &mut index);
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
        let mut buffer = Buffer::default();
        apply_usn_change(
            &mut journal,
            &write,
            &scope,
            &mut delta,
            &mut buffer,
            &HashSet::new(),
        );
        // If the second record re-read metadata, it would now see the file gone.
        std::fs::remove_file(&file).unwrap();
        apply_usn_change(
            &mut journal,
            &write,
            &scope,
            &mut delta,
            &mut buffer,
            &HashSet::new(),
        );
        let parts = delta.finish();
        assert_eq!(parts.upserts.len(), 1);
        assert!(parts.removals.is_empty());

        // A new buffer reads metadata again.
        let parts = apply_all(&mut journal, &roots, &[write]).finish();
        assert!(parts.upserts.is_empty());
        assert_eq!(parts.removals.len(), 1);
    }

    #[test]
    fn the_records_of_a_moved_directory_follow_it_and_are_indexed_afresh() {
        use crate::test_support::entry;
        use crate::windows::state::{FullScan, State};
        use std::sync::{Arc, RwLock};

        const IN: u64 = 10;
        const OUT: u64 = 11;
        const DIR: u64 = 20;
        const A: u64 = 21;
        const STALE: u64 = 22;
        // Only `in` is indexed. `in\old`, already renamed to `in\new` on
        // disk, holds `a.txt`; the index also has a record there for a
        // file that is gone, which must not survive the move.
        let (_temp, root) = real_temp();
        let (inside, outside) = (root.join("in"), root.join("out"));
        std::fs::create_dir_all(inside.join("new")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(inside.join("new").join("a.txt"), "a").unwrap();
        let mut journal = journal_at(&root);
        journal.tree.insert(IN, ROOT_ID, "in", true);
        journal.tree.insert(OUT, ROOT_ID, "out", true);
        journal.tree.insert(DIR, IN, "old", true);
        journal.tree.add_link(A, Link::new(DIR, "a.txt", true));
        journal
            .tree
            .add_link(STALE, Link::new(DIR, "stale.txt", true));
        let index = journal.tree.index_cell();
        let old = inside.join("old");
        for path in [old.clone(), old.join("a.txt"), old.join("stale.txt")] {
            write_index(&index).insert(entry(&path.to_string_lossy()));
        }
        let shared = Arc::new(RwLock::new(State::new(Vec::new())));
        shared.write().unwrap().finish_full_scan(FullScan {
            index: Arc::clone(&index),
            scanned: vec![(
                String::new(),
                crate::windows::state::UnitScan {
                    complete: true,
                    conditions: Vec::new(),
                },
            )],
            whole: true,
            unreadable: Vec::new(),
            rescan_reason: None,
            awaiting: Vec::new(),
        });
        let indexed = || {
            let mut keys: Vec<String> = read_index(&index)
                .active_entries()
                .map(|entry| path_identity_key(&entry.path))
                .collect();
            keys.sort();
            keys
        };
        let roots = vec![inside.clone()];

        let delta = apply_all(
            &mut journal,
            &roots,
            &[
                directory(DIR, IN, "old", usn_reason::RENAME_OLD_NAME),
                directory(DIR, IN, "new", usn_reason::RENAME_NEW_NAME),
            ],
        );
        // At once, before the batch is applied, the records are where the
        // directory is.
        let new = inside.join("new");
        assert_eq!(
            indexed(),
            vec![
                key(&new),
                key(&new.join("a.txt")),
                key(&new.join("stale.txt"))
            ]
        );
        // Applied, the index holds what the disk does.
        shared.write().unwrap().apply_delta(delta.finish());
        assert_eq!(indexed(), vec![key(&new), key(&new.join("a.txt"))]);

        // Moved out of what is indexed: none of its records stay, though
        // its files are still known where they are.
        rename_with_retry(&new, outside.join("new")).unwrap();
        let parts = apply_all(
            &mut journal,
            &roots,
            &[
                directory(DIR, IN, "new", usn_reason::RENAME_OLD_NAME),
                directory(DIR, OUT, "new", usn_reason::RENAME_NEW_NAME),
            ],
        )
        .finish();
        assert!(indexed().is_empty());
        assert_eq!(removed(&parts), vec![key(&new)]);
        assert!(parts.upserts.is_empty() && parts.moved.is_empty());
        assert_eq!(
            journal.tree.known_path(A).map(|path| key(&path)),
            Some(key(&outside.join("new").join("a.txt")))
        );
        shared.write().unwrap().apply_delta(parts);
        assert!(indexed().is_empty());

        // And back in, under another name: indexed from the disk again.
        let back = inside.join("back");
        rename_with_retry(outside.join("new"), &back).unwrap();
        let delta = apply_all(
            &mut journal,
            &roots,
            &[
                directory(DIR, OUT, "new", usn_reason::RENAME_OLD_NAME),
                directory(DIR, IN, "back", usn_reason::RENAME_NEW_NAME),
            ],
        );
        shared.write().unwrap().apply_delta(delta.finish());
        assert_eq!(indexed(), vec![key(&back), key(&back.join("a.txt"))]);
        assert!(journal.unresolved.is_empty());
    }

    #[test]
    fn a_directory_moved_where_no_path_leads_loses_its_records() {
        use crate::test_support::entry;

        const DIR: u64 = 20;
        let (_temp, root) = real_temp();
        std::fs::create_dir_all(root.join("dir")).unwrap();
        let mut journal = journal_at(&root);
        journal.tree.insert(DIR, ROOT_ID, "dir", true);
        journal.tree.add_link(21, Link::new(DIR, "a.txt", true));
        let index = journal.tree.index_cell();
        let dir = root.join("dir");
        write_index(&index).insert(entry(&dir.join("a.txt").to_string_lossy()));
        let roots = vec![root.clone()];
        // Its new parent is known to nothing, the file system included.
        let parts = apply_all(
            &mut journal,
            &roots,
            &[
                directory(DIR, ROOT_ID, "dir", usn_reason::RENAME_OLD_NAME),
                directory(DIR, BOGUS_ID, "lost", usn_reason::RENAME_NEW_NAME),
            ],
        )
        .finish();
        assert_eq!(read_index(&index).len(), 0, "records without a path");
        assert_eq!(removed(&parts), vec![key(&dir)]);
        assert!(journal.has_unresolved());
        assert_eq!(journal.tree.known_path(21), None);
        assert_eq!(journal.tree.links(21).len(), 1, "the file is still known");
    }

    /// `dir` with the file `dir\a.txt` under a fresh temporary root, as the
    /// file system names them. Returns the root, `dir` and its real ID, and
    /// a journal whose tree knows `dir`.
    fn parent_fixture() -> (TempDir, PathBuf, PathBuf, u64, VolumeJournal) {
        use compass_windows::file_reference_number;
        let (temp, root) = real_temp();
        let dir = root.join("dir");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "a").unwrap();
        let dir_id = file_reference_number(&dir).unwrap();
        let root_id = file_reference_number(&root).unwrap();
        let mut journal = VolumeJournal::new(
            root.clone(),
            UsnCursor {
                journal_id: 0,
                next_usn: 0,
            },
            VolumeTree::new(root.clone(), root_id),
        );
        journal.tree.insert(dir_id, root_id, "dir", true);
        seed_rows(&journal, &[root.clone(), dir.clone()]);
        (temp, root, dir, dir_id, journal)
    }

    /// Index a directory row at each of `paths`, as a scan would have: only
    /// a row the index holds is refreshed.
    fn seed_rows(journal: &VolumeJournal, paths: &[PathBuf]) {
        let index = journal.tree.index_cell();
        let mut index = write_index(&index);
        for path in paths {
            index.insert(Entry {
                is_dir: true,
                size: None,
                ..crate::test_support::entry(&path.to_string_lossy())
            });
        }
    }

    /// `linked_fixture` with rows for `one` and `two`.
    fn linked_rows() -> (TempDir, VolumeJournal) {
        let (temp, journal) = linked_fixture();
        seed_rows(&journal, &[temp.0.join("one"), temp.0.join("two")]);
        (temp, journal)
    }

    /// The entry `parts` upserts at `path`.
    fn upsert_at<'a>(
        parts: &'a crate::windows::delta::DeltaParts,
        path: &Path,
    ) -> Option<&'a Entry> {
        parts
            .upserts
            .iter()
            .find(|entry| path_eq(Path::new(&entry.path), path))
    }

    /// `path`'s modification time, read from the directory itself.
    fn modified(path: &Path) -> Option<i64> {
        crate::windows::metadata::entry_from_path(path, "", 0)
            .unwrap()
            .modified
    }

    /// Set a directory's modification time, `seconds` after the epoch.
    fn set_modified(path: &Path, seconds: u64) {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds))
            .unwrap();
    }

    /// NTFS journals only the entry when a directory's entries change, not
    /// the directory, yet the directory's times change (issue #110): the
    /// directory is read again, by its ID, after the buffer.
    #[test]
    fn a_directory_whose_entries_changed_is_read_again() {
        let (_temp, root, dir, dir_id, mut journal) = parent_fixture();
        let roots = vec![root.clone()];
        // Not what a listing would say, so that only a read gives it.
        set_modified(&dir, 1_000_000_000);
        for reason in [usn_reason::FILE_CREATE, usn_reason::FILE_DELETE] {
            let parts =
                replay_all(&mut journal, &roots, &[file(40, dir_id, "b.txt", reason)]).finish();
            let entry = upsert_at(&parts, &dir).expect("the directory is read again");
            assert!(entry.is_dir && entry.size.is_none() && entry.name == "dir");
            assert_eq!(entry.modified, Some(1_000_000_000));
            assert!(parts.path_issues.is_empty(), "{:?}", parts.path_issues);
        }
        // A record that changes no name says nothing about the directory.
        let write = file(41, dir_id, "a.txt", usn_reason::DATA_EXTEND);
        let parts = replay_all(&mut journal, &roots, &[write]).finish();
        assert!(upsert_at(&parts, &dir).is_none());
    }

    #[test]
    fn a_rename_reads_the_directory_left_and_the_one_entered() {
        use compass_windows::file_reference_number;
        let (_temp, root, dir, dir_id, mut journal) = parent_fixture();
        let other = root.join("other");
        std::fs::create_dir_all(&other).unwrap();
        let other_id = file_reference_number(&other).unwrap();
        journal
            .tree
            .insert(other_id, journal.tree.root_id(), "other", true);
        seed_rows(&journal, std::slice::from_ref(&other));
        journal
            .tree
            .add_link(FILE, Link::new(dir_id, "a.txt", true));
        rename_with_retry(dir.join("a.txt"), other.join("a.txt")).unwrap();
        let roots = vec![root.clone()];
        // Each half of the rename in a buffer of its own.
        let old = file(FILE, dir_id, "a.txt", usn_reason::RENAME_OLD_NAME);
        let parts = replay_all(&mut journal, &roots, &[old]).finish();
        assert_eq!(upserted(&parts), vec![key(&dir)]);
        let new = file(FILE, other_id, "a.txt", usn_reason::RENAME_NEW_NAME);
        let parts = replay_all(&mut journal, &roots, &[new]).finish();
        assert_eq!(
            upserted(&parts),
            vec![key(&other), key(&other.join("a.txt"))]
        );
        assert_eq!(removed(&parts), vec![key(&dir.join("a.txt"))]);
    }

    #[test]
    fn an_excluded_entry_still_has_its_directory_read_again() {
        let (_temp, root, dir, dir_id, mut journal) = parent_fixture();
        let excluded = dir.join("private.txt");
        std::fs::write(&excluded, "x").unwrap();
        let created = file(40, dir_id, "private.txt", usn_reason::FILE_CREATE);
        let parts = replay_excluding(
            &mut journal,
            std::slice::from_ref(&root),
            std::slice::from_ref(&excluded),
            &[created],
        )
        .finish();
        assert_eq!(upserted(&parts), vec![key(&dir)]);
    }

    /// Replay `records` as one buffer, recording which IDs are read and
    /// answering every read with a directory.
    fn replay_counting(
        journal: &mut VolumeJournal,
        roots: &[PathBuf],
        records: &[UsnChange],
        stat: FileStat,
    ) -> (crate::windows::delta::DeltaParts, Vec<u64>) {
        let scope = Scope {
            roots,
            exclusions: &[],
            cancel: &NEVER_CANCELLED,
        };
        let mut read = Vec::new();
        let mut read_by_id = |id| {
            read.push(id);
            Ok(stat)
        };
        let delta =
            apply_buffer(journal, records, &scope, &HashSet::new(), &mut read_by_id).unwrap();
        (delta.finish(), read)
    }

    fn directory_stat(modified: i64) -> FileStat {
        FileStat {
            attributes: attribute::DIRECTORY,
            reparse_tag: 0,
            size: 0,
            created: 1,
            modified,
            links: 1,
        }
    }

    #[test]
    fn a_directory_outside_the_roots_is_not_read() {
        let (_temp, mut journal) = linked_rows();
        let roots = vec![journal.volume.join("two")];
        let created = file(40, ONE, "b.txt", usn_reason::FILE_CREATE);
        let (parts, read) = replay_counting(&mut journal, &roots, &[created], directory_stat(5));
        assert!(read.is_empty(), "{read:?}");
        assert!(parts.upserts.is_empty());
    }

    #[test]
    fn a_directory_with_a_record_of_its_own_is_read_once() {
        let (_temp, mut journal) = linked_rows();
        let roots = vec![journal.volume.clone()];
        let (parts, read) = replay_counting(
            &mut journal,
            &roots,
            &[
                directory(ONE, ROOT_ID, "one", usn_reason::BASIC_INFO_CHANGE),
                file(40, ONE, "b.txt", usn_reason::FILE_CREATE),
            ],
            directory_stat(5),
        );
        // `one` was read from its path, for its own record.
        assert!(read.is_empty(), "{read:?}");
        let one = journal.volume.join("one");
        assert_ne!(upsert_at(&parts, &one).unwrap().modified, Some(5));
    }

    #[test]
    fn a_hard_link_change_reads_every_directory_holding_a_name() {
        let (temp, mut journal) = linked_rows();
        let roots = vec![temp.0.clone()];
        std::fs::hard_link(temp.0.join("one\\a.txt"), temp.0.join("two\\b.txt")).unwrap();
        // The record names the file by its first name only.
        let added = file(FILE, ONE, "a.txt", usn_reason::HARD_LINK_CHANGE);
        journal.tree.add_link(FILE, Link::new(TWO, "b.txt", true));
        let (parts, mut read) = replay_counting(&mut journal, &roots, &[added], directory_stat(5));
        read.sort_unstable();
        assert_eq!(read, vec![ONE, TWO]);
        for directory in ["one", "two"] {
            let entry = upsert_at(&parts, &temp.0.join(directory)).unwrap();
            assert_eq!((entry.modified, entry.is_dir), (Some(5), true));
        }
    }

    #[test]
    fn a_volume_root_read_again_is_named_as_a_scan_names_it() {
        let volume = PathBuf::from("C:\\");
        let mut journal = VolumeJournal::new(
            volume.clone(),
            UsnCursor {
                journal_id: 0,
                next_usn: 0,
            },
            VolumeTree::new(volume.clone(), ROOT_ID),
        );
        seed_rows(&journal, std::slice::from_ref(&volume));
        let created = file(
            40,
            ROOT_ID,
            "compass-test-never-there.txt",
            usn_reason::FILE_DELETE,
        );
        let roots = vec![volume.clone()];
        let (parts, _) = replay_counting(&mut journal, &roots, &[created], directory_stat(5));
        let entry = upsert_at(&parts, &volume).unwrap();
        assert_eq!((entry.path.as_str(), entry.name.as_str()), ("C:\\", "C:\\"));
    }

    #[test]
    fn what_is_no_longer_a_directory_or_cannot_be_read_is_left_alone() {
        let (_temp, mut journal) = linked_rows();
        let roots = vec![journal.volume.clone()];
        let created = file(40, ONE, "b.txt", usn_reason::FILE_CREATE);
        let junction = FileStat {
            attributes: attribute::DIRECTORY | attribute::REPARSE_POINT,
            reparse_tag: 0xA000_0003,
            ..directory_stat(5)
        };
        let plain = FileStat {
            attributes: attribute::ARCHIVE,
            ..directory_stat(5)
        };
        for stat in [junction, plain] {
            let (parts, read) =
                replay_counting(&mut journal, &roots, std::slice::from_ref(&created), stat);
            assert_eq!(read, vec![ONE]);
            assert!(parts.upserts.is_empty(), "{:?}", parts.upserts);
            assert_eq!(
                removed(&parts),
                vec![key(&journal.volume.join("one\\b.txt"))]
            );
        }
        // Gone or unreadable: no removal, no condition.
        let scope = Scope {
            roots: &roots,
            exclusions: &[],
            cancel: &NEVER_CANCELLED,
        };
        let mut denied = |_| Err(std::io::ErrorKind::PermissionDenied.into());
        let parts = apply_buffer(
            &mut journal,
            &[created],
            &scope,
            &HashSet::new(),
            &mut denied,
        )
        .unwrap()
        .finish();
        assert!(parts.upserts.is_empty() && parts.path_issues.is_empty());
        assert_eq!(
            removed(&parts),
            vec![key(&journal.volume.join("one\\b.txt"))]
        );
    }

    /// The directory's path in the tree is stale (it was renamed and the
    /// rename's records come later) and another directory has that path
    /// now: the row there gets the metadata of the directory renamed,
    /// which is the one the row belongs to, never the newcomer's.
    #[test]
    fn a_directory_is_read_by_its_id_not_by_its_path() {
        let (_temp, root, dir, dir_id, mut journal) = parent_fixture();
        let moved = root.join("moved");
        rename_with_retry(&dir, &moved).unwrap();
        set_modified(&moved, 1_000_000_000);
        std::fs::create_dir(&dir).unwrap();
        set_modified(&dir, 1_200_000_000);
        let created = file(40, dir_id, "b.txt", usn_reason::FILE_CREATE);
        let parts = replay_all(&mut journal, std::slice::from_ref(&root), &[created]).finish();
        assert_eq!(modified(&dir), Some(1_200_000_000));
        assert_eq!(
            upsert_at(&parts, &dir).unwrap().modified,
            Some(1_000_000_000)
        );
    }

    /// A directory gone from its path: removed by the buffer, and so is
    /// everything below it, which is not read again.
    #[test]
    fn a_directory_below_a_removed_path_is_not_read_again() {
        let (temp, mut journal) = linked_rows();
        let roots = vec![temp.0.clone()];
        const INNER: u64 = 50;
        journal.tree.insert(INNER, TWO, "inner", true);
        seed_rows(&journal, &[temp.0.join("two\\inner")]);
        std::fs::remove_dir_all(temp.0.join("two")).unwrap();
        let (parts, read) = replay_counting(
            &mut journal,
            &roots,
            &[
                directory(TWO, ROOT_ID, "two", usn_reason::BASIC_INFO_CHANGE),
                file(40, INNER, "b.txt", usn_reason::FILE_CREATE),
            ],
            directory_stat(5),
        );
        assert!(read.is_empty(), "{read:?}");
        assert!(parts.upserts.is_empty(), "{:?}", parts.upserts);
        assert!(removed(&parts).contains(&key(&temp.0.join("two"))));
    }

    /// The tree still names a directory whose row an earlier buffer removed
    /// (it was gone from its path; its rename records come later): a record
    /// about an entry of it does not bring the row back.
    #[test]
    fn a_directory_whose_row_is_gone_is_not_read_again() {
        let (temp, mut journal) = linked_rows();
        let roots = vec![temp.0.clone()];
        rename_with_retry(temp.0.join("two"), temp.0.join("moved")).unwrap();
        let (parts, _) = replay_counting(
            &mut journal,
            &roots,
            &[directory(
                TWO,
                ROOT_ID,
                "two",
                usn_reason::BASIC_INFO_CHANGE,
            )],
            directory_stat(5),
        );
        assert_eq!(removed(&parts), vec![key(&temp.0.join("two"))]);
        let index = journal.tree.index_cell();
        write_index(&index).apply_changes(parts.upserts, &parts.removals);
        // The next buffer: a file created in it before it moved.
        let created = file(40, TWO, "b.txt", usn_reason::FILE_CREATE);
        let (parts, read) = replay_counting(&mut journal, &roots, &[created], directory_stat(5));
        assert!(read.is_empty(), "{read:?}");
        assert!(parts.upserts.is_empty(), "{:?}", parts.upserts);
    }

    /// The record is the first the tree hears of the new name: both the
    /// directory it is in and the one of the name already known are read.
    #[test]
    fn a_hard_link_first_seen_in_its_record_reads_both_directories() {
        let (temp, mut journal) = linked_rows();
        let roots = vec![temp.0.clone()];
        std::fs::hard_link(temp.0.join("one\\a.txt"), temp.0.join("two\\b.txt")).unwrap();
        let added = file(FILE, TWO, "b.txt", usn_reason::HARD_LINK_CHANGE);
        let (parts, mut read) = replay_counting(&mut journal, &roots, &[added], directory_stat(5));
        read.sort_unstable();
        assert_eq!(read, vec![ONE, TWO]);
        assert_eq!(
            upserted(&parts),
            vec![
                key(&temp.0.join("one")),
                key(&temp.0.join("one\\a.txt")),
                key(&temp.0.join("two")),
                key(&temp.0.join("two\\b.txt")),
            ]
        );
    }

    /// A stop while a buffer is applied can cut short a walk it needs (the
    /// destination of a moved directory): the buffer is abandoned, nothing
    /// of it is returned to be committed.
    #[test]
    fn a_buffer_a_stop_cut_short_is_abandoned() {
        use std::sync::atomic::AtomicBool;
        let (_temp, root, parent_id, moved_id) = renamed_directory_fixture();
        let mut journal = journal_at(&root);
        journal.tree.insert(moved_id, parent_id, "old", true);
        let roots = vec![root.clone()];
        let stopped = AtomicBool::new(true);
        let scope = Scope {
            roots: &roots,
            exclusions: &[],
            cancel: &stopped,
        };
        let records = [
            directory(moved_id, parent_id, "old", usn_reason::RENAME_OLD_NAME),
            directory(moved_id, parent_id, "new", usn_reason::RENAME_NEW_NAME),
        ];
        let mut read_by_id = |_| -> std::io::Result<FileStat> { panic!("read after a stop") };
        let delta = apply_buffer(
            &mut journal,
            &records,
            &scope,
            &HashSet::new(),
            &mut read_by_id,
        );
        assert!(delta.is_none());
    }
}
