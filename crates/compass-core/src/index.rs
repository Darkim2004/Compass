//! The in-memory search index.
//!
//! Records are stored the way a file system stores names: as a tree of
//! path components. Each component is one `Node` (its parent, its name in a
//! shared string arena, and a few flags), so a directory's name is stored
//! once however many entries it holds, and full paths are rebuilt only for
//! the records a search returns. An indexed record is a `Slot` holding the
//! metadata, linked to the node of its last component. Directories that are
//! ancestors of records without being records themselves are nodes with no
//! slot.
//!
//! Lookups:
//! - `children` finds a node from its parent and case-folded name, which
//!   resolves a path in one hash lookup per component;
//! - `trigrams` maps every case-folded trigram of an entry name to the
//!   slots whose names contain it, as compressed posting lists. Substring,
//!   exact and fuzzy queries take their candidates from it; every candidate
//!   is then checked by the real matcher.
//!
//! Removing a record frees its slot at once but leaves its ID listed in
//! the trigram postings until compaction, which rebuilds everything once
//! about half of the stored slots and nodes are garbage. Updating the
//! metadata of a record that keeps its name reuses its slot.

use crate::matcher::{extension_of, stem_signature, NameMatcher, Required};
use crate::postings::Postings;
use crate::{
    build_glob, compare_names, contains_glob_meta, fold, fold_chars, fold_eq, is_under,
    normalize_extensions, normalize_path, parse_attribute_filter, parse_date_filter, parse_kind,
    parse_size_filter, trigram_keys, validate_query, Entry, EntryKind, PathFilter, SearchRequest,
};
use anyhow::Result;
use hashbrown::hash_map::DefaultHashBuilder;
use hashbrown::HashTable;
use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};

/// No node, no parent, or no slot.
const NONE: u32 = u32::MAX;
const UNKNOWN_SIZE: u64 = u64::MAX;
const UNKNOWN_TIME: i64 = i64::MIN;

// `Node::flags`.
/// The separator before this component is `\` rather than `/`.
const BACKSLASH: u8 = 1 << 0;
/// The record's path ended with `/` (such as `/`) or `\` (such as `C:\`).
const TRAILING_SLASH: u8 = 1 << 1;
const TRAILING_BACKSLASH: u8 = 1 << 2;
/// The record at this node is a directory.
const DIRECTORY: u8 = 1 << 3;
/// Pruned: no longer reachable, awaiting compaction.
const DEAD: u8 = 1 << 4;
/// The record at this node has an entry in `odd_names`.
const ODD_NAME: u8 = 1 << 5;

/// Trigram intersection stops narrowing once this few candidates are left.
const ENOUGH_CANDIDATES: usize = 32;

/// Compaction waits for at least this much garbage.
const MIN_GARBAGE: usize = 256;

#[derive(Clone, Copy, Debug)]
struct Node {
    parent: u32,
    name_start: u32,
    name_len: u32,
    /// The record whose path ends at this node, or `NONE`.
    slot: u32,
    /// Live child nodes, so a node with none can be removed at once.
    children: u32,
    flags: u8,
}

/// Metadata of one record. Unknown values are stored as sentinels.
#[derive(Clone, Copy, Debug)]
struct Slot {
    /// `NONE` once the record is removed.
    node: u32,
    attributes: u32,
    size: u64,
    created: i64,
    modified: i64,
}

/// Heap bytes held by each part of a `SearchIndex`, from string and vector
/// capacities and hash table buckets. It excludes allocator overhead, so it
/// is a breakdown for analysis, not a process total.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryReport {
    /// Live records.
    pub entries: usize,
    /// Record slots, including removed ones awaiting compaction.
    pub slots: usize,
    /// Path component nodes, including pruned ones.
    pub nodes: usize,
    pub node_structs: usize,
    pub slot_structs: usize,
    /// The component name arena, plus the few entry names that differ from
    /// their last path component (such as a scan root named `C:\`).
    pub names: usize,
    /// The table finding a node by parent and name.
    pub children: usize,
    /// Trigram map slots plus compressed posting lists.
    pub trigrams: usize,
    pub trigram_count: usize,
    /// Slot IDs listed across all trigram posting lists.
    pub trigram_postings: usize,
    /// Separate heap blocks, each of which also costs allocator overhead.
    pub allocations: usize,
}

impl MemoryReport {
    pub fn total(&self) -> usize {
        self.node_structs + self.slot_structs + self.names + self.children + self.trigrams
    }
}

