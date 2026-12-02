//! Each NTFS volume's files, known by file reference number.
//!
//! The names themselves live in the search index: a node of its tree of
//! path components can carry the ID of the file it names, and the index
//! finds that node again from the ID (see `SearchIndex::add_volume`). A
//! `VolumeTree` is one volume's view of that, with the Windows side of it:
//! asking the file system where an unknown directory is, and remembering
//! which files' names changed since they were last saved.

use super::state::{read_index, write_index, IndexCell};
use compass_core::{attribute, Entry, FileName, NameVisitor, NoPath, SearchIndex, VolumeId};
use compass_windows::{path_from_file_reference, FileRef, NtfsRecord, VolumeSnapshot};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// One name of a file: the directory holding it and the name within it.
/// A file with hard links has several; a directory always has one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Link {
    pub(super) parent: u64,
    pub(super) name: Box<str>,
    /// False when `name` is a lossy stand-in for a non-Unicode name.
    pub(super) unicode: bool,
}

impl Link {
    pub(super) fn new(parent: u64, name: &str, unicode: bool) -> Self {
        Self {
            parent,
            name: name.into(),
            unicode,
        }
    }

    /// As the store saves it.
    pub(super) fn saved(&self) -> FileName {
        FileName {
            parent: self.parent,
            name: self.name.to_string(),
            unicode: self.unicode,
        }
    }

    /// As the store saved it.
    pub(super) fn from_saved(name: &FileName) -> Self {
        Self::new(name.parent, &name.name, name.unicode)
    }
}

enum Unresolved {
    Missing(u64),
    TooDeep,
    NonUnicode,
}

/// Why a journal record could not be given a path.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Unplaced {
    /// A component is not valid Unicode; skipped by policy.
    NonUnicode,
    /// An ancestor is unknown even to the file system's ID lookup.
    Unknown,
}

/// The namespace of one NTFS volume: each file reference number with its
/// parent and name, kept in the search index `index` (so a name that is
/// indexed is stored once, not once for searching and once for the
/// journal). Paths are derived on demand, and renaming a directory is a
/// single update that every record below it follows. Files stay known
/// until a delete record arrives, even when their metadata cannot be read
/// or they lie outside what is indexed, so later records under them still
/// resolve.
///
/// A file with hard links has several names. MFT enumeration reports one
/// name per file; the others are learned from the directory walk and the
/// volume's file layout during a full scan, and from journal records as
/// they appear.
///
/// Every method takes the index's lock for itself, briefly, and none is
/// called with it held: reading the file system happens in between, and
/// searches go on meanwhile.
pub(super) struct VolumeTree {
    index: IndexCell,
    volume: VolumeId,
    root: PathBuf,
    root_id: u64,
    /// Files whose names changed since the tree was last saved, once
    /// `track_changes` has been called; a full scan builds the tree without
    /// tracking, because it is then saved whole.
    changed: Option<HashSet<u64>>,
}

/// Note every name `snapshot` reports in `index` and, with `records`, index
/// a name-only record for each in-scope path (a file reported under
/// several names gets one per name). Returns the volume and the number of
/// in-scope non-Unicode names skipped (each with its contents).
pub(super) fn index_snapshot(
    index: &mut SearchIndex,
    snapshot: VolumeSnapshot,
    mut in_scope: impl FnMut(&Path) -> bool,
    records: bool,
) -> (VolumeId, usize) {
    let root_id = snapshot.root_file_reference_number;
    let volume = index.add_volume(&snapshot.volume_root.to_string_lossy(), root_id);
    {
        let rows = &snapshot.records;
        index.add_names(volume, rows.len(), |row| {
            let record = &rows[row];
            (
                record.file_reference_number,
                record.parent_file_reference_number,
                record.name.as_str(),
                record.name_is_unicode,
            )
        });
    }
    // Names that differ only in case went to the record read last.
    index.take_displaced();
    let mut skipped = 0;
    if !records {
        return (volume, skipped);
    }
    // Paths of directories, memoized: most records share theirs with many
    // others. A directory below a non-Unicode name, or one whose parents
    // are not all in the snapshot, has none.
    let mut directories: HashMap<u64, Option<PathBuf>> = HashMap::new();
    for record in snapshot.records {
        if record.file_reference_number == root_id {
            continue;
        }
        let parent = directories
            .entry(record.parent_file_reference_number)
            .or_insert_with_key(|&parent| index.file_path(volume, parent).ok().map(PathBuf::from));
        let Some(path) = parent.as_ref().map(|parent| parent.join(&record.name)) else {
            continue;
        };
        if !in_scope(&path) {
            continue;
        }
        if !record.name_is_unicode {
            skipped += 1;
            continue;
        }
        index.insert(Entry {
            path: path.to_string_lossy().into_owned(),
            name: record.name,
            // USN timestamps describe journal events, not file
            // modification times. Metadata is enriched separately.
            size: None,
            created: None,
            modified: None,
            is_dir: record.attributes & attribute::DIRECTORY != 0,
            attributes: record.attributes,
        });
    }
    (volume, skipped)
}

