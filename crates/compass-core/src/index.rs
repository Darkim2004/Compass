use crate::matcher::stem_signature;
use crate::query::name_keys;
use crate::{fold, fold_chars, fold_eq, Access, Entry, PathRule};
use hashbrown::hash_map::DefaultHashBuilder;
use hashbrown::HashTable;
use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasher, Hasher};

mod census;
mod crew;
mod files;
mod linked;
mod lists;
mod search;
mod sight;

pub use census::Census;
use lists::PostingLists;
pub use sight::{Sight, Way};

const NONE: u32 = u32::MAX;
const UNKNOWN_CELL: u32 = u32::MAX;
const WIDE_CELL: u32 = u32::MAX - 1;

const BACKSLASH: u16 = 1 << 0;
const TRAILING_SLASH: u16 = 1 << 1;
const TRAILING_BACKSLASH: u16 = 1 << 2;
const DIRECTORY: u16 = 1 << 3;
const DEAD: u16 = 1 << 4;
const ODD_NAME: u16 = 1 << 5;
const UNPLACED: u16 = 1 << 6;

const NO_FILE: u64 = 0;

const MAX_NAME: usize = u16::MAX as usize;

const MAX_DEPTH: usize = 1024;

const MIN_GARBAGE: usize = 256;

const MIN_NAME_GARBAGE: usize = 1 << 20;

#[derive(Clone, Copy, Debug)]
struct Node {
    parent: u32,
    name_start: u32,
    slot: u32,
    children: u32,
    next_name: u32,
    name_len: u16,
    flags: u16,
    file: u64,
}