/// An incrementally maintained index over file records; see the module
/// documentation. Search results are returned in the order records were
/// first inserted, except for fuzzy queries, which are ranked by edit
/// distance, then name and path.
///
/// Path identity follows `path_identity_key`: separators are equivalent,
/// trailing separators are ignored, and case is folded. A returned path is
/// rebuilt from its components, so it uses the current spelling of each
/// ancestor directory (the latest inserted, or the directory's own record).
#[derive(Default)]
pub struct SearchIndex {
    nodes: Vec<Node>,
    slots: Vec<Slot>,
    /// For each slot, a summary of its name's stem that lets a fuzzy
    /// search reject most records without reading their names; see
    /// `matcher::stem_signature`.
    signatures: Vec<u32>,
    names: String,
    /// Entry names that differ from their path's last component, by slot.
    odd_names: HashMap<u32, Box<str>>,
    children: HashTable<u32>,
    hasher: DefaultHashBuilder,
    trigrams: HashMap<u64, Postings>,
    live: usize,
    /// Removed slots plus pruned nodes.
    garbage: usize,
    /// The parent text and node of the last insertion. Scans insert
    /// directory by directory, so most insertions skip resolving the parent.
    parent_cache: Option<(String, u32)>,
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
    /// Insert or replace each entry, as `insert` does.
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