impl VolumeTree {
    /// A tree in an index of its own.
    #[cfg(test)]
    pub(super) fn new(root: PathBuf, root_id: u64) -> Self {
        Self::in_index(
            super::state::new_index_cell(SearchIndex::default()),
            root,
            root_id,
        )
    }

    /// The tree of the volume whose root directory is `root`, with the ID
    /// `root_id`, in `index`; whatever the index already knows of that
    /// volume's files is the tree's.
    pub(super) fn in_index(index: IndexCell, root: PathBuf, root_id: u64) -> Self {
        let volume = write_index(&index).add_volume(&root.to_string_lossy(), root_id);
        Self {
            index,
            volume,
            root,
            root_id,
            changed: None,
        }
    }

    pub(super) fn root_id(&self) -> u64 {
        self.root_id
    }

    /// Those of `files` whose path the index holds a record at, looked up
    /// under one lock.
    pub(super) fn with_records(&self, files: Vec<(u64, PathBuf)>) -> Vec<(u64, PathBuf)> {
        let index = read_index(&self.index);
        files
            .into_iter()
            .filter(|(_, path)| index.contains_path(&path.to_string_lossy()))
            .collect()
    }

    /// The index the tree is in.
    #[cfg(test)]
    pub(super) fn index_cell(&self) -> IndexCell {
        std::sync::Arc::clone(&self.index)
    }

    /// The volume as the index knows it.
    pub(super) fn volume_id(&self) -> VolumeId {
        self.volume
    }

    /// Rebuild a saved tree in `index`, which already holds the saved
    /// records: the names find the nodes of the records' paths. `load`
    /// hands over every saved name with its file's ID, a file's names
    /// together and first known first, and returns false if it was
    /// interrupted (nothing is added then).
    pub(super) fn restore<E>(
        index: IndexCell,
        root: PathBuf,
        root_id: u64,
        load: impl FnOnce(&mut dyn FnMut(u64, FileName)) -> Result<bool, E>,
    ) -> Result<Option<Self>, E> {
        // Collected first: a name can only be placed once its directory
        // is, and the names are saved in ID order, not parents first.
        let mut text = String::new();
        let mut rows: Vec<(u64, u64, u32, u32, bool)> = Vec::new();
        let finished = load(&mut |id, name| {
            rows.push((
                id,
                name.parent,
                text.len() as u32,
                name.name.len() as u32,
                name.unicode,
            ));
            text.push_str(&name.name);
        })?;
        if !finished {
            return Ok(None);
        }
        Ok(Some(Self::from_names(index, root, root_id, &text, &rows)))
    }

    /// This tree in `index`, a new index that already holds the records of
    /// the volume's indexed paths: every name this tree knows is added
    /// there, and the copy goes on recording changes as this tree did. A
    /// scan of other volumes builds a new index and keeps this volume as it
    /// is, without reading it again. `None` when `keep_going`, asked every
    /// 4,096 names while they are collected, said to stop (nothing is added
    /// then). Placing the names collected is one step, not interrupted.
    pub(super) fn copy_into(
        &self,
        index: IndexCell,
        mut keep_going: impl FnMut() -> bool,
    ) -> Option<Self> {
        let mut text = String::new();
        let mut rows: Vec<(u64, u64, u32, u32, bool)> = Vec::new();
        let mut going = true;
        read_index(&self.index).for_each_name(self.volume, &mut |id, parent, name, unicode| {
            if !going {
                return;
            }
            rows.push((id, parent, text.len() as u32, name.len() as u32, unicode));
            text.push_str(name);
            going = !rows.len().is_multiple_of(4096) || keep_going();
        });
        if !going {
            return None;
        }
        let mut tree = Self::from_names(index, self.root.clone(), self.root_id, &text, &rows);
        tree.changed = self.changed.clone();
        Some(tree)
    }

    /// A tree in `index` that knows the names in `rows`: each a file's ID,
    /// its directory's ID, where its name is in `text` and how long it is,
    /// and whether it is valid Unicode.
    fn from_names(
        index: IndexCell,
        root: PathBuf,
        root_id: u64,
        text: &str,
        rows: &[(u64, u64, u32, u32, bool)],
    ) -> Self {
        let tree = Self::in_index(index, root, root_id);
        {
            let mut index = write_index(&tree.index);
            index.add_names(tree.volume, rows.len(), |row| {
                let (id, parent, start, length, unicode) = rows[row];
                let start = start as usize;
                (id, parent, &text[start..start + length as usize], unicode)
            });
            index.take_displaced();
        }
        tree
    }

