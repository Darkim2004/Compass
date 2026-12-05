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
mod tests;