    /// Number of live records.
    pub fn len(&self) -> usize {
        self.live
    }

    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// Live records in insertion order, each built on demand.
    pub fn active_entries(&self) -> impl Iterator<Item = Entry> + '_ {
        let mut chain = Vec::new();
        (0..self.slots.len() as u32)
            .filter(|&slot| self.slots[slot as usize].node != NONE)
            .map(move |slot| self.entry(slot, &mut chain))
    }

    /// Whether a live record has the same path identity as `path`.
    pub fn contains_path(&self, path: &str) -> bool {
        self.find_node(path)
            .is_some_and(|node| self.nodes[node as usize].slot != NONE)
    }

    /// Insert `entry`, replacing any record with the same path identity.
    pub fn insert(&mut self, entry: Entry) {
        let (node, trailing, last) = self.place(&entry.path);
        self.rename(node, last);
        let odd = (entry.name != last).then(|| entry.name.into_boxed_str());
        let slot = Slot {
            node,
            attributes: entry.attributes,
            size: entry.size.unwrap_or(UNKNOWN_SIZE),
            created: entry.created.unwrap_or(UNKNOWN_TIME),
            modified: entry.modified.unwrap_or(UNKNOWN_TIME),
        };
        let flags = &mut self.nodes[node as usize].flags;
        *flags &= !(TRAILING_SLASH | TRAILING_BACKSLASH | DIRECTORY | ODD_NAME);
        *flags |= trailing | if entry.is_dir { DIRECTORY } else { 0 };
        if odd.is_some() {
            *flags |= ODD_NAME;
        }

        let existing = self.nodes[node as usize].slot;
        if existing != NONE {
            // A record that keeps its (folded) name keeps its slot and
            // postings; only its metadata and spelling change.
            let same_name = match (self.odd_names.get(&existing), &odd) {
                (None, None) => true,
                (Some(old), Some(new)) => fold_eq(old, new),
                _ => false,
            };
            if same_name {
                self.slots[existing as usize] = slot;
                if let Some(odd) = odd {
                    self.odd_names.insert(existing, odd);
                }
                return;
            }
            self.free_slot(existing);
        }
        let id = u32::try_from(self.slots.len())
            .ok()
            .filter(|&id| id != NONE)
            .expect("Compass index supports fewer than u32::MAX records");
        make_room(&mut self.slots, 1);
        make_room(&mut self.signatures, 1);
        self.slots.push(slot);
        self.nodes[node as usize].slot = id;
        self.live += 1;
        let folded = fold(odd.as_deref().unwrap_or(last));
        self.signatures.push(stem_signature(&folded));
        if let Some(odd) = odd {
            self.odd_names.insert(id, odd);
        }
        for gram in trigram_keys(&folded) {
            self.trigrams.entry(gram).or_default().push(id);
        }
    }

    /// Apply watcher changes without rebuilding the index. Removed paths also
    /// remove separator-bounded descendants. Upserts for an existing path
    /// replace the old record.
    pub fn apply_changes(&mut self, upserts: Vec<Entry>, removed_paths: &[String]) {
        self.remove_subtrees(removed_paths);
        self.extend(upserts);
        self.maybe_compact();
    }

    pub fn delete_subtree(&mut self, path: &str) {
        self.remove_subtrees(&[path.to_owned()]);
        self.maybe_compact();
    }

    /// Make room for about `records` more records whose names total about
    /// `name_bytes`, ahead of a bulk load of known size. Directories that
    /// are only ancestors need nodes and names too, hence the margin.
    pub fn reserve(&mut self, records: usize, name_bytes: usize) {
        self.slots.reserve_exact(records);
        self.signatures.reserve_exact(records);
        self.nodes.reserve_exact(records + records / 8);
        self.names.reserve_exact(name_bytes + name_bytes / 8);
    }

    /// Release spare capacity, for example once a bulk build is finished.
    pub fn shrink_to_fit(&mut self) {
        self.nodes.shrink_to_fit();
        self.slots.shrink_to_fit();
        self.signatures.shrink_to_fit();
        self.names.shrink_to_fit();
        self.odd_names.shrink_to_fit();
        self.trigrams.shrink_to_fit();
        for postings in self.trigrams.values_mut() {
            postings.shrink_to_fit();
        }
        let (nodes, names, hasher) = (&self.nodes, &self.names, &self.hasher);
        self.children
            .shrink_to_fit(|&id| node_hash(nodes, names, hasher, id));
    }

    /// Where this index's heap memory goes; see `MemoryReport`.
    pub fn memory_report(&self) -> MemoryReport {
        use std::mem::size_of;
        // A hashbrown table has a power-of-two number of buckets, at most
        // seven-eighths full, plus one control byte per bucket.
        fn buckets(capacity: usize, bucket: usize) -> usize {
            if capacity == 0 {
                0
            } else {
                (capacity * 8 / 7).next_power_of_two() * (bucket + 1)
            }
        }
        let mut report = MemoryReport {
            entries: self.live,
            slots: self.slots.len(),
            nodes: self.nodes.len(),
            node_structs: self.nodes.capacity() * size_of::<Node>(),
            slot_structs: self.slots.capacity() * size_of::<Slot>()
                + self.signatures.capacity() * size_of::<u32>(),
            names: self.names.capacity()
                + buckets(self.odd_names.capacity(), size_of::<(u32, Box<str>)>())
                + self
                    .odd_names
                    .values()
                    .map(|name| name.len())
                    .sum::<usize>(),
            children: buckets(self.children.capacity(), size_of::<u32>()),
            trigrams: buckets(self.trigrams.capacity(), size_of::<(u64, Postings)>()),
            trigram_count: self.trigrams.len(),
            allocations: 6 + self.odd_names.len(),
            ..MemoryReport::default()
        };
        for postings in self.trigrams.values() {
            report.trigrams += postings.heap_bytes();
            report.trigram_postings += postings.len();
            report.allocations += usize::from(postings.heap_bytes() > 0);
        }
        report
    }

    pub fn search(&self, request: &SearchRequest) -> Result<Vec<Entry>> {
        validate_query(request)?;
        let kind = parse_kind(&request.kind)?;
        let size = request.size.as_deref().map(parse_size_filter).transpose()?;
        let created = request
            .created
            .as_deref()
            .map(parse_date_filter)
            .transpose()?;
        let modified = request
            .modified
            .as_deref()
            .map(parse_date_filter)
            .transpose()?;
        let attribute_filters = request
            .attributes
            .iter()
            .map(|value| parse_attribute_filter(value))
            .collect::<Result<Vec<_>>>()?;
        let extensions = normalize_extensions(&request.extensions, request.case_sensitive);
        let path_filter = request
            .path
            .as_deref()
            .map(|pattern| -> Result<PathFilter> {
                let pattern = normalize_path(pattern);
                if contains_glob_meta(&pattern) {
                    Ok(PathFilter::Glob(build_glob(
                        &pattern,
                        request.case_sensitive,
                    )?))
                } else {
                    let pattern = if request.case_sensitive {
                        pattern
                    } else {
                        fold(&pattern)
                    };
                    Ok(PathFilter::Substring(pattern))
                }
            })
            .transpose()?;
        let under = request.under.as_deref();
        // A case-insensitive `under` is the subtree of one node; a
        // case-sensitive one compares rebuilt path text.
        let under_node = match under {
            Some(root) if !request.case_sensitive => match self.find_node(root) {
                Some(node) => Some(node),
                None => return Ok(Vec::new()),
            },
            _ => None,
        };
        let under_text = under.filter(|_| request.case_sensitive);

        // The query is prepared once; see `matcher`.
        let (matcher, required) = NameMatcher::compile(request)?;
        // A fuzzy query first checks each record's stored stem signature.
        let admitted = matcher.as_fuzzy().and_then(|fuzzy| fuzzy.stem_filter());

        // Trigram postings give a compact candidate set whenever the query
        // requires some text of at least three characters: a substring or
        // exact name, the literal parts of a wildcard, enough of a fuzzy
        // query, or failing those the extensions asked for. Anything else
        // checks every record.
        let candidates = match matcher.as_fuzzy() {
            Some(fuzzy) => self.fuzzy_candidates(&fuzzy.folded_query(), fuzzy.max_edits()),
            None => self.required_candidates(&required),
        };
        let candidates = match candidates {
            None if !extensions.is_empty() => {
                self.required_candidates(&Required::extensions(&extensions))
            }
            other => other,
        };
        let mut listed;
        let mut every;
        let candidates: &mut dyn Iterator<Item = u32> = match &candidates {
            Some(list) => {
                listed = list.iter().copied();
                &mut listed
            }
            None => {
                every = 0..self.slots.len() as u32;
                &mut every
            }
        };

        // Without ranking, matching can stop at the limit.
        let stop_at = if request.fuzzy { None } else { request.limit };
        let mut path = String::new();
        let mut scratch = String::new();
        let mut chain = Vec::new();
        // Matching slots, each with its fuzzy distance (zero otherwise).
        let mut matched: Vec<(u32, usize)> = Vec::new();
        for id in candidates {
            if stop_at.is_some_and(|limit| matched.len() >= limit) {
                break;
            }
            if let Some(filter) = &admitted {
                if !filter.admits(self.signatures[id as usize]) {
                    continue;
                }
            }
            let slot = self.slots[id as usize];
            if slot.node == NONE {
                continue;
            }
            // Cheapest first: the metadata in the slot, then the tree,
            // then the name, then the rebuilt path.
            let is_dir = self.nodes[slot.node as usize].flags & DIRECTORY != 0;
            if let Some(kind) = kind {
                if (kind == EntryKind::Directory) != is_dir {
                    continue;
                }
            }
            if let Some(filter) = size {
                if slot.size == UNKNOWN_SIZE || !filter.matches(slot.size as f64) {
                    continue;
                }
            }
            if let Some(filter) = created {
                if slot.created == UNKNOWN_TIME || !filter.matches(slot.created) {
                    continue;
                }
            }
            if let Some(filter) = modified {
                if slot.modified == UNKNOWN_TIME || !filter.matches(slot.modified) {
                    continue;
                }
            }
            if let Some(root) = under_node {
                if !self.is_within(slot.node, root) {
                    continue;
                }
            }
            let name = self.entry_name(id);
            if !attribute_filters
                .iter()
                .all(|filter| filter.matches(slot.attributes, is_dir, name))
            {
                continue;
            }
            if !extensions.is_empty() {
                let extension = extension_of(name);
                let allowed = |allowed: &String| {
                    if request.case_sensitive {
                        allowed == extension
                    } else {
                        fold_eq(allowed, extension)
                    }
                };
                if !extensions.iter().any(allowed) {
                    continue;
                }
            }
            let Some(distance) = matcher.distance(name, &mut scratch) else {
                continue;
            };
            if path_filter.is_some() || under_text.is_some() {
                self.write_path(slot.node, &mut path, &mut chain);
                if let Some(filter) = &path_filter {
                    if !filter.matches(&path, request.case_sensitive, &mut scratch) {
                        continue;
                    }
                }
                if let Some(root) = under_text {
                    if !is_under(&path, root, true) {
                        continue;
                    }
                }
            }
            matched.push((id, distance));
        }

        let mut results: Vec<Entry> = if request.fuzzy {
            let mut ranked: Vec<_> = matched
                .into_iter()
                .map(|(id, distance)| (distance, id, self.entry(id, &mut chain)))
                .collect();
            ranked.sort_by(
                |(left_distance, left_id, left), (right_distance, right_id, right)| {
                    left_distance
                        .cmp(right_distance)
                        .then_with(|| compare_names(left, right, request.case_sensitive))
                        .then_with(|| left.path.cmp(&right.path))
                        .then_with(|| left_id.cmp(right_id))
                },
            );
            ranked.into_iter().map(|(_, _, entry)| entry).collect()
        } else {
            matched
                .into_iter()
                .map(|(id, _)| self.entry(id, &mut chain))
                .collect()
        };
        if let Some(limit) = request.limit {
            results.truncate(limit);
        }
        Ok(results)
    }

    /// Slots whose folded names contain the trigrams `required` asks for,
    /// in slot order; `None` (every slot) when it asks for none. The list
    /// may hold more slots than strictly qualify: every candidate is
    /// checked by the matcher, so narrowing stops once the list is short.
    fn required_candidates(&self, required: &Required) -> Option<Vec<u32>> {
        let mut candidates = if required.grams.is_empty() {
            None
        } else {
            let mut lists = Vec::with_capacity(required.grams.len());
            for gram in &required.grams {
                match self.trigrams.get(gram) {
                    Some(list) => lists.push(list),
                    None => return Some(Vec::new()),
                }
            }
            Some(Postings::intersect(&mut lists, ENOUGH_CANDIDATES))
        };
        for alternatives in &required.any_of {
            if candidates
                .as_ref()
                .is_some_and(|list| list.len() <= ENOUGH_CANDIDATES)
            {
                break;
            }
            // A name satisfies the group through any one alternative.
            let mut union: Vec<u32> = Vec::new();
            let mut unconstrained = false;
            for alternative in alternatives {
                match self.required_candidates(alternative) {
                    Some(list) => union = merge_sorted(&union, &list),
                    None => {
                        unconstrained = true;
                        break;
                    }
                }
            }
            if unconstrained {
                continue;
            }
            candidates = Some(match candidates {
                Some(list) => intersect_sorted(&list, &union),
                None => union,
            });
        }
        candidates
    }

    /// A name within `k` OSA edits must retain all but at most four
    /// distinct query trigrams per edit. The filter therefore stays complete
    /// while skipping most entries for longer queries; short queries safely
    /// fall back to every slot (`None`).
    fn fuzzy_candidates(&self, folded_query: &str, max_edits: usize) -> Option<Vec<u32>> {
        let grams = trigram_keys(folded_query);
        let minimum_overlap = grams.len().saturating_sub(max_edits.saturating_mul(4));
        if minimum_overlap == 0 {
            return None;
        }
        // One counter per slot: posting lists are read once each, in
        // order, and the candidates come out sorted.
        let mut shared = vec![0u8; self.slots.len()];
        for gram in &grams {
            if let Some(postings) = self.trigrams.get(gram) {
                for id in postings.iter() {
                    let count = &mut shared[id as usize];
                    *count = count.saturating_add(1);
                }
            }
        }
        // A saturated counter still passes, so the result stays complete.
        let needed = minimum_overlap.min(usize::from(u8::MAX)) as u8;
        Some(
            shared
                .iter()
                .enumerate()
                .filter(|(_, &count)| count >= needed)
                .map(|(id, _)| id as u32)
                .collect(),
        )
    }

    fn name_of(&self, node: u32) -> &str {
        node_name(&self.names, &self.nodes[node as usize])
    }

    /// The name of a live record. Few records have an odd name, and the
    /// node flag spares the others a map lookup.
    fn entry_name(&self, slot: u32) -> &str {
        let node = &self.nodes[self.slots[slot as usize].node as usize];
        if node.flags & ODD_NAME != 0 {
            if let Some(name) = self.odd_names.get(&slot) {
                return name;
            }
        }
        node_name(&self.names, node)
    }

    /// Build the record in a live slot. `chain` is scratch space.
    fn entry(&self, slot: u32, chain: &mut Vec<u32>) -> Entry {
        let record = self.slots[slot as usize];
        let mut path = String::new();
        self.write_path(record.node, &mut path, chain);
        Entry {
            path,
            name: self.entry_name(slot).to_owned(),
            size: (record.size != UNKNOWN_SIZE).then_some(record.size),
            created: (record.created != UNKNOWN_TIME).then_some(record.created),
            modified: (record.modified != UNKNOWN_TIME).then_some(record.modified),
            is_dir: self.nodes[record.node as usize].flags & DIRECTORY != 0,
            attributes: record.attributes,
        }
    }

    /// Rebuild the path of `node` into `out`. `chain` is scratch space.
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

    /// Whether `node` is `ancestor` or below it.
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
        let hash = component_hash(&self.hasher, parent, name);
        let (nodes, names) = (&self.nodes, &self.names);
        self.children
            .find(hash, |&id| {
                let node = &nodes[id as usize];
                node.parent == parent && fold_eq(node_name(names, node), name)
            })
            .copied()
    }

    /// The node of `path`, if every component is known.
    fn find_node(&self, path: &str) -> Option<u32> {
        let (trimmed, _) = trim_trailing(path);
        let mut node = NONE;
        for (_, name) in components(trimmed) {
            node = self.find_child(node, name)?;
        }
        Some(node)
    }

    /// The node of `path`, creating missing components, with the trailing
    /// separator flags and the last component's text.
    fn place<'a>(&mut self, path: &'a str) -> (u32, u8, &'a str) {
        let (trimmed, trailing) = trim_trailing(path);
        let (parent, backslash, last) = match trimmed.rfind(['/', '\\']) {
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

    /// Resolve every component of `path` (already trimmed), creating the
    /// missing ones. A directory known only as an ancestor takes the
    /// spelling of the latest path naming it.
    fn place_components(&mut self, path: &str) -> u32 {
        let mut node = NONE;
        for (backslash, name) in components(path) {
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
            name_len: name.len() as u32,
            slot: NONE,
            children: 0,
            flags: if backslash { BACKSLASH } else { 0 },
        });
        if parent != NONE {
            self.nodes[parent as usize].children += 1;
        }
        let hash = component_hash(&self.hasher, parent, name);
        let (nodes, names, hasher) = (&self.nodes, &self.names, &self.hasher);
        self.children
            .insert_unique(hash, id, |&id| node_hash(nodes, names, hasher, id));
        id
    }

    /// Respell a node's name. `name` folds to the same text, so the node's
    /// hash is unchanged.
    fn rename(&mut self, node: u32, name: &str) {
        if self.name_of(node) == name {
            return;
        }
        let record = &mut self.nodes[node as usize];
        let start = record.name_start as usize;
        if record.name_len as usize == name.len() {
            self.names.replace_range(start..start + name.len(), name);
        } else {
            // The old spelling stays in the arena until compaction.
            record.name_start =
                u32::try_from(self.names.len()).expect("Compass index names exceed 4 GiB");
            record.name_len = name.len() as u32;
            make_text_room(&mut self.names, name.len());
            self.names.push_str(name);
        }
    }

    fn free_slot(&mut self, slot: u32) {
        let node = std::mem::replace(&mut self.slots[slot as usize].node, NONE);
        if node != NONE && self.nodes[node as usize].slot == slot {
            self.nodes[node as usize].slot = NONE;
        }
        self.odd_names.remove(&slot);
        self.live -= 1;
        self.garbage += 1;
    }

    /// Detach a node from the lookup table and mark it dead.
    fn unlink(&mut self, node: u32) {
        let hash = node_hash(&self.nodes, &self.names, &self.hasher, node);
        if let Ok(found) = self.children.find_entry(hash, |&id| id == node) {
            found.remove();
        }
        self.nodes[node as usize].flags |= DEAD;
        self.garbage += 1;
    }

    /// Remove `node` and then each ancestor left with neither a record nor
    /// children.
    fn prune(&mut self, mut node: u32) {
        while node != NONE {
            let record = self.nodes[node as usize];
            if record.slot != NONE || record.children > 0 || record.flags & DEAD != 0 {
                break;
            }
            self.unlink(node);
            node = record.parent;
            if node != NONE {
                self.nodes[node as usize].children -= 1;
            }
        }
    }

    /// Remove the records at and below each path.
    fn remove_subtrees(&mut self, paths: &[String]) {
        let mut roots = Vec::new();
        for path in paths {
            let Some(node) = self.find_node(path) else {
                continue;
            };
            if self.nodes[node as usize].children == 0 {
                let slot = self.nodes[node as usize].slot;
                if slot != NONE {
                    self.free_slot(slot);
                }
                self.prune(node);
            } else {
                roots.push(node);
            }
        }
        // A later removal in the batch may have pruned an earlier root.
        roots.retain(|&node| self.nodes[node as usize].flags & DEAD == 0);
        if roots.is_empty() {
            return;
        }
        roots.sort_unstable();
        roots.dedup();
        // A parent's ID is always lower than its children's, so one pass in
        // ID order marks every descendant of every root.
        let mut doomed = vec![false; self.nodes.len()];
        for &root in &roots {
            doomed[root as usize] = true;
        }
        for id in 0..self.nodes.len() {
            let node = self.nodes[id];
            if node.flags & DEAD == 0 && node.parent != NONE && doomed[node.parent as usize] {
                doomed[id] = true;
            }
        }
        for id in 0..self.nodes.len() as u32 {
            if !doomed[id as usize] || self.nodes[id as usize].flags & DEAD != 0 {
                continue;
            }
            let slot = self.nodes[id as usize].slot;
            if slot != NONE {
                self.free_slot(slot);
            }
            self.unlink(id);
        }
        for root in roots {
            let parent = self.nodes[root as usize].parent;
            if parent != NONE && !doomed[parent as usize] {
                self.nodes[parent as usize].children -= 1;
                self.prune(parent);
            }
        }
    }

    fn maybe_compact(&mut self) {
        if self.garbage >= MIN_GARBAGE && self.garbage >= self.live {
            self.compact();
        }
    }

    /// Drop removed slots and pruned nodes, renumbering what is left in the
    /// same order, and rebuild the lookups. No record is copied as an
    /// `Entry`, so this needs little more than the index's own size.
    fn compact(&mut self) {
        let mut renumbered = vec![NONE; self.nodes.len()];
        let mut nodes = Vec::with_capacity(self.nodes.len());
        let mut names = String::with_capacity(self.names.len());
        for (old, node) in self.nodes.iter().enumerate() {
            if node.flags & DEAD != 0 {
                continue;
            }
            renumbered[old] = nodes.len() as u32;
            nodes.push(Node {
                parent: if node.parent == NONE {
                    NONE
                } else {
                    renumbered[node.parent as usize]
                },
                name_start: names.len() as u32,
                slot: NONE,
                ..*node
            });
            names.push_str(node_name(&self.names, node));
        }
        let mut slots = Vec::with_capacity(self.live);
        let mut signatures = Vec::with_capacity(self.live);
        let mut odd_names = HashMap::new();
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
        }
        drop(renumbered);
        self.nodes = nodes;
        self.slots = slots;
        self.signatures = signatures;
        self.names = names;
        self.odd_names = odd_names;
        self.garbage = 0;
        self.parent_cache = None;

        self.children = HashTable::with_capacity(self.nodes.len());
        for id in 0..self.nodes.len() as u32 {
            let hash = node_hash(&self.nodes, &self.names, &self.hasher, id);
            let (nodes, names, hasher) = (&self.nodes, &self.names, &self.hasher);
            self.children
                .insert_unique(hash, id, |&id| node_hash(nodes, names, hasher, id));
        }
        self.trigrams = HashMap::new();
        for id in 0..self.slots.len() as u32 {
            for gram in trigram_keys(&fold(self.entry_name(id))) {
                self.trigrams.entry(gram).or_default().push(id);
            }
        }
        self.shrink_to_fit();
    }
}