    /// Every name of every file, in increasing order of file ID (as a
    /// signed integer) and a file's names one after another: what the store
    /// saves and `restore` rebuilds the tree from. `index` is the index the
    /// tree is in, which the caller holds for reading.
    pub(super) fn names_in(&self, index: &SearchIndex, visit: &mut NameVisitor<'_>) {
        index.for_each_name(self.volume, visit);
    }

    /// `names_in` for a caller that does not hold the index.
    #[cfg(test)]
    pub(super) fn for_each_name(&self, visit: &mut NameVisitor<'_>) {
        self.names_in(&read_index(&self.index), visit);
    }

    /// Start recording which files' names change, from nothing: the tree
    /// as it is now has just been saved.
    pub(super) fn track_changes(&mut self) {
        self.changed = Some(HashSet::new());
    }

    pub(super) fn has_changes(&self) -> bool {
        self.changed
            .as_ref()
            .is_some_and(|changed| !changed.is_empty())
    }

    /// The files whose names changed since the last call (or since
    /// tracking began), each with all the names it has now; none means the
    /// file is gone.
    pub(super) fn take_changes(&mut self) -> Vec<(u64, Vec<FileName>)> {
        let Some(changed) = self.changed.as_mut() else {
            return Vec::new();
        };
        let ids: Vec<u64> = changed.drain().collect();
        let index = read_index(&self.index);
        ids.into_iter()
            .map(|id| (id, index.names_of(self.volume, id)))
            .collect()
    }

    fn touch(&mut self, id: u64) {
        if let Some(changed) = self.changed.as_mut() {
            changed.insert(id);
        }
    }

    /// Change the index's knowledge of this volume. A file that lost a
    /// name to another in the course of it (the two names differ only in
    /// case) has changed too.
    fn change<T>(&mut self, change: impl FnOnce(&mut SearchIndex, VolumeId) -> T) -> T {
        let (result, displaced) = {
            let mut index = write_index(&self.index);
            let result = change(&mut index, self.volume);
            (result, index.take_displaced())
        };
        for (volume, file) in displaced {
            if volume == self.volume {
                self.touch(file);
            }
        }
        result
    }

    /// The path of `id` if every ancestor is known and named in Unicode.
    pub(super) fn known_path(&self, id: u64) -> Option<PathBuf> {
        self.path_of(id).ok()
    }

    #[cfg(test)]
    pub(super) fn contains(&self, id: u64) -> bool {
        read_index(&self.index).knows_file(self.volume, id)
    }

    fn path_of(&self, id: u64) -> std::result::Result<PathBuf, Unresolved> {
        if id == self.root_id {
            return Ok(self.root.clone());
        }
        match read_index(&self.index).file_path(self.volume, id) {
            Ok(path) => Ok(PathBuf::from(path)),
            Err(NoPath::Unknown(missing)) => Err(Unresolved::Missing(missing)),
            Err(NoPath::NonUnicode) => Err(Unresolved::NonUnicode),
            Err(NoPath::Broken) => Err(Unresolved::TooDeep),
        }
    }

    /// Like `path_of`, but asks the file system for the path of an
    /// unknown ancestor (for example a system directory absent from the
    /// enumeration) and notes it in the index.
    pub(super) fn resolve(
        &mut self,
        id: u64,
        volume: &Path,
    ) -> std::result::Result<PathBuf, Unplaced> {
        for _ in 0..8 {
            match self.path_of(id) {
                Ok(path) => return Ok(path),
                Err(Unresolved::Missing(missing)) => {
                    let path =
                        path_from_file_reference(volume, missing).map_err(|_| Unplaced::Unknown)?;
                    let path = path.to_string_lossy();
                    self.change(|index, volume| index.place_file(volume, missing, &path));
                }
                Err(Unresolved::TooDeep) => return Err(Unplaced::Unknown),
                Err(Unresolved::NonUnicode) => return Err(Unplaced::NonUnicode),
            }
        }
        Err(Unplaced::Unknown)
    }

    /// Give `id` exactly one name, dropping any others. Used for
    /// directories, which cannot have hard links: everything known below
    /// one, records included, follows it to its new place.
    pub(super) fn insert(&mut self, id: u64, parent: u64, name: &str, unicode: bool) {
        // Most records for a directory repeat the name it already has.
        if self.change(|index, volume| index.set_name(volume, id, parent, name, unicode)) {
            self.touch(id);
        }
    }

    /// Forget `id` and all its names.
    pub(super) fn remove(&mut self, id: u64) {
        self.touch(id);
        self.change(|index, volume| index.remove_file(volume, id));
    }

