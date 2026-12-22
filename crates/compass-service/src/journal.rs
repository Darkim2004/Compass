use super::changes::{JOURNAL_NON_UNICODE, UNPLACEABLE};
use super::delta::{rescan_into, Delta};
use super::metadata::entry_from_path;
use super::scope::{identity, path_is_under, Scope};
use super::state::{IndexCell, SharedState, JOURNAL_ISSUE, NON_UNICODE_NOTICE};
use super::volume::{Link, Names, Unplaced, VolumeTree};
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
    unresolved: HashSet<u64>,
    lost_origins: usize,
    non_unicode: HashSet<u64>,
    renaming: HashMap<u64, Link>,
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

    pub(super) fn moved_to(
        mut self,
        index: IndexCell,
        keep_going: impl FnMut() -> bool,
    ) -> Option<Self> {
        self.tree = self.tree.copy_into(index, keep_going)?;
        Some(self)
    }

    pub(super) fn export(&self, keep_going: impl FnMut() -> bool) -> Option<Names> {
        self.tree.export(keep_going)
    }

    pub(super) fn install(&mut self, index: &mut SearchIndex, cell: IndexCell, names: &Names) {
        self.tree = self.tree.install(index, cell, names);
    }

    pub(super) fn volume(&self) -> &Path {
        &self.volume
    }

    pub(super) fn volume_id(&self) -> VolumeId {
        self.tree.volume_id()
    }

    pub(super) fn continued_by(&self, journal: &UsnJournal) -> bool {
        journal.continues(&self.cursor)
    }

    pub(super) fn volume_key(volume: &Path) -> String {
        identity(volume)
    }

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

    pub(super) fn unsaved(&self) -> bool {
        self.saved != Some(self.cursor) || self.tree.has_changes()
    }

    pub(super) fn take_change(&mut self) -> VolumeChange {
        self.saved = Some(self.cursor);
        VolumeChange {
            checkpoint: self.checkpoint(),
            files: self.tree.take_changes(),
        }
    }

    pub(super) fn saved_whole(&mut self) {
        self.saved = Some(self.cursor);
        self.tree.track_changes();
    }

    pub(super) fn names_in(&self, index: &SearchIndex, visit: &mut NameVisitor<'_>) {
        self.tree.names_in(index, visit);
    }

    pub(super) fn has_unresolved(&self) -> bool {
        !self.unresolved.is_empty() || self.lost_origins > 0
    }
}

pub(super) fn replay_journal(
    journal: &mut VolumeJournal,
    scope: &Scope,
    denied: &HashSet<String>,
) -> Result<(Delta, bool)> {
    let before = journal.cursor;
    let changes = replay_usn_journal(&journal.volume, &mut journal.cursor)
        .with_context(|| format!("replay USN journal for {}", journal.volume.display()))?;
    let moved = journal.cursor != before;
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
            journal.cursor = before;
            Err(anyhow::Error::new(Interrupted))
        }
    }
}

#[derive(Debug)]
pub(super) struct Interrupted;

impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stopped while a journal buffer was applied")
    }
}

impl std::error::Error for Interrupted {}

#[derive(Default)]
struct Buffer {
    read_files: HashSet<u64>,
    parents: BTreeSet<u64>,
    refreshed: HashSet<u64>,
}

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

const NAME_CHANGES: u32 = usn_reason::FILE_CREATE
    | usn_reason::FILE_DELETE
    | usn_reason::RENAME_OLD_NAME
    | usn_reason::RENAME_NEW_NAME
    | usn_reason::HARD_LINK_CHANGE;

const BINDING_CHANGES: u32 = NAME_CHANGES | usn_reason::REPARSE_POINT_CHANGE;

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
        journal.renaming.insert(id, link);
        return;
    }
    if reason & usn_reason::FILE_DELETE != 0 {
        let mut links = journal.tree.links(id);
        if !links.contains(&link) {
            links.push(link);
        }
        for link in links {
            if let Ok(path) = journal.tree.link_path(&link, &journal.volume) {
                delta.rebinds(&path, scope);
                if scope.contains(&path) {
                    delta.remove(&path);
                }
            }
        }
        journal.tree.remove(id);
        buffer.read_files.remove(&id);
        journal.unresolved.remove(&id);
        journal.non_unicode.remove(&id);
        journal.renaming.remove(&id);
        return;
    }
    if change.file_attributes & attribute::DIRECTORY != 0 {
        apply_directory_change(journal, change, scope, delta, buffer, denied);
    } else {
        apply_file_change(journal, change, link, scope, delta, &mut buffer.read_files);
    }
}