/// The least a full vector grows by.
const MIN_GROWTH: usize = 1024;

/// Make room for `additional` more elements. A full vector grows by an
/// eighth of its size rather than doubling: once a scan has trimmed the
/// index to size, doubling on the first later insertion would hold as much
/// spare memory as the records themselves.
fn make_room<T>(vector: &mut Vec<T>, additional: usize) {
    if vector.capacity() - vector.len() < additional {
        vector.reserve_exact(additional.max(vector.capacity() / 8).max(MIN_GROWTH));
    }
}

/// `make_room` for the name arena, in bytes.
fn make_text_room(text: &mut String, additional: usize) {
    if text.capacity() - text.len() < additional {
        text.reserve_exact(additional.max(text.capacity() / 8).max(MIN_GROWTH));
    }
}

/// The union of two increasing lists.
fn merge_sorted(left: &[u32], right: &[u32]) -> Vec<u32> {
    let mut merged = Vec::with_capacity(left.len() + right.len());
    let (mut l, mut r) = (0, 0);
    while l < left.len() && r < right.len() {
        let next = left[l].min(right[r]);
        l += usize::from(left[l] == next);
        r += usize::from(right[r] == next);
        merged.push(next);
    }
    merged.extend_from_slice(&left[l..]);
    merged.extend_from_slice(&right[r..]);
    merged
}