    /// Every known name of `id`, first known first.
    pub(super) fn links(&self, id: u64) -> Vec<Link> {
        read_index(&self.index)
            .names_of(self.volume, id)
            .into_iter()
            .map(|name| Link {
                parent: name.parent,
                name: name.name.into_boxed_str(),
                unicode: name.unicode,
            })
            .collect()
    }

    #[cfg(test)]
    pub(super) fn has_link(&self, id: u64, parent: u64, name: &str) -> bool {
        read_index(&self.index).has_name(self.volume, id, parent, name)
    }

    /// Add a name to `id`, keeping its others. Returns false if it was
    /// already known.
    pub(super) fn add_link(&mut self, id: u64, link: Link) -> bool {
        let added = self.change(|index, volume| {
            index.add_name(volume, id, link.parent, &link.name, link.unicode)
        });
        if added {
            self.touch(id);
        }
        added
    }

    /// Record a name under which `id` was found on disk. Returns true when
    /// the name is new to the tree and the file is now known under more
    /// than one: a hard link.
    #[cfg(test)]
    pub(super) fn note_name(&mut self, id: u64, parent: u64, name: &str) -> bool {
        let (added, names) = self.change(|index, volume| {
            let known = index.has_name(volume, id, parent, name);
            let added = !known && index.add_name(volume, id, parent, name, true);
            (added, index.name_count(volume, id))
        });
        if added {
            self.touch(id);
        }
        added && names > 1
    }

    /// Index `entry`, which a directory walk found with the file ID `file`
    /// where the file system gave one, and note its path as a name of that
    /// file. Returns true for a file that was already known under another
    /// name: a hard link.
    pub(super) fn index_walked(&mut self, entry: Entry, file: Option<FileRef>) -> bool {
        let is_dir = entry.is_dir;
        let Some(file) = file else {
            write_index(&self.index).insert(entry);
            return false;
        };
        let second = self.change(|index, volume| index.insert_identified(entry, volume, file.id));
        // The record may have taken its node from a name not seen before.
        self.touch(file.id);
        second && !is_dir
    }

    /// Take over the names `from` (another index) knows for its volume
    /// `volume` and this tree does not: what an enumeration reported and a
    /// directory walk did not reach, such as files outside the indexed
    /// roots. Returns the files this tree knew under other names only,
    /// which therefore have several.
    pub(super) fn adopt_names(&mut self, from: &SearchIndex, volume: VolumeId) -> Vec<u64> {
        let mut several = Vec::new();
        self.change(|index, own| {
            from.for_each_name(volume, &mut |id, parent, name, unicode| {
                if index.has_name(own, id, parent, name) {
                    return;
                }
                let known = index.name_count(own, id) > 0;
                if index.add_name(own, id, parent, name, unicode) && known {
                    several.push(id);
                }
            });
        });
        several
    }

    /// Take over every name of the files with several that `linked`
    /// (`enumerate_linked_names`) reports, for the files this tree already
    /// knows: the enumeration and the walk may both have missed some, when
    /// a file's other names lie outside the indexed roots. Returns the files
    /// that thereby have several names. Files the tree does not know (NTFS's
    /// own, which the enumeration leaves out) are left alone.
    pub(super) fn adopt_links(&mut self, linked: &[NtfsRecord]) -> Vec<u64> {
        let mut several = Vec::new();
        self.change(|index, own| {
            for record in linked {
                let id = record.file_reference_number;
                let parent = record.parent_file_reference_number;
                if index.name_count(own, id) == 0 || index.has_name(own, id, parent, &record.name) {
                    continue;
                }
                if index.add_name(own, id, parent, &record.name, record.name_is_unicode) {
                    several.push(id);
                }
            }
        });
        several
    }

    /// Drop the records at and below directory `id` from the index at
    /// once, keeping what is known of the files: for a directory that moved
    /// to where nothing is indexed.
    pub(super) fn clear_records(&mut self, id: u64) {
        self.change(|index, volume| index.clear_records_under(&[(volume, id)]));
    }

    /// Whether `id` is known under more than one name.
    #[cfg(test)]
    pub(super) fn has_several_names(&self, id: u64) -> bool {
        read_index(&self.index).name_count(self.volume, id) > 1
    }

    /// Remove one name of `id`. The file itself is forgotten with its
    /// last known name. Returns false if the name was not known.
    pub(super) fn remove_link(&mut self, id: u64, parent: u64, name: &str) -> bool {
        let removed = self.change(|index, volume| index.remove_name(volume, id, parent, name));
        if removed {
            self.touch(id);
        }
        removed
    }