fn apply_file_change(
    journal: &mut VolumeJournal,
    change: &UsnChange,
    link: Link,
    scope: &Scope,
    delta: &mut Delta,
    read_files: &mut HashSet<u64>,
) {
    let id = change.file_reference_number;
    let reason = change.reason;
    let names_changed = if reason & usn_reason::RENAME_NEW_NAME != 0 {
        let from = journal.renaming.remove(&id).or_else(|| {
            let mut links = journal.tree.links(id);
            (links.len() == 1).then(|| links.remove(0))
        });
        if let Some(from) = from.filter(|from| *from != link) {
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
        journal.tree.add_link(id, link.clone());
        true
    } else {
        journal.tree.add_link(id, link.clone())
    };
    if !read_files.insert(id) && !names_changed {
        return;
    }
    let prune = reason & usn_reason::HARD_LINK_CHANGE != 0;
    refresh_links(journal, change, &link, prune, scope, delta);
}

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
        match entry_from_path(&path, &link.name) {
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
        journal.unresolved.remove(&id);
        journal.non_unicode.remove(&id);
    }
}

fn ntfs_internal(volume: &Path, path: &Path) -> bool {
    path_is_under(path, &volume.join("$Extend"))
}

fn apply_directory_change(
    journal: &mut VolumeJournal,
    change: &UsnChange,
    scope: &Scope,
    delta: &mut Delta,
    buffer: &mut Buffer,
    denied: &HashSet<String>,
) {
    let read_files = &mut buffer.read_files;
    let id = change.file_reference_number;
    let renamed = change.reason & usn_reason::RENAME_NEW_NAME != 0;
    let old_name = if renamed {
        journal.renaming.remove(&id)
    } else {
        None
    };
    let mut origin_lost = false;
    // Never ask the file system where `id` was: it answers with where it is now.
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
    let rebinds = change.reason & BINDING_CHANGES != 0;
    if let Some(previous) = previous.as_ref().filter(|_| rebinds) {
        delta.rebinds(previous, scope);
    }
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
            read_files.remove(&id);
            return;
        }
    };
    journal.non_unicode.remove(&id);
    journal.unresolved.remove(&id);
    if rebinds {
        delta.rebinds(&path, scope);
    }
    if origin_lost && arrived {
        journal.lost_origins += 1;
    }
    let moved_from = previous.filter(|previous| *previous != path);
    if let Some(previous) = &moved_from {
        read_files.remove(&id);
        buffer.refreshed.remove(&id);
        if scope.contains(previous) {
            delta.remove(previous);
        }
    }
    if !scope.contains(&path) {
        if moved_from.is_some() {
            journal.tree.clear_records(id);
        }
        return;
    }
    if moved_from.is_some() {
        delta.moved(journal.tree.volume_id(), id);
    }
    if ntfs_internal(&journal.volume, &path) {
        delta.remove(&path);
        return;
    }
    let entered = moved_from.is_some() || arrived;
    if !read_files.insert(id) && !entered {
        return;
    }
    match entry_from_path(&path, &change.name) {
        Ok(entry) => {
            let is_dir = entry.is_dir;
            if is_dir {
                buffer.refreshed.insert(id);
            }
            delta.upsert(entry);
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
                        UNPLACEABLE.message(
                            count,
                            format_args!(
                                "{} could not be placed; the next periodic scan will reconcile \
                                 them",
                                journal.volume.display()
                            ),
                        ),
                    )
                    .with_path(journal.volume.display().to_string())
                    .with_count(u32::try_from(count).unwrap_or(u32::MAX))
                }),
            );
            state.set_issue(
                format!("{NON_UNICODE_NOTICE}{volume}"),
                (!journal.non_unicode.is_empty()).then(|| {
                    let count = journal.non_unicode.len();
                    Condition::info(
                        code::SCAN_NON_UNICODE,
                        JOURNAL_NON_UNICODE.message(count, journal.volume.display()),
                    )
                    .with_count(u32::try_from(count).unwrap_or(u32::MAX))
                }),
            );
        }
    }
}

#[cfg(test)]
mod tests;