/// The IDs present in both of two increasing lists.
fn intersect_sorted(left: &[u32], right: &[u32]) -> Vec<u32> {
    let mut common = Vec::new();
    let (mut l, mut r) = (0, 0);
    while l < left.len() && r < right.len() {
        match left[l].cmp(&right[r]) {
            std::cmp::Ordering::Less => l += 1,
            std::cmp::Ordering::Greater => r += 1,
            std::cmp::Ordering::Equal => {
                common.push(left[l]);
                l += 1;
                r += 1;
            }
        }
    }
    common
}

fn node_name<'a>(names: &'a str, node: &Node) -> &'a str {
    let start = node.name_start as usize;
    &names[start..start + node.name_len as usize]
}

fn separator(flags: u8) -> char {
    if flags & BACKSLASH != 0 {
        '\\'
    } else {
        '/'
    }
}

/// The hash of a component: its parent and its folded name.
fn component_hash(hasher: &DefaultHashBuilder, parent: u32, name: &str) -> u64 {
    let mut state = hasher.build_hasher();
    state.write_u32(parent);
    if name.is_ascii() {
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

fn node_hash(nodes: &[Node], names: &str, hasher: &DefaultHashBuilder, id: u32) -> u64 {
    let node = &nodes[id as usize];
    component_hash(hasher, node.parent, node_name(names, node))
}

/// `path` without trailing separators, and flags recording which one it
/// ended with. `/` becomes the empty top-level component, the parent of
/// every absolute Unix path.
fn trim_trailing(path: &str) -> (&str, u8) {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let trailing = match path.as_bytes().get(trimmed.len()) {
        Some(b'\\') => TRAILING_BACKSLASH,
        Some(_) => TRAILING_SLASH,
        None => 0,
    };
    (trimmed, trailing)
}

/// The components of a trimmed path, each with whether a backslash
/// precedes it. `/` and `\` both separate; an empty text is one empty
/// component, as is the start of an absolute Unix path.
fn components(path: &str) -> impl Iterator<Item = (bool, &str)> {
    let mut rest = Some(path);
    let mut backslash = false;
    std::iter::from_fn(move || {
        let text = rest?;
        match text.find(['/', '\\']) {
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
mod tests {
    use super::*;

    fn record(path: &str) -> Entry {
        let name = path.rsplit(['/', '\\']).next().unwrap().to_owned();
        Entry {
            path: path.to_owned(),
            name,
            size: Some(1),
            created: None,
            modified: None,
            is_dir: false,
            attributes: 0,
        }
    }

    fn paths(index: &SearchIndex) -> Vec<String> {
        index.active_entries().map(|entry| entry.path).collect()
    }

    #[test]
    fn paths_are_rebuilt_exactly_with_their_separators_and_roots() {
        let mut root = record("C:\\");
        root.name = "C:\\".into();
        let unix_root = Entry {
            name: "/".into(),
            ..record("/")
        };
        let inputs = vec![
            root.clone(),
            record("C:\\Windows\\notepad.exe"),
            record("/tmp/x/y.txt"),
            unix_root.clone(),
            record("\\\\server\\share\\file.txt"),
            record("relative"),
        ];
        let index = SearchIndex::new(inputs.clone());
        assert_eq!(index.active_entries().collect::<Vec<_>>(), inputs);
        assert_eq!(index.len(), 6);
        // `/` is the ancestor of every absolute Unix path.
        let mut copy = SearchIndex::new(inputs);
        copy.delete_subtree("/");
        assert!(!paths(&copy).iter().any(|path| path.starts_with('/')));
        assert!(paths(&copy).contains(&"C:\\".to_owned()));
    }

    #[test]
    fn identity_ignores_case_separators_and_trailing_separators() {
        let mut index = SearchIndex::new(vec![record("C:\\Dir\\File.txt")]);
        assert!(index.contains_path("c:/dir/FILE.TXT"));
        assert!(index.contains_path("C:\\DIR\\file.txt\\"));
        assert!(!index.contains_path("C:\\Dir"));
        index.insert(record("c:/DIR/file.TXT"));
        assert_eq!(index.len(), 1);
        // The record's own name takes the new spelling; its ancestors are
        // known only as ancestors, so they do too. Separators stay.
        assert_eq!(paths(&index), vec!["c:\\DIR\\file.TXT"]);
        // Greek final sigma folds like sigma, as in `path_identity_key`.
        index.insert(record("C:\\ΟΔΟΣ"));
        assert!(index.contains_path("c:\\οδοσ"));
        assert_eq!(
            crate::path_identity_key("ΟΔΟΣ"),
            crate::path_identity_key("οδοσ")
        );
    }

    #[test]
    fn refreshing_metadata_reuses_the_slot_and_keeps_the_order() {
        let mut index = SearchIndex::new(vec![record("/a/one"), record("/a/two")]);
        let mut changed = record("/a/one");
        changed.size = Some(42);
        index.apply_changes(vec![changed], &[]);
        let report = index.memory_report();
        assert_eq!((report.slots, report.entries), (2, 2));
        let entries: Vec<_> = index.active_entries().collect();
        assert_eq!(entries[0].size, Some(42));
        assert_eq!(entries[1].path, "/a/two");
    }

    #[test]
    fn removals_prune_unused_directories_and_compaction_keeps_the_rest() {
        let mut index = SearchIndex::default();
        for directory in 0..40 {
            for file in 0..20 {
                index.insert(record(&format!("C:\\root\\d{directory}\\f{file}.txt")));
            }
        }
        let removed: Vec<String> = (0..30).map(|d| format!("C:\\root\\d{d}")).collect();
        let before = index.memory_report().nodes;
        index.apply_changes(Vec::new(), &removed);
        // 30 × 21 nodes went, so compaction ran and renumbered the rest.
        let report = index.memory_report();
        assert!(report.nodes < before, "{report:?}");
        assert_eq!((report.entries, report.slots), (200, 200));
        assert!(!index.contains_path("C:\\root\\d0\\f0.txt"));
        assert!(index.contains_path("C:\\root\\d35\\f19.txt"));
        let hits = index
            .search(&SearchRequest {
                query: Some("f19".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(hits.len(), 10);
        assert!(hits.iter().all(|hit| hit.path.starts_with("C:\\root\\d3")));
        // Removing a file and then its emptied directory in one batch.
        index.apply_changes(
            Vec::new(),
            &(0..20)
                .map(|f| format!("C:\\root\\d39\\f{f}.txt"))
                .chain(["C:\\root\\d39".to_owned()])
                .collect::<Vec<_>>(),
        );
        assert_eq!(index.len(), 180);
        assert!(index.find_node("C:\\root\\d39").is_none());
    }

    #[test]
    fn a_directory_removed_and_recreated_in_one_batch_is_rebuilt() {
        let mut index = SearchIndex::new(vec![
            Entry {
                is_dir: true,
                ..record("C:\\w\\sub")
            },
            record("C:\\w\\sub\\a.txt"),
            record("C:\\w\\sub\\b.txt"),
        ]);
        index.apply_changes(
            vec![record("C:\\w\\SUB\\a.txt")],
            &["C:\\w\\sub".to_owned(), "C:\\w\\sub".to_owned()],
        );
        assert_eq!(paths(&index), vec!["C:\\w\\SUB\\a.txt"]);
        assert!(!index.contains_path("C:\\w\\sub"));
    }

    #[test]
    fn under_follows_the_tree_and_case_sensitive_under_compares_text() {
        let index = SearchIndex::new(vec![
            record("C:\\Work\\a.rs"),
            record("C:\\Work-old\\b.rs"),
            record("C:\\Other\\c.rs"),
        ]);
        let mut request = SearchRequest {
            under: Some("c:\\work".into()),
            ..Default::default()
        };
        let found = |request: &SearchRequest| -> Vec<String> {
            index
                .search(request)
                .unwrap()
                .into_iter()
                .map(|entry| entry.name)
                .collect()
        };
        assert_eq!(found(&request), vec!["a.rs"]);
        request.case_sensitive = true;
        assert!(found(&request).is_empty());
        request.under = Some("C:\\Work".into());
        assert_eq!(found(&request), vec!["a.rs"]);
        request.under = Some("C:\\missing".into());
        request.case_sensitive = false;
        assert!(found(&request).is_empty());
    }

    #[test]
    fn a_limit_stops_unranked_searches_early_with_the_same_results() {
        let index: SearchIndex = (0..50)
            .map(|i| record(&format!("/d/file{i}.txt")))
            .collect();
        let request = SearchRequest {
            query: Some("file".into()),
            limit: Some(3),
            ..Default::default()
        };
        let names: Vec<_> = index
            .search(&request)
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert_eq!(names, vec!["file0.txt", "file1.txt", "file2.txt"]);
    }
}