    /// Path of one name: its directory's path plus the name.
    pub(super) fn link_path(
        &mut self,
        link: &Link,
        volume: &Path,
    ) -> std::result::Result<PathBuf, Unplaced> {
        if !link.unicode {
            return Err(Unplaced::NonUnicode);
        }
        Ok(self.resolve(link.parent, volume)?.join(&*link.name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::state::new_index_cell;
    use compass_windows::NtfsRecord;
    use std::sync::Arc;

    fn record(id: u64, parent: u64, name: &str, attributes: u32) -> NtfsRecord {
        NtfsRecord {
            file_reference_number: id,
            parent_file_reference_number: parent,
            name: name.into(),
            name_is_unicode: true,
            attributes,
        }
    }

    /// The tree a snapshot makes, the name-only entries indexed for it and
    /// the number of non-Unicode names skipped.
    fn from_snapshot(snapshot: VolumeSnapshot) -> (VolumeTree, Vec<Entry>, usize) {
        let (root, root_id) = (
            snapshot.volume_root.clone(),
            snapshot.root_file_reference_number,
        );
        let mut index = SearchIndex::default();
        let (_, skipped) = index_snapshot(&mut index, snapshot, |_| true, true);
        let entries = index.active_entries().collect();
        let tree = VolumeTree::in_index(new_index_cell(index), root, root_id);
        (tree, entries, skipped)
    }

    #[test]
    fn volume_tree_derives_paths_and_rejects_orphans_and_cycles() {
        let snapshot = VolumeSnapshot {
            volume_root: PathBuf::from("C:\\"),
            root_file_reference_number: 5,
            records: vec![
                record(10, 5, "docs", attribute::DIRECTORY),
                record(11, 10, "a.txt", attribute::ARCHIVE),
                record(12, 99, "orphan.txt", 0),
                record(20, 21, "loop-a", attribute::DIRECTORY),
                record(21, 20, "loop-b", attribute::DIRECTORY),
            ],
        };
        let (mut tree, mut entries, skipped) = from_snapshot(snapshot);
        entries.sort_by(|left, right| left.path.cmp(&right.path));
        let paths: Vec<_> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(paths, vec!["C:\\docs", "C:\\docs\\a.txt"]);
        assert_eq!(skipped, 0);
        assert!(entries[0].is_dir && !entries[1].is_dir);
        assert!(tree.known_path(20).is_none() && tree.known_path(21).is_none());
        assert!(matches!(tree.path_of(12), Err(Unresolved::Missing(99))));

        // Renaming a directory is one update; descendants follow automatically.
        tree.insert(10, 5, "papers", true);
        assert_eq!(
            tree.path_of(11).ok(),
            Some(PathBuf::from("C:\\papers\\a.txt"))
        );
    }

    #[test]
    fn links_can_be_added_removed_and_promoted() {
        let mut tree = VolumeTree::new(PathBuf::from("C:\\"), 5);
        tree.insert(10, 5, "one", true);
        tree.insert(11, 5, "two", true);
        assert!(tree.add_link(30, Link::new(10, "a.txt", true)));
        assert!(!tree.add_link(30, Link::new(10, "a.txt", true)));
        assert!(tree.add_link(30, Link::new(11, "b.txt", true)));
        assert_eq!(tree.links(30).len(), 2);
        assert!(tree.has_link(30, 11, "b.txt") && !tree.has_link(30, 11, "a.txt"));
        // Removing the first name promotes the other one.
        assert!(tree.remove_link(30, 10, "a.txt"));
        assert_eq!(tree.known_path(30), Some(PathBuf::from("C:\\two\\b.txt")));
        assert!(!tree.remove_link(30, 10, "a.txt"));
        // The node goes with its last name.
        assert!(tree.remove_link(30, 11, "b.txt"));
        assert!(!tree.contains(30));
        // `insert` leaves exactly one name.
        tree.add_link(31, Link::new(10, "x", true));
        tree.add_link(31, Link::new(11, "y", true));
        tree.insert(31, 10, "z", true);
        assert_eq!(tree.links(31), vec![Link::new(10, "z", true)]);
    }

    #[test]
    fn linked_names_are_adopted_only_for_known_files() {
        let mut tree = VolumeTree::new(PathBuf::from("C:\\"), 5);
        tree.insert(10, 5, "one", true);
        tree.insert(11, 5, "two", true);
        tree.add_link(30, Link::new(10, "a.txt", true));
        tree.add_link(31, Link::new(10, "c.txt", true));
        tree.add_link(31, Link::new(11, "d.txt", true));
        let linked = [
            // Known under its first name: gains the second.
            record(30, 10, "a.txt", attribute::ARCHIVE),
            record(30, 11, "b.txt", attribute::ARCHIVE),
            // Already known under both.
            record(31, 10, "c.txt", attribute::ARCHIVE),
            record(31, 11, "d.txt", attribute::ARCHIVE),
            // Unknown to the tree (one of NTFS's own files, say).
            record(40, 10, "e.txt", attribute::ARCHIVE),
            record(40, 11, "f.txt", attribute::ARCHIVE),
        ];
        assert_eq!(tree.adopt_links(&linked), vec![30]);
        assert!(tree.has_link(30, 11, "b.txt") && tree.links(30).len() == 2);
        assert_eq!(tree.links(31).len(), 2);
        assert!(!tree.contains(40));
    }

    #[test]
    fn names_found_on_disk_are_noted_and_second_names_reported() {
        let mut tree = VolumeTree::new(PathBuf::from("C:\\"), 5);
        tree.insert(10, 5, "one", true);
        tree.insert(11, 5, "two", true);
        tree.add_link(30, Link::new(10, "a.dll", true));
        // The name the enumeration gave: nothing new.
        assert!(!tree.note_name(30, 10, "a.dll"));
        assert!(!tree.has_several_names(30));
        // A second name is a hard link, reported once.
        assert!(tree.note_name(30, 11, "a.dll"));
        assert!(!tree.note_name(30, 11, "a.dll"));
        assert!(tree.has_several_names(30));
        assert_eq!(tree.links(30).len(), 2);
        // A file the enumeration did not have gets its first name.
        assert!(!tree.note_name(31, 10, "new.txt"));
        assert_eq!(tree.known_path(31), Some(PathBuf::from("C:\\one\\new.txt")));
        assert!(tree.note_name(31, 11, "new-too.txt"));
    }

    #[test]
    fn walked_entries_are_indexed_and_named_in_one_step() {
        let entry = |path: &str, is_dir: bool| Entry {
            path: path.into(),
            name: path.rsplit('\\').next().unwrap().into(),
            size: Some(1),
            created: None,
            modified: None,
            is_dir,
            attributes: 0,
        };
        let file = |id, parent| Some(FileRef { id, parent });
        let mut tree = VolumeTree::new(PathBuf::from("C:\\"), 5);
        assert!(!tree.index_walked(entry("C:\\one", true), file(10, 5)));
        assert!(!tree.index_walked(entry("C:\\one\\a.txt", false), file(30, 10)));
        assert!(
            tree.index_walked(entry("C:\\one\\b.txt", false), file(30, 10)),
            "a second name"
        );
        assert!(!tree.index_walked(entry("C:\\one\\no-id.txt", false), None));
        assert_eq!(
            tree.links(30),
            vec![Link::new(10, "a.txt", true), Link::new(10, "b.txt", true)]
        );
        assert_eq!(tree.known_path(10), Some(PathBuf::from("C:\\one")));
        assert_eq!(read_index(&tree.index).len(), 4);

        // A moved directory takes its records along; they can be dropped
        // without forgetting the files.
        tree.insert(11, 5, "two", true);
        tree.insert(10, 11, "one", true);
        assert!(read_index(&tree.index).contains_path("C:\\two\\one\\a.txt"));
        tree.clear_records(10);
        assert_eq!(read_index(&tree.index).len(), 0);
        assert_eq!(
            tree.known_path(30),
            Some(PathBuf::from("C:\\two\\one\\a.txt"))
        );
    }

    #[test]
    fn changes_are_tracked_once_asked_for_and_a_tree_restores_from_its_names() {
        let mut tree = VolumeTree::new(PathBuf::from("C:\\"), 5);
        tree.insert(10, 5, "one", true);
        tree.insert(11, 5, "two", true);
        tree.add_link(30, Link::new(10, "a.txt", true));
        tree.add_link(30, Link::new(11, "b.txt", true));
        tree.add_link(31, Link::new(10, "\u{FFFD}.bin", false));
        // Built by a scan: saved whole, so nothing is tracked yet.
        assert!(!tree.has_changes() && tree.take_changes().is_empty());

        let restore = |tree: &VolumeTree| {
            let mut names: Vec<(u64, FileName)> = Vec::new();
            tree.for_each_name(&mut |id, parent, name, unicode| {
                names.push((
                    id,
                    FileName {
                        parent,
                        name: name.into(),
                        unicode,
                    },
                ));
            });
            // Saved in ID order, which is not parents first.
            names.reverse();
            VolumeTree::restore(
                new_index_cell(SearchIndex::default()),
                PathBuf::from("C:\\"),
                tree.root_id(),
                |restore| {
                    for (id, name) in names {
                        restore(id, name);
                    }
                    Ok::<bool, ()>(true)
                },
            )
            .unwrap()
            .unwrap()
        };
        let restored = restore(&tree);
        for id in [10, 11, 31, 99] {
            assert_eq!(restored.links(id), tree.links(id), "names of {id}");
        }
        let mut both = (restored.links(30), tree.links(30));
        both.0.sort_by(|left, right| left.name.cmp(&right.name));
        both.1.sort_by(|left, right| left.name.cmp(&right.name));
        assert_eq!(both.0, both.1);
        assert_eq!(both.0.len(), 2);
        assert_eq!(restored.known_path(11), Some(PathBuf::from("C:\\two")));
        // An interrupted load yields no tree.
        let interrupted = VolumeTree::restore(
            new_index_cell(SearchIndex::default()),
            PathBuf::from("C:\\"),
            5,
            |_| Ok::<bool, ()>(false),
        );
        assert!(interrupted.unwrap().is_none());

        tree.track_changes();
        let changed = |tree: &mut VolumeTree| {
            let mut changes = tree.take_changes();
            changes.sort_by_key(|(id, _)| *id);
            changes
                .into_iter()
                .map(|(id, names)| (id, names.len()))
                .collect::<Vec<_>>()
        };
        // Repeating what the tree already has changes nothing.
        tree.insert(10, 5, "one", true);
        assert!(!tree.add_link(30, Link::new(10, "a.txt", true)));
        assert!(!tree.remove_link(30, 10, "missing.txt"));
        assert!(!tree.has_changes());
        // A rename, a removed name, a new file and a forgotten one.
        tree.insert(10, 5, "uno", true);
        assert!(tree.remove_link(30, 11, "b.txt"));
        assert!(!tree.note_name(32, 11, "new.txt"));
        tree.remove(31);
        assert!(tree.has_changes());
        assert_eq!(changed(&mut tree), vec![(10, 1), (30, 1), (31, 0), (32, 1)]);
        // Handed over once.
        assert!(!tree.has_changes() && tree.take_changes().is_empty());
        // The first name going leaves another, which is also a change.
        tree.add_link(30, Link::new(11, "c.txt", true));
        assert!(tree.remove_link(30, 10, "a.txt"));
        assert_eq!(changed(&mut tree), vec![(30, 1)]);
        assert_eq!(
            restore(&tree).known_path(30),
            Some(PathBuf::from("C:\\two\\c.txt"))
        );
        // A name taken by another file (the two differ only in case) is a
        // change to the file that lost it.
        tree.add_link(40, Link::new(11, "C.TXT", true));
        assert_eq!(changed(&mut tree), vec![(30, 0), (40, 1)]);
    }

    #[test]
    fn a_restored_tree_shares_the_nodes_of_the_records_already_loaded() {
        let entry = |path: &str| Entry {
            path: path.into(),
            name: path.rsplit('\\').next().unwrap().into(),
            size: Some(1),
            created: None,
            modified: None,
            is_dir: false,
            attributes: 0,
        };
        let index = new_index_cell(SearchIndex::new(vec![
            entry("C:\\one\\a.txt"),
            entry("C:\\one\\deep\\b.txt"),
        ]));
        let nodes = read_index(&index).memory_report().nodes;
        let names = [
            (31u64, 20u64, "b.txt"),
            (30, 10, "a.txt"),
            (20, 10, "deep"),
            (10, 5, "one"),
            (40, 5, "outside-the-index"),
        ];
        let mut tree =
            VolumeTree::restore(Arc::clone(&index), PathBuf::from("C:\\"), 5, |restore| {
                for (id, parent, name) in names {
                    restore(
                        id,
                        FileName {
                            parent,
                            name: name.into(),
                            unicode: true,
                        },
                    );
                }
                Ok::<bool, ()>(true)
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            tree.known_path(31),
            Some(PathBuf::from("C:\\one\\deep\\b.txt"))
        );
        // Only the file that has no record needed a node of its own.
        assert_eq!(read_index(&index).memory_report().nodes, nodes + 1);
        // The journal renames a directory: the records follow at once.
        tree.insert(10, 5, "uno", true);
        assert!(read_index(&index).contains_path("C:\\uno\\deep\\b.txt"));
        assert!(!read_index(&index).contains_path("C:\\one\\a.txt"));
    }

    #[test]
    fn a_tree_copied_into_another_index_knows_the_same_and_tracks_the_same() {
        let entry = |path: &str| Entry {
            path: path.into(),
            name: path.rsplit('\\').next().unwrap().into(),
            size: Some(1),
            created: None,
            modified: None,
            is_dir: false,
            attributes: 0,
        };
        let records = || vec![entry("C:\\one\\a.txt"), entry("C:\\two\\b.txt")];
        let mut tree = VolumeTree::in_index(
            new_index_cell(SearchIndex::new(records())),
            PathBuf::from("C:\\"),
            5,
        );
        tree.insert(10, 5, "one", true);
        tree.insert(11, 5, "two", true);
        tree.add_link(30, Link::new(10, "a.txt", true));
        // A hard link, and a name outside what is indexed.
        tree.add_link(30, Link::new(11, "b.txt", true));
        tree.add_link(40, Link::new(10, "\u{FFFD}.bin", false));
        tree.track_changes();
        tree.insert(12, 5, "new", true);

        let index = new_index_cell(SearchIndex::new(records()));
        let nodes = read_index(&index).memory_report().nodes;
        let mut copy = tree.copy_into(Arc::clone(&index), || true).unwrap();
        for id in [10, 11, 12, 30, 40] {
            assert_eq!(copy.links(id), tree.links(id), "names of {id}");
        }
        assert_eq!(copy.known_path(30), Some(PathBuf::from("C:\\one\\a.txt")));
        // The records' nodes are the copy's: only the names without a
        // record (`new`, the non-Unicode one) needed nodes.
        assert_eq!(read_index(&index).memory_report().nodes, nodes + 2);
        // Changes not yet saved are still to be saved, and the copy goes on
        // tracking its own.
        copy.insert(10, 5, "uno", true);
        let mut changes: Vec<u64> = copy.take_changes().into_iter().map(|(id, _)| id).collect();
        changes.sort_unstable();
        assert_eq!(changes, [10, 12]);
        assert!(read_index(&index).contains_path("C:\\uno\\a.txt"));
        // The original is untouched.
        assert_eq!(tree.known_path(30), Some(PathBuf::from("C:\\one\\a.txt")));

        // A stop while the names are collected adds none of them.
        for id in 100..5_100 {
            tree.insert(id, 5, &format!("{id}"), true);
        }
        let index = new_index_cell(SearchIndex::new(records()));
        let nodes = read_index(&index).memory_report().nodes;
        let mut asked = 0;
        let stopped = tree.copy_into(Arc::clone(&index), || {
            asked += 1;
            false
        });
        assert!(stopped.is_none());
        assert_eq!(asked, 1);
        assert_eq!(read_index(&index).memory_report().nodes, nodes);
    }

    #[test]
    fn renaming_a_node_many_times_does_not_grow_the_index_without_bound() {
        let mut tree = VolumeTree::new(PathBuf::from("C:\\"), 5);
        tree.insert(10, 5, "docs", true);
        tree.add_link(11, Link::new(10, "kept.txt", true));
        let long = "x".repeat(700);
        for round in 0..10_000u32 {
            tree.insert(12, 10, &format!("{round}{long}"), true);
            // What a batch of journal records ends with.
            write_index(&tree.index).apply_changes(Vec::new(), &[]);
        }
        // 7 MB was written; compaction bounds the names by the garbage it
        // tolerates (about as much as the live names, or 1 MiB).
        let names = read_index(&tree.index).memory_report().names;
        assert!(names <= 3 << 20, "{names} bytes");
        assert_eq!(
            tree.known_path(11),
            Some(PathBuf::from("C:\\docs\\kept.txt"))
        );
        assert_eq!(
            tree.known_path(12),
            Some(PathBuf::from(format!("C:\\docs\\9999{long}")))
        );
        tree.remove(12);
        assert!(!tree.contains(12));
    }

    #[test]
    fn a_snapshot_reporting_several_names_keeps_them_all() {
        let snapshot = VolumeSnapshot {
            volume_root: PathBuf::from("C:\\"),
            root_file_reference_number: 5,
            records: vec![
                record(10, 5, "one", attribute::DIRECTORY),
                record(11, 5, "two", attribute::DIRECTORY),
                record(30, 10, "a.dll", 0),
                record(30, 11, "a.dll", 0),
            ],
        };
        let (tree, mut entries, _) = from_snapshot(snapshot);
        entries.sort_by(|left, right| left.path.cmp(&right.path));
        let paths: Vec<_> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(
            paths,
            vec!["C:\\one", "C:\\one\\a.dll", "C:\\two", "C:\\two\\a.dll"]
        );
        assert_eq!(tree.links(30).len(), 2);
    }

    #[test]
    fn non_unicode_names_are_skipped_when_building_the_tree() {
        let mut bad = record(10, 5, "\u{FFFD}dir", attribute::DIRECTORY);
        bad.name_is_unicode = false;
        let snapshot = VolumeSnapshot {
            volume_root: PathBuf::from("C:\\"),
            root_file_reference_number: 5,
            records: vec![
                bad,
                record(11, 10, "inside.txt", 0),
                record(12, 5, "fine.txt", 0),
            ],
        };
        let (tree, entries, skipped) = from_snapshot(snapshot);
        let paths: Vec<_> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(paths, vec!["C:\\fine.txt"]);
        assert_eq!(skipped, 1);
        assert!(matches!(tree.path_of(11), Err(Unresolved::NonUnicode)));
    }
}
