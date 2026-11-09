//! In-memory namespace of an NTFS volume, keyed by file reference number.

use compass_core::{attribute, Entry};
use compass_windows::{path_from_file_reference, VolumeSnapshot};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Deeper parent chains than this are treated as corrupt (or cyclic).
const MAX_PATH_DEPTH: usize = 1024;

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

    fn is(&self, parent: u64, name: &str) -> bool {
        self.parent == parent && &*self.name == name
    }
}

/// The first known name of a file, stored compactly: the name itself lives
/// in the tree's shared arena, so a node is not a separate allocation.
#[derive(Clone, Copy, Debug)]
struct Node {
    parent: u64,
    name_start: u32,
    /// NTFS names are at most 255 UTF-16 units, so 765 UTF-8 bytes.
    name_len: u16,
    unicode: bool,
}

/// Arena space freed by removed or renamed nodes is reclaimed once it is
/// at least this large and half the arena.
const MIN_NAME_GARBAGE: usize = 1 << 20;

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

/// Compact namespace of one NTFS volume: each file reference number maps
/// to its parent and name. Paths are derived on demand, so renaming a
/// directory is a single update; metadata lives in the search index.
/// Nodes stay mapped until a delete record arrives, even when their
/// metadata cannot be read, so later records under them still resolve.
///
/// A file with hard links has several names. The first known one lives in
/// `nodes`; the others, which few files have, in `extra_links`, so the
/// common case costs nothing extra. MFT enumeration reports one name per
/// file, so the others are learned from journal records as they appear.
pub(super) struct VolumeTree {
    root: PathBuf,
    root_id: u64,
    nodes: HashMap<u64, Node>,
    /// The names of `nodes`, end to end.
    names: String,
    /// Bytes of `names` no node refers to any more.
    name_garbage: usize,
    extra_links: HashMap<u64, Vec<Link>>,
    /// Paths of directories missing from `nodes`, resolved by file ID.
    anchors: HashMap<u64, PathBuf>,
}

impl VolumeTree {
    pub(super) fn new(root: PathBuf, root_id: u64) -> Self {
        Self {
            root,
            root_id,
            nodes: HashMap::new(),
            names: String::new(),
            name_garbage: 0,
            extra_links: HashMap::new(),
            anchors: HashMap::new(),
        }
    }