const _: () = assert!(std::mem::size_of::<Node>() == 32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VolumeId(u32);

struct Volume {
    root: u32,
    root_text: Box<str>,
    backslash: bool,
    ids: HashTable<u32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub files: usize,
    pub folders: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoPath {
    Unknown(u64),
    Broken,
}

#[derive(Clone, Copy, Debug)]
struct Cell(u32);

impl Cell {
    fn new<T: TryInto<u32>>(value: Option<T>) -> Self {
        match value.map(TryInto::try_into) {
            None => Self(UNKNOWN_CELL),
            Some(Ok(value)) if value < WIDE_CELL => Self(value),
            Some(_) => Self(WIDE_CELL),
        }
    }

    fn is_wide(self) -> bool {
        self.0 == WIDE_CELL
    }

    fn get<T: From<u32>>(self, wide: impl FnOnce() -> Option<T>) -> Option<T> {
        match self.0 {
            UNKNOWN_CELL => None,
            WIDE_CELL => wide(),
            value => Some(T::from(value)),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Slot {
    node: u32,
    attributes: u32,
    size: Cell,
    created: Cell,
    modified: Cell,
}

const _: () = assert!(std::mem::size_of::<Slot>() == 20);

impl Slot {
    fn of(node: u32, entry: &Entry) -> (Self, Option<Wide>) {
        let slot = Self {
            node,
            attributes: entry.attributes,
            size: Cell::new(entry.size),
            created: Cell::new(entry.created),
            modified: Cell::new(entry.modified),
        };
        let wide = slot.is_wide().then(|| Wide {
            size: entry.size.unwrap_or_default(),
            created: entry.created.unwrap_or_default(),
            modified: entry.modified.unwrap_or_default(),
        });
        (slot, wide)
    }

    fn is_wide(&self) -> bool {
        self.size.is_wide() || self.created.is_wide() || self.modified.is_wide()
    }
}

#[derive(Clone, Copy, Debug)]
struct Wide {
    size: u64,
    created: i64,
    modified: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryReport {
    pub entries: usize,
    pub slots: usize,
    pub nodes: usize,
    pub node_structs: usize,
    pub slot_structs: usize,
    pub names: usize,
    pub children: usize,
    pub trigrams: usize,
    pub trigram_count: usize,
    pub trigram_postings: usize,
    pub file_ids: usize,
    pub allocations: usize,
}

impl MemoryReport {
    pub fn total(&self) -> usize {
        self.node_structs
            + self.slot_structs
            + self.names
            + self.children
            + self.trigrams
            + self.file_ids
    }
}

#[derive(Default)]
pub struct SearchIndex {
    rule: PathRule,
    nodes: Vec<Node>,
    slots: Vec<Slot>,
    wide: HashMap<u32, Wide>,
    signatures: Vec<u32>,
    names: String,
    odd_names: HashMap<u32, Box<str>>,
    // In the order of the slots, which is nearly that of the nodes: a view visits them all.
    limited: BTreeMap<u32, Access>,
    children: HashTable<u32>,
    hasher: DefaultHashBuilder,
    trigrams: PostingLists,
    live: usize,
    garbage: usize,
    name_garbage: usize,
    parent_cache: Option<(String, u32)>,
    volumes: Vec<Volume>,
    displaced: Vec<(VolumeId, u64)>,
    hidden: Vec<String>,
}

impl FromIterator<Entry> for SearchIndex {
    fn from_iter<I: IntoIterator<Item = Entry>>(entries: I) -> Self {
        let mut index = Self::default();
        index.extend(entries);
        index.shrink_to_fit();
        index
    }
}

impl Extend<Entry> for SearchIndex {
    fn extend<I: IntoIterator<Item = Entry>>(&mut self, entries: I) {
        let entries = entries.into_iter();
        let additional = entries.size_hint().0;
        make_room(&mut self.slots, additional);
        make_room(&mut self.signatures, additional);
        make_room(&mut self.nodes, additional);
        for entry in entries {
            self.insert(entry);
        }
    }
}

impl SearchIndex {
    pub fn new(entries: Vec<Entry>) -> Self {
        entries.into_iter().collect()
    }

    pub fn with_rule(rule: PathRule) -> Self {
        Self {
            rule,
            ..Self::default()
        }
    }

    pub fn rule(&self) -> PathRule {
        self.rule
    }

    pub fn len(&self) -> usize {
        self.live
    }

    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    pub fn active_entries(&self) -> impl Iterator<Item = Entry> + '_ {
        let mut chain = Vec::new();
        (0..self.slots.len() as u32)
            .filter(|&slot| self.slots[slot as usize].node != NONE)
            .map(move |slot| self.entry(slot, &mut chain))
    }

    pub fn record(&self, path: &str) -> Option<Entry> {
        self.entry_at(self.slot_of(path)?)
    }

    pub fn records_under(&self, paths: &[String]) -> impl Iterator<Item = Entry> + '_ {
        let roots: Vec<u32> = paths
            .iter()
            .filter_map(|path| self.find_node(path))
            // A registered volume root stays once emptied, and is not worth the pass.
            .filter(|&node| {
                node != NONE && {
                    let node = &self.nodes[node as usize];
                    node.slot != NONE || node.children > 0
                }
            })
            .collect();
        let (under, slots) = match roots.is_empty() {
            true => (Vec::new(), 0),
            false => (self.at_or_below(&roots), self.slots.len() as u32),
        };
        let mut chain = Vec::new();
        (0..slots)
            .filter(move |&slot| {
                let node = self.slots[slot as usize].node;
                node != NONE && under.get(node as usize) == Some(&true)
            })
            .map(move |slot| self.entry(slot, &mut chain))
    }

    pub fn count_under(&self, roots: &[String], sight: Option<&Sight>) -> Vec<Counts> {
        const UNKNOWN: u32 = u32::MAX;
        const OUTSIDE: u32 = u32::MAX - 1;
        let marks = roots
            .iter()
            .zip(0..OUTSIDE)
            .filter_map(|(root, at)| Some((self.find_node(root)?, at)))
            .filter(|&(node, _)| node != NONE);
        let owners = self.inherited(marks, UNKNOWN, OUTSIDE);
        let mut counts = vec![Counts::default(); roots.len()];
        for (id, (node, owner)) in self.nodes.iter().zip(owners).enumerate() {
            let is_shown = || sight.is_none_or(|sight| self.shows(id as u32, sight));
            if node.slot == NONE || owner == OUTSIDE || !is_shown() {
                continue;
            }
            let counted = &mut counts[owner as usize];
            if node.flags & DIRECTORY == 0 {
                counted.files += 1;
            } else {
                counted.folders += 1;
            }
        }
        counts
    }

    pub fn contains_path(&self, path: &str) -> bool {
        self.find_node(path)
            .is_some_and(|node| self.nodes[node as usize].slot != NONE)
    }

    pub fn insert(&mut self, entry: Entry) {
        self.insert_at(entry);
    }

    fn insert_at(&mut self, entry: Entry) -> u32 {
        let (node, trailing, last) = self.place(&entry.path);
        self.rename(node, last);
        let (slot, wide) = Slot::of(node, &entry);
        let limits = self.limits_of(entry.is_dir, entry.access);
        let inode = entry.inode;
        let odd = (entry.name != last).then(|| entry.name.into_boxed_str());
        let flags = &mut self.nodes[node as usize].flags;
        *flags &= !(TRAILING_SLASH | TRAILING_BACKSLASH | DIRECTORY | ODD_NAME);
        *flags |= trailing | if entry.is_dir { DIRECTORY } else { 0 };
        if odd.is_some() {
            *flags |= ODD_NAME;
        }

        let existing = self.nodes[node as usize].slot;
        if existing != NONE {
            let same_name = match (self.odd_names.get(&existing), &odd) {
                (None, None) => true,
                (Some(old), Some(new)) => fold_eq(old, new),
                _ => false,
            };
            if same_name {
                let old = std::mem::replace(&mut self.slots[existing as usize], slot);
                match wide {
                    Some(wide) => {
                        self.wide.insert(existing, wide);
                    }
                    None if old.is_wide() => {
                        self.wide.remove(&existing);
                    }
                    None => {}
                }
                if let Some(odd) = odd {
                    self.odd_names.insert(existing, odd);
                }
                match limits {
                    Some(limits) => {
                        self.limited.insert(existing, limits);
                    }
                    None if !self.limited.is_empty() => {
                        self.limited.remove(&existing);
                    }
                    None => {}
                }
                self.keep_inode(node, inode);
                return node;
            }
            self.free_slot(existing);
        }
        self.append_slot(slot, odd, wide, limits);
        self.keep_inode(node, inode);
        node
    }

    // A volume keeps the IDs of its files there, and its tables find them again.
    fn keeps_inodes(&self) -> bool {
        self.rule == PathRule::Exact && self.volumes.is_empty()
    }

    fn keep_inode(&mut self, node: u32, inode: u64) {
        if self.keeps_inodes() {
            self.nodes[node as usize].file = inode;
        }
    }

    // Without what the system says of them, the paths of Windows have nobody to be hidden from.
    fn limits_of(&self, is_dir: bool, access: Access) -> Option<Access> {
        let is_kept = is_dir && self.rule == PathRule::Exact && access != Access::Everyone;
        is_kept.then_some(access)
    }

    fn append_slot(
        &mut self,
        slot: Slot,
        odd: Option<Box<str>>,
        wide: Option<Wide>,
        limits: Option<Access>,
    ) {
        let id = u32::try_from(self.slots.len())
            .ok()
            .filter(|&id| id != NONE)
            .expect("Compass index supports fewer than u32::MAX records");
        make_room(&mut self.slots, 1);
        make_room(&mut self.signatures, 1);
        self.slots.push(slot);
        self.nodes[slot.node as usize].slot = id;
        self.live += 1;
        if let Some(odd) = odd {
            self.odd_names.insert(id, odd);
        }
        if let Some(wide) = wide {
            self.wide.insert(id, wide);
        }
        if let Some(limits) = limits {
            self.limited.insert(id, limits);
        }
        let folded = fold(self.entry_name(id));
        self.signatures.push(stem_signature(&folded));
        for gram in name_keys(&folded) {
            self.trigrams.push(gram, id);
        }
    }

    fn respell(&mut self, slot: u32) {
        let record = self.slots[slot as usize];
        if self.nodes[record.node as usize].flags & ODD_NAME != 0 {
            return;
        }
        let wide = self.wide.get(&slot).copied();
        let limits = self.limited.remove(&slot);
        self.free_slot(slot);
        self.append_slot(record, None, wide, limits);
    }

    pub fn apply_changes(&mut self, upserts: Vec<Entry>, removed_paths: &[String]) {
        self.remove_subtrees(removed_paths);
        self.extend(upserts);
        self.maybe_compact();
    }

    pub fn delete_subtree(&mut self, path: &str) {
        self.remove_subtrees(&[path.to_owned()]);
        self.maybe_compact();
    }

    // Records only: what is below a removed directory's record stays.
    pub fn remove_records(&mut self, paths: &[String]) {
        for path in paths {
            if let Some(slot) = self.slot_of(path) {
                let node = self.slots[slot as usize].node;
                self.free_slot(slot);
                self.prune(node);
            }
        }
        self.maybe_compact();
    }

    pub fn reserve(&mut self, records: usize, name_bytes: usize) {
        self.slots.reserve_exact(records);
        self.signatures.reserve_exact(records);
        self.nodes.reserve_exact(records + records / 8);
        self.names.reserve_exact(name_bytes + name_bytes / 8);
    }

    pub fn shrink_to_fit(&mut self) {
        self.nodes.shrink_to_fit();
        self.slots.shrink_to_fit();
        self.wide.shrink_to_fit();
        self.signatures.shrink_to_fit();
        self.names.shrink_to_fit();
        self.odd_names.shrink_to_fit();
        self.trigrams.shrink_to_fit();
        let (nodes, names, hasher, rule) = (&self.nodes, &self.names, &self.hasher, self.rule);
        self.children
            .shrink_to_fit(|&id| node_hash(nodes, names, hasher, rule, id));
        for volume in &mut self.volumes {
            volume
                .ids
                .shrink_to_fit(|&id| file_hash(hasher, nodes[id as usize].file));
        }
        self.displaced.shrink_to_fit();
    }

    pub fn memory_report(&self) -> MemoryReport {
        use std::mem::size_of;
        let mut report = MemoryReport {
            entries: self.live,
            slots: self.slots.len(),
            nodes: self.nodes.len(),
            node_structs: self.nodes.capacity() * size_of::<Node>(),
            slot_structs: self.slots.capacity() * size_of::<Slot>()
                + table_bytes(self.wide.capacity(), size_of::<(u32, Wide)>())
                + self.limited.len() * size_of::<(u32, Access)>()
                + self.limited.values().map(Access::heap_bytes).sum::<usize>()
                + self.signatures.capacity() * size_of::<u32>(),
            names: self.names.capacity()
                + table_bytes(self.odd_names.capacity(), size_of::<(u32, Box<str>)>())
                + self
                    .odd_names
                    .values()
                    .map(|name| name.len())
                    .sum::<usize>(),
            children: table_bytes(self.children.capacity(), size_of::<u32>()),
            file_ids: self
                .volumes
                .iter()
                .map(|volume| table_bytes(volume.ids.capacity(), size_of::<u32>()))
                .sum(),
            trigrams: self.trigrams.allocated_bytes(),
            trigram_count: self.trigrams.len(),
            allocations: 7
                + usize::from(self.wide.capacity() > 0)
                + self.odd_names.len()
                + self.volumes.len(),
            ..MemoryReport::default()
        };
        for (_, postings) in self.trigrams.iter() {
            report.trigrams += postings.heap_bytes();
            report.trigram_postings += postings.len();
            report.allocations += usize::from(postings.heap_bytes() > 0);
        }
        report
    }

    pub fn hide(&mut self, path: &str) {
        let key = self.rule.key(path);
        if !self.hidden.contains(&key) {
            self.hidden.push(key);
        }
    }

    pub fn reveal(&mut self, path: &str) {
        let key = self.rule.key(path);
        self.hidden.retain(|hidden| *hidden != key);
    }

    pub fn hidden(&self) -> &[String] {
        &self.hidden
    }

    fn name_of(&self, node: u32) -> &str {
        node_name(&self.names, &self.nodes[node as usize])
    }

    fn entry_name(&self, slot: u32) -> &str {
        let node = &self.nodes[self.slots[slot as usize].node as usize];
        if node.flags & ODD_NAME != 0 {
            if let Some(name) = self.odd_names.get(&slot) {
                return name;
            }
        }
        node_name(&self.names, node)
    }

    fn entry(&self, slot: u32, chain: &mut Vec<u32>) -> Entry {
        let record = self.slots[slot as usize];
        let mut path = String::new();
        self.write_path(record.node, &mut path, chain);
        Entry {
            path,
            name: self.entry_name(slot).to_owned(),
            size: self.decode(slot, record.size, |wide| wide.size),
            created: self.decode(slot, record.created, |wide| wide.created),
            modified: self.decode(slot, record.modified, |wide| wide.modified),
            is_dir: self.nodes[record.node as usize].flags & DIRECTORY != 0,
            attributes: record.attributes,
            access: self.access_of(slot, record.node),
            inode: match self.keeps_inodes() {
                true => self.nodes[record.node as usize].file,
                false => 0,
            },
            linked: false,
        }
    }

    fn access_of(&self, slot: u32, node: u32) -> Access {
        if self.rule != PathRule::Exact || self.nodes[node as usize].flags & DIRECTORY == 0 {
            return Access::Unknown;
        }
        self.limited.get(&slot).cloned().unwrap_or(Access::Everyone)
    }

    fn decode<T: From<u32>>(&self, slot: u32, cell: Cell, field: fn(&Wide) -> T) -> Option<T> {
        cell.get(|| {
            let wide = self.wide.get(&slot);
            debug_assert!(wide.is_some(), "slot {slot} has a wide cell but no values");
            wide.map(field)
        })
    }

    fn write_path(&self, node: u32, out: &mut String, chain: &mut Vec<u32>) {
        chain.clear();
        let mut current = node;
        while current != NONE {
            chain.push(current);
            current = self.nodes[current as usize].parent;
        }
        out.clear();
        for (position, &id) in chain.iter().rev().enumerate() {
            if position > 0 {
                out.push(separator(self.nodes[id as usize].flags));
            }
            out.push_str(self.name_of(id));
        }
        let flags = self.nodes[node as usize].flags;
        if flags & TRAILING_BACKSLASH != 0 {
            out.push('\\');
        } else if flags & TRAILING_SLASH != 0 {
            out.push('/');
        }
    }

    fn ancestor_names(&self, node: u32) -> impl Iterator<Item = &str> + '_ {
        let mut current = self.nodes[node as usize].parent;
        let mut steps = 0;
        std::iter::from_fn(move || {
            if current == NONE || steps >= MAX_DEPTH {
                return None;
            }
            steps += 1;
            let name = self.name_of(current);
            current = self.nodes[current as usize].parent;
            Some(name)
        })
    }

    fn is_within(&self, mut node: u32, ancestor: u32) -> bool {
        while node != NONE {
            if node == ancestor {
                return true;
            }
            node = self.nodes[node as usize].parent;
        }
        false
    }

    fn find_child(&self, parent: u32, name: &str) -> Option<u32> {
        let name = clip(name);
        let hash = component_hash(&self.hasher, self.rule, parent, name);
        let (nodes, names, rule) = (&self.nodes, &self.names, self.rule);
        self.children
            .find(hash, |&id| {
                let node = &nodes[id as usize];
                node.parent == parent && rule.same_name(node_name(names, node), name)
            })
            .copied()
    }

    fn find_node(&self, path: &str) -> Option<u32> {
        let (trimmed, _) = trim_trailing(self.rule, path);
        let mut node = NONE;
        for (_, name) in components(self.rule, trimmed) {
            node = self.find_child(node, name)?;
        }
        Some(node)
    }

    fn place<'a>(&mut self, path: &'a str) -> (u32, u16, &'a str) {
        let (trimmed, trailing) = trim_trailing(self.rule, path);
        let (parent, backslash, last) = match trimmed.rfind(self.rule.separators()) {
            None => (NONE, false, trimmed),
            Some(split) => {
                let prefix = &trimmed[..split];
                let cached = self.parent_cache.as_ref().and_then(|(text, node)| {
                    (text == prefix && self.nodes[*node as usize].flags & DEAD == 0)
                        .then_some(*node)
                });
                let parent = match cached {
                    Some(node) => node,
                    None => {
                        let node = self.place_components(prefix);
                        let cache = self
                            .parent_cache
                            .get_or_insert_with(|| (String::new(), node));
                        cache.0.clear();
                        cache.0.push_str(prefix);
                        cache.1 = node;
                        node
                    }
                };
                (
                    parent,
                    trimmed.as_bytes()[split] == b'\\',
                    &trimmed[split + 1..],
                )
            }
        };
        let node = match self.find_child(parent, last) {
            Some(node) => node,
            None => self.add_child(parent, backslash, last),
        };
        (node, trailing, last)
    }

    fn place_components(&mut self, path: &str) -> u32 {
        let mut node = NONE;
        for (backslash, name) in components(self.rule, path) {
            node = match self.find_child(node, name) {
                Some(child) => {
                    if self.nodes[child as usize].slot == NONE {
                        self.rename(child, name);
                    }
                    child
                }
                None => self.add_child(node, backslash, name),
            };
        }
        node
    }

    fn add_child(&mut self, parent: u32, backslash: bool, name: &str) -> u32 {
        let name = clip(name);
        let id = self.new_node(parent, name, if backslash { BACKSLASH } else { 0 });
        if parent != NONE {
            self.nodes[parent as usize].children += 1;
        }
        self.key(id);
        id
    }

    fn new_node(&mut self, parent: u32, name: &str, flags: u16) -> u32 {
        let id = u32::try_from(self.nodes.len())
            .ok()
            .filter(|&id| id != NONE)
            .expect("Compass index supports fewer than u32::MAX path components");
        let name_start = u32::try_from(self.names.len()).expect("Compass index names exceed 4 GiB");
        make_text_room(&mut self.names, name.len());
        self.names.push_str(name);
        make_room(&mut self.nodes, 1);
        self.nodes.push(Node {
            parent,
            name_start,
            slot: NONE,
            children: 0,
            next_name: NONE,
            name_len: name.len() as u16,
            flags,
            file: NO_FILE,
        });
        id
    }

    fn key(&mut self, node: u32) {
        let hash = node_hash(&self.nodes, &self.names, &self.hasher, self.rule, node);
        let (nodes, names, hasher, rule) = (&self.nodes, &self.names, &self.hasher, self.rule);
        self.children
            .insert_unique(hash, node, |&id| node_hash(nodes, names, hasher, rule, id));
    }

    fn unkey(&mut self, node: u32) {
        let hash = node_hash(&self.nodes, &self.names, &self.hasher, self.rule, node);
        if let Ok(found) = self.children.find_entry(hash, |&id| id == node) {
            found.remove();
        }
    }

    fn rename(&mut self, node: u32, name: &str) {
        let name = clip(name);
        if self.name_of(node) == name {
            return;
        }
        let record = &mut self.nodes[node as usize];
        let start = record.name_start as usize;
        if record.name_len as usize == name.len() {
            self.names.replace_range(start..start + name.len(), name);
        } else {
            self.name_garbage += record.name_len as usize;
            record.name_start =
                u32::try_from(self.names.len()).expect("Compass index names exceed 4 GiB");
            record.name_len = name.len() as u16;
            make_text_room(&mut self.names, name.len());
            self.names.push_str(name);
        }
    }

    fn free_slot(&mut self, slot: u32) {
        let node = std::mem::replace(&mut self.slots[slot as usize].node, NONE);
        if node != NONE && self.nodes[node as usize].slot == slot {
            self.nodes[node as usize].slot = NONE;
            self.keep_inode(node, NO_FILE);
        }
        if self.slots[slot as usize].is_wide() {
            self.wide.remove(&slot);
        }
        self.odd_names.remove(&slot);
        if !self.limited.is_empty() {
            self.limited.remove(&slot);
        }
        self.live -= 1;
        self.garbage += 1;
    }

    fn unlink(&mut self, node: u32) {
        if self.nodes[node as usize].flags & UNPLACED == 0 {
            self.unkey(node);
        }
        self.nodes[node as usize].flags |= DEAD;
        self.garbage += 1;
    }

    fn is_spare(&self, node: u32) -> bool {
        let record = &self.nodes[node as usize];
        record.slot == NONE
            && record.children == 0
            && record.flags & DEAD == 0
            && (record.file == NO_FILE || record.flags & UNPLACED != 0)
            && !self.volumes.iter().any(|volume| volume.root == node)
    }

    fn prune(&mut self, mut node: u32) {
        while node != NONE && self.is_spare(node) {
            if self.nodes[node as usize].file != NO_FILE {
                self.forget_file(node);
            }
            let parent = self.nodes[node as usize].parent;
            self.unlink(node);
            if parent != NONE {
                self.nodes[parent as usize].children -= 1;
            }
            node = parent;
        }
    }

    fn remove_subtrees(&mut self, paths: &[String]) {
        let roots: Vec<u32> = paths
            .iter()
            .filter_map(|path| self.find_node(path))
            .filter(|&node| node != NONE)
            .collect();
        self.remove_under(roots);
    }

    fn remove_under(&mut self, mut roots: Vec<u32>) {
        roots.retain(|&node| {
            if self.nodes[node as usize].flags & DEAD != 0 {
                return false;
            }
            if self.nodes[node as usize].children > 0 {
                return true;
            }
            let slot = self.nodes[node as usize].slot;
            if slot != NONE {
                self.free_slot(slot);
            }
            self.prune(node);
            false
        });
        if roots.is_empty() {
            return;
        }
        let doomed = self.at_or_below(&roots);
        for id in 0..self.nodes.len() as u32 {
            if !doomed[id as usize] || self.nodes[id as usize].flags & DEAD != 0 {
                continue;
            }
            let slot = self.nodes[id as usize].slot;
            if slot != NONE {
                self.free_slot(slot);
            }
        }
        for id in 0..self.nodes.len() as u32 {
            if doomed[id as usize] {
                self.prune(id);
            }
        }
    }

    fn at_or_below(&self, roots: &[u32]) -> Vec<bool> {
        const UNKNOWN: u8 = 0;
        const DOOMED: u8 = 1;
        const SPARED: u8 = 2;
        let marks = roots.iter().map(|&root| (root, DOOMED));
        self.inherited(marks, UNKNOWN, SPARED)
            .into_iter()
            .map(|verdict| verdict == DOOMED)
            .collect()
    }

    fn inherited<T: Copy + PartialEq>(
        &self,
        marks: impl Iterator<Item = (u32, T)>,
        unknown: T,
        outside: T,
    ) -> Vec<T> {
        let mut known = vec![unknown; self.nodes.len()];
        for (node, mark) in marks {
            known[node as usize] = mark;
        }
        let mut chain = Vec::new();
        for id in 0..self.nodes.len() as u32 {
            let mut current = id;
            let mark = loop {
                if current == NONE || chain.len() > self.nodes.len() {
                    break outside;
                }
                let found = known[current as usize];
                if found != unknown {
                    break found;
                }
                chain.push(current);
                current = self.nodes[current as usize].parent;
            };
            for node in chain.drain(..) {
                known[node as usize] = mark;
            }
        }
        known
    }

    fn maybe_compact(&mut self) {
        let records = self.garbage >= MIN_GARBAGE && self.garbage >= self.live;
        let names =
            self.name_garbage >= MIN_NAME_GARBAGE && self.name_garbage * 2 >= self.names.len();
        if records || names {
            self.compact();
        }
    }

    fn compact(&mut self) {
        // First, so that its slot table is gone before the new vectors coexist with the old.
        self.renumber_postings();
        let mut renumbered = vec![NONE; self.nodes.len()];
        let mut live = 0u32;
        for (old, node) in self.nodes.iter().enumerate() {
            if node.flags & DEAD == 0 {
                renumbered[old] = live;
                live += 1;
            }
        }
        let renumber = |node: u32| {
            if node == NONE {
                NONE
            } else {
                renumbered[node as usize]
            }
        };
        let mut nodes = Vec::with_capacity(live as usize);
        let mut names = String::with_capacity(self.names.len());
        for node in &self.nodes {
            if node.flags & DEAD != 0 {
                continue;
            }
            nodes.push(Node {
                parent: renumber(node.parent),
                name_start: names.len() as u32,
                slot: NONE,
                next_name: renumber(node.next_name),
                ..*node
            });
            names.push_str(node_name(&self.names, node));
        }
        let mut slots = Vec::with_capacity(self.live);
        let mut signatures = Vec::with_capacity(self.live);
        let mut odd_names = HashMap::new();
        let mut wide = HashMap::with_capacity(self.wide.len());
        let mut limited = BTreeMap::new();
        for (old, slot) in self.slots.iter().enumerate() {
            if slot.node == NONE {
                continue;
            }
            let id = slots.len() as u32;
            let node = renumbered[slot.node as usize];
            nodes[node as usize].slot = id;
            slots.push(Slot { node, ..*slot });
            signatures.push(self.signatures[old]);
            if let Some(name) = self.odd_names.remove(&(old as u32)) {
                odd_names.insert(id, name);
            }
            if let Some(limits) = self.limited.remove(&(old as u32)) {
                limited.insert(id, limits);
            }
            if slot.is_wide() {
                if let Some(values) = self.wide.remove(&(old as u32)) {
                    wide.insert(id, values);
                }
            }
        }
        for volume in &mut self.volumes {
            volume.root = renumber(volume.root);
            for node in volume.ids.iter_mut() {
                *node = renumbered[*node as usize];
            }
        }
        drop(renumbered);
        self.nodes = nodes;
        self.slots = slots;
        self.wide = wide;
        self.signatures = signatures;
        self.names = names;
        self.odd_names = odd_names;
        self.limited = limited;
        self.garbage = 0;
        self.name_garbage = 0;
        self.parent_cache = None;

        self.children = HashTable::with_capacity(self.nodes.len());
        for id in 0..self.nodes.len() as u32 {
            if self.nodes[id as usize].flags & UNPLACED == 0 {
                self.key(id);
            }
        }
        self.shrink_to_fit();
    }

    fn renumber_postings(&mut self) {
        let mut live = 0u32;
        let slot_ids: Vec<u32> = self
            .slots
            .iter()
            .map(|slot| match slot.node {
                NONE => NONE,
                _ => {
                    live += 1;
                    live - 1
                }
            })
            .collect();
        self.trigrams
            .renumber(|old| Some(slot_ids[old as usize]).filter(|&id| id != NONE));
    }
}

impl SearchIndex {
    pub(crate) fn slot_count(&self) -> usize {
        self.slots.len()
    }

    pub(crate) fn slot_of(&self, path: &str) -> Option<u32> {
        let node = self.find_node(path)?;
        if node == NONE {
            return None;
        }
        let slot = self.nodes[node as usize].slot;
        (slot != NONE).then_some(slot)
    }

    pub(crate) fn entry_at(&self, slot: u32) -> Option<Entry> {
        if self.slots.get(slot as usize)?.node == NONE {
            return None;
        }
        Some(self.entry(slot, &mut Vec::new()))
    }

    pub(crate) fn name_bytes(&self) -> usize {
        (0..self.slots.len() as u32)
            .filter(|&slot| self.slots[slot as usize].node != NONE)
            .map(|slot| self.entry_name(slot).len())
            .sum()
    }
}

const MIN_GROWTH: usize = 1024;

fn make_room<T>(vector: &mut Vec<T>, additional: usize) {
    if vector.capacity() - vector.len() < additional {
        vector.reserve_exact(additional.max(vector.capacity() / 8).max(MIN_GROWTH));
    }
}

fn make_text_room(text: &mut String, additional: usize) {
    if text.capacity() - text.len() < additional {
        text.reserve_exact(additional.max(text.capacity() / 8).max(MIN_GROWTH));
    }
}

fn table_bytes(capacity: usize, entry: usize) -> usize {
    if capacity == 0 {
        0
    } else {
        (capacity * 8 / 7).next_power_of_two() * (entry + 1)
    }
}

fn node_name<'a>(names: &'a str, node: &Node) -> &'a str {
    let start = node.name_start as usize;
    &names[start..start + node.name_len as usize]
}

