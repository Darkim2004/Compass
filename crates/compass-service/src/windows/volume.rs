use super::state::{read_index, write_index, IndexCell};
use compass_core::{attribute, Entry, FileName, NameVisitor, NoPath, SearchIndex, VolumeId};
use compass_windows::{path_from_file_reference, FileRef, NtfsRecord, VolumeSnapshot};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Link {
    pub(super) parent: u64,
    pub(super) name: Box<str>,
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

    pub(super) fn saved(&self) -> FileName {
        FileName {
            parent: self.parent,
            name: self.name.to_string(),
            unicode: self.unicode,
        }
    }

    pub(super) fn from_saved(name: &FileName) -> Self {
        Self::new(name.parent, &name.name, name.unicode)
    }
}

enum Unresolved {
    Missing(u64),
    TooDeep,
    NonUnicode,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Unplaced {
    NonUnicode,
    Unknown,
}

pub(super) struct VolumeTree {
    index: IndexCell,
    volume: VolumeId,
    root: PathBuf,
    root_id: u64,
    changed: Option<HashSet<u64>>,
}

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
    index.take_displaced();
    let mut skipped = 0;
    if !records {
        return (volume, skipped);
    }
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
    #[cfg(test)]
    pub(super) fn new(root: PathBuf, root_id: u64) -> Self {
        Self::in_index(
            super::state::new_index_cell(SearchIndex::default()),
            root,
            root_id,
        )
    }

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

    pub(super) fn with_records(&self, files: Vec<(u64, PathBuf)>) -> Vec<(u64, PathBuf)> {
        let index = read_index(&self.index);
        files
            .into_iter()
            .filter(|(_, path)| index.contains_path(&path.to_string_lossy()))
            .collect()
    }

    #[cfg(test)]
    pub(super) fn index_cell(&self) -> IndexCell {
        std::sync::Arc::clone(&self.index)
    }

    pub(super) fn volume_id(&self) -> VolumeId {
        self.volume
    }

    pub(super) fn restore<E>(
        index: IndexCell,
        root: PathBuf,
        root_id: u64,
        load: impl FnOnce(&mut dyn FnMut(u64, FileName)) -> Result<bool, E>,
    ) -> Result<Option<Self>, E> {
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

    pub(super) fn names_in(&self, index: &SearchIndex, visit: &mut NameVisitor<'_>) {
        index.for_each_name(self.volume, visit);
    }

    #[cfg(test)]
    pub(super) fn for_each_name(&self, visit: &mut NameVisitor<'_>) {
        self.names_in(&read_index(&self.index), visit);
    }

    pub(super) fn track_changes(&mut self) {
        self.changed = Some(HashSet::new());
    }

    pub(super) fn has_changes(&self) -> bool {
        self.changed
            .as_ref()
            .is_some_and(|changed| !changed.is_empty())
    }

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

    pub(super) fn insert(&mut self, id: u64, parent: u64, name: &str, unicode: bool) {
        if self.change(|index, volume| index.set_name(volume, id, parent, name, unicode)) {
            self.touch(id);
        }
    }

    pub(super) fn remove(&mut self, id: u64) {
        self.touch(id);
        self.change(|index, volume| index.remove_file(volume, id));
    }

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

    pub(super) fn add_link(&mut self, id: u64, link: Link) -> bool {
        let added = self.change(|index, volume| {
            index.add_name(volume, id, link.parent, &link.name, link.unicode)
        });
        if added {
            self.touch(id);
        }
        added
    }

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

    pub(super) fn index_walked(&mut self, entry: Entry, file: Option<FileRef>) -> bool {
        let is_dir = entry.is_dir;
        let Some(file) = file else {
            write_index(&self.index).insert(entry);
            return false;
        };
        let second = self.change(|index, volume| index.insert_identified(entry, volume, file.id));
        // Even when not second: the node may come from a name the tree had not seen.
        self.touch(file.id);
        second && !is_dir
    }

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

    pub(super) fn clear_records(&mut self, id: u64) {
        self.change(|index, volume| index.clear_records_under(&[(volume, id)]));
    }

    #[cfg(test)]
    pub(super) fn has_several_names(&self, id: u64) -> bool {
        read_index(&self.index).name_count(self.volume, id) > 1
    }

    pub(super) fn remove_link(&mut self, id: u64, parent: u64, name: &str) -> bool {
        let removed = self.change(|index, volume| index.remove_name(volume, id, parent, name));
        if removed {
            self.touch(id);
        }
        removed
    }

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