    fn name<'a>(&'a self, node: &Node) -> &'a str {
        let start = node.name_start as usize;
        &self.names[start..start + usize::from(node.name_len)]
    }

    fn link_of(&self, node: &Node) -> Link {
        Link::new(node.parent, self.name(node), node.unicode)
    }

    fn node_is(&self, node: &Node, parent: u64, name: &str) -> bool {
        node.parent == parent && self.name(node) == name
    }

    /// Make `link` the first known name of `id`, replacing any previous one.
    fn set_node(&mut self, id: u64, link: &Link) {
        let node = Node {
            parent: link.parent,
            name_start: u32::try_from(self.names.len()).expect("volume tree names exceed 4 GiB"),
            name_len: u16::try_from(link.name.len())
                .expect("NTFS names are at most 765 UTF-8 bytes"),
            unicode: link.unicode,
        };
        self.names.push_str(&link.name);
        if let Some(old) = self.nodes.insert(id, node) {
            self.release(old);
        }
    }

    fn drop_node(&mut self, id: u64) {
        if let Some(node) = self.nodes.remove(&id) {
            self.release(node);
        }
    }

    /// Account for a node's name leaving the arena, compacting it once
    /// enough is unused. A rewritten node keeps its name readable until
    /// the next compaction, which happens only here.
    fn release(&mut self, node: Node) {
        self.name_garbage += usize::from(node.name_len);
        if self.name_garbage >= MIN_NAME_GARBAGE && self.name_garbage * 2 >= self.names.len() {
            let mut names = String::with_capacity(self.names.len() - self.name_garbage);
            for node in self.nodes.values_mut() {
                let start = node.name_start as usize;
                let name = &self.names[start..start + usize::from(node.name_len)];
                node.name_start = names.len() as u32;
                names.push_str(name);
            }
            self.names = names;
            self.name_garbage = 0;
        }
    }

    /// Build the tree. Returns name-only entries for in-scope paths and
    /// the number of in-scope non-Unicode names skipped (each with its
    /// contents). A file reported under several names gets one entry per
    /// name.
    /// Build the tree and collect the name-only entries; see
    /// rom_snapshot_into.
    pub(super) fn from_snapshot(
        snapshot: VolumeSnapshot,
        in_scope: impl FnMut(&Path) -> bool,
    ) -> (Self, Vec<Entry>, usize) {
        let mut entries = Vec::new();
        let (tree, skipped) =
            Self::from_snapshot_into(snapshot, in_scope, |entry| entries.push(entry));
        (tree, entries, skipped)
    }

    /// Build the tree, handing a name-only entry for each in-scope path to
    /// `emit` (a file reported under several names gets one per name).
    /// Returns the tree and the number of in-scope non-Unicode names
    /// skipped (each with its contents).
    pub(super) fn from_snapshot_into(
        snapshot: VolumeSnapshot,
        mut in_scope: impl FnMut(&Path) -> bool,
        mut emit: impl FnMut(Entry),
    ) -> (Self, usize) {
        let mut tree = Self::new(snapshot.volume_root, snapshot.root_file_reference_number);
        tree.nodes.reserve(snapshot.records.len());
        let mut placed = Vec::with_capacity(snapshot.records.len());
        for record in snapshot.records {
            let link = Link {
                parent: record.parent_file_reference_number,
                name: record.name.into_boxed_str(),
                unicode: record.name_is_unicode,
            };
            tree.add_link_ref(record.file_reference_number, &link);
            placed.push((record.file_reference_number, link, record.attributes));
        }
        let mut directories = HashMap::new();
        let mut skipped = 0;
        for (id, link, attributes) in placed {
            if id == tree.root_id {
                continue;
            }
            let Some(path) = tree
                .cached_directory_path(link.parent, &mut directories)
                .map(|parent| parent.join(&*link.name))
            else {
                continue;
            };
            if !in_scope(&path) {
                continue;
            }
            if !link.unicode {
                skipped += 1;
                continue;
            }
            emit(Entry {
                path: path.to_string_lossy().into_owned(),
                name: link.name.into_string(),
                // USN timestamps describe journal events, not file
                // modification times. Metadata is enriched separately.
                size: None,
                created: None,
                modified: None,
                is_dir: attributes & attribute::DIRECTORY != 0,
                attributes,
            });
        }
        (tree, skipped)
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
            path = path.map(|parent| parent.join(self.name(&self.nodes[&id])));
            cache.insert(id, path.clone());
        }
        path
    }

    /// The path of `id` if every ancestor is known and named in Unicode.
    pub(super) fn known_path(&self, id: u64) -> Option<PathBuf> {
        self.path_of(id).ok()
    }

    #[cfg(test)]
    pub(super) fn contains(&self, id: u64) -> bool {
        self.nodes.contains_key(&id)
    }

    fn path_of(&self, id: u64) -> std::result::Result<PathBuf, Unresolved> {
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
                names.push(self.name(node));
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

    /// Approximate heap bytes, and the counts behind them, for analysis:
    /// `(bytes, nodes, nodes with extra names, extra names)`.
    #[cfg(test)]
    pub(super) fn memory_estimate(&self) -> (usize, usize, usize, usize) {
        use std::mem::size_of;
        let mut bytes = self.nodes.capacity() * (size_of::<(u64, Node)>() + 1)
            + self.names.capacity()
            + self.extra_links.capacity() * (size_of::<(u64, Vec<Link>)>() + 1)
            + self.anchors.capacity() * (size_of::<(u64, PathBuf)>() + 1);
        let mut extra = 0;
        for links in self.extra_links.values() {
            extra += links.len();
            bytes += links.capacity() * size_of::<Link>();
            bytes += links.iter().map(|link| link.name.len()).sum::<usize>();
        }
        (bytes, self.nodes.len(), self.extra_links.len(), extra)
    }

    /// Give `id` exactly one name, dropping any others. Used for
    /// directories, which cannot have hard links.
    pub(super) fn insert(&mut self, id: u64, parent: u64, name: &str, unicode: bool) {
        self.anchors.remove(&id);
        self.extra_links.remove(&id);
        self.set_node(id, &Link::new(parent, name, unicode));
    }

    /// Forget `id` and all its names.
    pub(super) fn remove(&mut self, id: u64) {
        self.drop_node(id);
        self.extra_links.remove(&id);
        self.anchors.remove(&id);
    }

    /// Every known name of `id`, first known first.
    pub(super) fn links(&self, id: u64) -> Vec<Link> {
        let mut links: Vec<Link> = self
            .nodes
            .get(&id)
            .map(|node| self.link_of(node))
            .into_iter()
            .collect();
        if let Some(extra) = self.extra_links.get(&id) {
            links.extend(extra.iter().cloned());
        }
        links
    }

    pub(super) fn has_link(&self, id: u64, parent: u64, name: &str) -> bool {
        self.nodes
            .get(&id)
            .is_some_and(|node| self.node_is(node, parent, name))
            || self
                .extra_links
                .get(&id)
                .is_some_and(|extra| extra.iter().any(|link| link.is(parent, name)))
    }

    /// Add a name to `id`, keeping its others. Returns false if it was
    /// already known.
    pub(super) fn add_link(&mut self, id: u64, link: Link) -> bool {
        if self.has_link(id, link.parent, &link.name) {
            return false;
        }
        self.anchors.remove(&id);
        if self.nodes.contains_key(&id) {
            self.extra_links.entry(id).or_default().push(link);
        } else {
            self.set_node(id, &link);
        }
        true
    }

    /// `add_link` without giving up `link`; its name is copied into the
    /// arena, or cloned in the rare case that it is an extra name.
    fn add_link_ref(&mut self, id: u64, link: &Link) -> bool {
        if self.nodes.contains_key(&id) {
            self.add_link(id, link.clone())
        } else {
            self.anchors.remove(&id);
            self.set_node(id, link);
            true
        }
    }

    /// Remove one name of `id`. The node itself goes when its last known
    /// name does. Returns false if the name was not known.
    pub(super) fn remove_link(&mut self, id: u64, parent: u64, name: &str) -> bool {
        if let Some(extra) = self.extra_links.get_mut(&id) {
            if let Some(index) = extra.iter().position(|link| link.is(parent, name)) {
                extra.swap_remove(index);
                if extra.is_empty() {
                    self.extra_links.remove(&id);
                }
                return true;
            }
        }
        if !self
            .nodes
            .get(&id)
            .is_some_and(|node| self.node_is(node, parent, name))
        {
            return false;
        }
        match self.extra_links.get_mut(&id).and_then(Vec::pop) {
            Some(promoted) => {
                if self.extra_links.get(&id).is_some_and(Vec::is_empty) {
                    self.extra_links.remove(&id);
                }
                self.set_node(id, &promoted);
            }
            None => self.remove(id),
        }
        true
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
    use compass_windows::NtfsRecord;

    fn record(id: u64, parent: u64, name: &str, attributes: u32) -> NtfsRecord {
        NtfsRecord {
            file_reference_number: id,
            parent_file_reference_number: parent,
            name: name.into(),
            name_is_unicode: true,
            attributes,
        }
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
        let (mut tree, mut entries, skipped) = VolumeTree::from_snapshot(snapshot, |_| true);
        entries.sort_by(|left, right| left.path.cmp(&right.path));
        let paths: Vec<_> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(paths, vec!["C:\\docs", "C:\\docs\\a.txt"]);
        assert_eq!(skipped, 0);
        assert!(entries[0].is_dir && !entries[1].is_dir);
        assert!(matches!(tree.path_of(20), Err(Unresolved::TooDeep)));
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
    fn freed_names_are_reclaimed_without_changing_any_path() {
        let mut tree = VolumeTree::new(PathBuf::from("C:\\"), 5);
        tree.insert(10, 5, "docs", true);
        tree.add_link(11, Link::new(10, "kept.txt", true));
        let long = "x".repeat(700);
        for round in 0..10_000u32 {
            tree.insert(12, 10, &format!("{round}{long}"), true);
        }
        // 7 MB was written; compaction bounds the arena by the garbage it
        // tolerates (about as much as the live names, or 1 MiB).
        assert!(
            tree.names.len() <= 2 * MIN_NAME_GARBAGE + 4_096,
            "{} bytes",
            tree.names.len()
        );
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
        let (tree, mut entries, _) = VolumeTree::from_snapshot(snapshot, |_| true);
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
        let (tree, entries, skipped) = VolumeTree::from_snapshot(snapshot, |_| true);
        let paths: Vec<_> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(paths, vec!["C:\\fine.txt"]);
        assert_eq!(skipped, 1);
        assert!(matches!(tree.path_of(11), Err(Unresolved::NonUnicode)));
    }
}