fn separator(flags: u16) -> char {
    if flags & BACKSLASH != 0 {
        '\\'
    } else {
        '/'
    }
}

fn component_hash(hasher: &DefaultHashBuilder, rule: PathRule, parent: u32, name: &str) -> u64 {
    let mut state = hasher.build_hasher();
    state.write_u32(parent);
    if rule == PathRule::Exact {
        state.write(name.as_bytes());
    } else if name.is_ascii() {
        for byte in name.bytes() {
            state.write_u32(u32::from(byte.to_ascii_lowercase()));
        }
    } else {
        for character in fold_chars(name) {
            state.write_u32(character as u32);
        }
    }
    state.finish()
}

fn node_hash(
    nodes: &[Node],
    names: &str,
    hasher: &DefaultHashBuilder,
    rule: PathRule,
    id: u32,
) -> u64 {
    let node = &nodes[id as usize];
    component_hash(hasher, rule, node.parent, node_name(names, node))
}

fn file_hash(hasher: &DefaultHashBuilder, file: u64) -> u64 {
    let mut state = hasher.build_hasher();
    state.write_u64(file);
    state.finish()
}

fn clip(name: &str) -> &str {
    if name.len() <= MAX_NAME {
        return name;
    }
    let mut end = MAX_NAME;
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

fn trim_trailing(rule: PathRule, path: &str) -> (&str, u16) {
    let trimmed = path.trim_end_matches(rule.separators());
    let trailing = match path.as_bytes().get(trimmed.len()) {
        Some(b'\\') => TRAILING_BACKSLASH,
        Some(_) => TRAILING_SLASH,
        None => 0,
    };
    (trimmed, trailing)
}

fn components(rule: PathRule, path: &str) -> impl Iterator<Item = (bool, &str)> {
    let mut rest = Some(path);
    let mut backslash = false;
    std::iter::from_fn(move || {
        let text = rest?;
        match text.find(rule.separators()) {
            Some(split) => {
                let item = (backslash, &text[..split]);
                backslash = text.as_bytes()[split] == b'\\';
                rest = Some(&text[split + 1..]);
                Some(item)
            }
            None => {
                rest = None;
                Some((backslash, text))
            }
        }
    })
}

#[cfg(test)]
mod tests;
