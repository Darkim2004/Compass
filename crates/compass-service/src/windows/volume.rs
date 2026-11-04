//! In-memory namespace of an NTFS volume, keyed by file reference number.

use compass_core::{attribute, Entry};
use compass_windows::{path_from_file_reference, VolumeSnapshot};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Deeper parent chains than this are treated as corrupt (or cyclic).
const MAX_PATH_DEPTH: usize = 1024;

pub(super) struct Node {
    parent: u64,
    name: Box<str>,
    /// False when `name` is a lossy stand-in for a non-Unicode name.
    unicode: bool,
}

pub(super) enum Unresolved {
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

/// Compact namespace of one NTFS volume: each file reference number maps
/// to its parent and name. Paths are derived on demand, so renaming a
/// directory is a single update; metadata lives in the search index.
/// Nodes stay mapped until a delete record arrives, even when their
/// metadata cannot be read, so later records under them still resolve.
pub(super) struct VolumeTree {
    root: PathBuf,
    root_id: u64,
    pub(super) nodes: HashMap<u64, Node>,
    /// Paths of directories missing from `nodes`, resolved by file ID.
    anchors: HashMap<u64, PathBuf>,
}

impl VolumeTree {
    pub(super) fn new(root: PathBuf, root_id: u64) -> Self {
        Self {
            root,
            root_id,
            nodes: HashMap::new(),
            anchors: HashMap::new(),
        }
    }

    /// Build the tree. Returns name-only entries for in-scope paths and
    /// the number of in-scope non-Unicode names skipped (each with its
    /// contents).
    pub(super) fn from_snapshot(
        snapshot: VolumeSnapshot,
        mut in_scope: impl FnMut(&Path) -> bool,
    ) -> (Self, Vec<Entry>, usize) {
        let mut tree = Self::new(snapshot.volume_root, snapshot.root_file_reference_number);
        tree.nodes.reserve(snapshot.records.len());
        let mut attributes = Vec::with_capacity(snapshot.records.len());
        for record in snapshot.records {
            attributes.push((record.file_reference_number, record.attributes));
            tree.nodes.insert(
                record.file_reference_number,
                Node {
                    parent: record.parent_file_reference_number,
                    name: record.name.into_boxed_str(),
                    unicode: record.name_is_unicode,
                },
            );
        }
        let mut directories = HashMap::new();
        let mut entries = Vec::new();
        let mut skipped = 0;
        for (id, attributes) in attributes {
            if id == tree.root_id {
                continue;
            }
            let node = &tree.nodes[&id];
            let Some(path) = tree
                .cached_directory_path(node.parent, &mut directories)
                .map(|parent| parent.join(&*node.name))
            else {
                continue;
            };
            if !in_scope(&path) {
                continue;
            }
            if !node.unicode {
                skipped += 1;
                continue;
            }
            entries.push(Entry {
                path: path.to_string_lossy().into_owned(),
                name: node.name.to_string(),
                // USN timestamps describe journal events, not file
                // modification times. Metadata is enriched separately.
                size: None,
                created: None,
                modified: None,
                is_dir: attributes & attribute::DIRECTORY != 0,
                attributes,
            });
        }
        (tree, entries, skipped)
    }

    /// Path of a directory, memoized for bulk resolution during seeding.
    /// Directories below a non-Unicode name have no path.
    fn cached_directory_path(
        &self,
        id: u64,
        cache: &mut HashMap<u64, Option<PathBuf>>,
    ) -> Option<PathBuf> {
        let mut chain = Vec::new();
        let mut current = id;
        let mut path = loop {
            if current == self.root_id {
                break Some(self.root.clone());
            }
            if let Some(cached) = cache.get(&current) {
                break cached.clone();
            }
            if chain.len() >= MAX_PATH_DEPTH {
                break None;
            }
            match self.nodes.get(&current) {
                Some(node) if node.unicode => {
                    chain.push(current);
                    current = node.parent;
                }
                _ => break None,
            }
        };
        for id in chain.into_iter().rev() {
            path = path.map(|parent| parent.join(&*self.nodes[&id].name));
            cache.insert(id, path.clone());
        }
        path
    }

    pub(super) fn path_of(&self, id: u64) -> std::result::Result<PathBuf, Unresolved> {
        let mut names = Vec::new();
        let mut current = id;
        let mut path = loop {
            if current == self.root_id {
                break self.root.clone();
            }
            if let Some(node) = self.nodes.get(&current) {
                if !node.unicode {
                    return Err(Unresolved::NonUnicode);
                }
                if names.len() >= MAX_PATH_DEPTH {
                    return Err(Unresolved::TooDeep);
                }
                names.push(&*node.name);
                current = node.parent;
                continue;
            }
            if let Some(anchor) = self.anchors.get(&current) {
                break anchor.clone();
            }
            return Err(Unresolved::Missing(current));
        };
        for name in names.into_iter().rev() {
            path.push(name);
        }
        Ok(path)
    }

    /// Like `path_of`, but asks the file system for the path of an
    /// unknown ancestor (for example a system directory absent from the
    /// enumeration) and remembers it.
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
                    self.anchors.insert(missing, path);
                }
                Err(Unresolved::TooDeep) => return Err(Unplaced::Unknown),
                Err(Unresolved::NonUnicode) => return Err(Unplaced::NonUnicode),
            }
        }
        Err(Unplaced::Unknown)
    }

    pub(super) fn insert(&mut self, id: u64, parent: u64, name: &str, unicode: bool) {
        self.anchors.remove(&id);
        self.nodes.insert(
            id,
            Node {
                parent,
                name: name.into(),
                unicode,
            },
        );
    }

    pub(super) fn remove(&mut self, id: u64) {
        self.nodes.remove(&id);
        self.anchors.remove(&id);
    }
}
