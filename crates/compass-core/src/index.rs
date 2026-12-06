use crate::matcher::{extension_of, stem_signature, NameMatcher, Required};
use crate::postings::Postings;
use crate::rank::{unix_now, Match, Ranking};
use crate::{
    build_glob, compare_names, contains_glob_meta, fold, fold_chars, fold_eq, is_under,
    normalize_extensions, normalize_path, parse_attribute_filter, parse_date_filter, parse_kind,
    parse_size_filter, trigram_keys, validate_query, Entry, EntryKind, FileName, NameVisitor,
    PathFilter, SearchRequest,
};
use anyhow::Result;
use hashbrown::hash_map::DefaultHashBuilder;
use hashbrown::HashTable;
use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};

const NONE: u32 = u32::MAX;
const UNKNOWN_SIZE: u64 = u64::MAX;
const UNKNOWN_TIME: i64 = i64::MIN;

const BACKSLASH: u16 = 1 << 0;
const TRAILING_SLASH: u16 = 1 << 1;
const TRAILING_BACKSLASH: u16 = 1 << 2;
const DIRECTORY: u16 = 1 << 3;
const DEAD: u16 = 1 << 4;
const ODD_NAME: u16 = 1 << 5;
const NON_UNICODE: u16 = 1 << 6;
const UNPLACED: u16 = 1 << 7;

const NO_FILE: u64 = 0;

const MAX_NAME: usize = u16::MAX as usize;

const MAX_DEPTH: usize = 1024;

const ENOUGH_CANDIDATES: usize = 32;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoPath {
    Unknown(u64),
    NonUnicode,
    Broken,
}

#[derive(Clone, Copy, Debug)]
struct Slot {
    node: u32,
    attributes: u32,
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
    nodes: Vec<Node>,
    slots: Vec<Slot>,
    signatures: Vec<u32>,
    names: String,
    odd_names: HashMap<u32, Box<str>>,
    children: HashTable<u32>,
    hasher: DefaultHashBuilder,
    trigrams: HashMap<u64, Postings>,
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
                return node;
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
        node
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

    pub fn reserve(&mut self, records: usize, name_bytes: usize) {
        self.slots.reserve_exact(records);
        self.signatures.reserve_exact(records);
        self.nodes.reserve_exact(records + records / 8);
        self.names.reserve_exact(name_bytes + name_bytes / 8);
    }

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
        for volume in &mut self.volumes {
            volume
                .ids
                .shrink_to_fit(|&id| file_hash(hasher, nodes[id as usize].file));
        }
        self.displaced.shrink_to_fit();
    }

    pub fn memory_report(&self) -> MemoryReport {
        use std::mem::size_of;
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
            file_ids: self
                .volumes
                .iter()
                .map(|volume| buckets(volume.ids.capacity(), size_of::<u32>()))
                .sum(),
            trigrams: buckets(self.trigrams.capacity(), size_of::<(u64, Postings)>()),
            trigram_count: self.trigrams.len(),
            allocations: 6 + self.odd_names.len() + self.volumes.len(),
            ..MemoryReport::default()
        };
        for postings in self.trigrams.values() {
            report.trigrams += postings.heap_bytes();
            report.trigram_postings += postings.len();
            report.allocations += usize::from(postings.heap_bytes() > 0);
        }
        report
    }

    pub fn hide(&mut self, path: &str) {
        let key = crate::path_identity_key(path);
        if !self.hidden.contains(&key) {
            self.hidden.push(key);
        }
    }

    pub fn reveal(&mut self, path: &str) {
        let key = crate::path_identity_key(path);
        self.hidden.retain(|hidden| *hidden != key);
    }

    pub fn hidden(&self) -> &[String] {
        &self.hidden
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
        let hidden: Vec<u32> = self
            .hidden
            .iter()
            .filter_map(|path| self.find_node(path))
            .collect();
        let under_node = match under {
            Some(root) if !request.case_sensitive => match self.find_node(root) {
                Some(node) => Some(node),
                None => return Ok(Vec::new()),
            },
            _ => None,
        };
        let under_text = under.filter(|_| request.case_sensitive);

        let (matcher, required) = NameMatcher::compile(request)?;
        let admitted = matcher.as_fuzzy().and_then(|fuzzy| fuzzy.stem_filter());

        let candidates = if let Some(fuzzy) = matcher.as_fuzzy() {
            self.fuzzy_candidates(&fuzzy.folded_query(), fuzzy.max_edits())
        } else if let Some(fuzzy) = matcher.tolerance() {
            self.fuzzy_candidates(&fuzzy.folded_query(), fuzzy.max_edits())
                .and_then(|near| {
                    let contained = self.required_candidates(&required)?;
                    Some(merge_sorted(&contained, &near))
                })
        } else {
            self.required_candidates(&required)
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

        let stop_at = if request.fuzzy || request.rank {
            None
        } else {
            request.limit
        };
        let mut ranking = request
            .rank
            .then(|| Ranking::new(&matcher, request.limit, unix_now()));
        let mut path = String::new();
        let mut scratch = String::new();
        let mut chain = Vec::new();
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
            if hidden.iter().any(|&root| self.is_within(slot.node, root)) {
                continue;
            }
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
            let signature = self.signatures[id as usize];
            let typos = ranking.as_ref().is_none_or(Ranking::typos_can_enter);
            let Some(distance) = matcher.distance_with(name, Some(signature), typos, &mut scratch)
            else {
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
            if let Some(ranking) = &mut ranking {
                ranking.offer(
                    Match {
                        slot: id,
                        name,
                        is_dir,
                        attributes: slot.attributes,
                        modified: (slot.modified != UNKNOWN_TIME).then_some(slot.modified),
                        distance,
                        parent: self.nodes[slot.node as usize].parent,
                    },
                    || self.ancestor_names(slot.node),
                );
            } else {
                matched.push((id, distance));
            }
        }

        if let Some(ranking) = ranking {
            return Ok(ranking.finish(|id| self.entry(id, &mut chain)));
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

    fn fuzzy_candidates(&self, folded_query: &str, max_edits: usize) -> Option<Vec<u32>> {
        let grams = trigram_keys(folded_query);
        let minimum_overlap = grams.len().saturating_sub(max_edits.saturating_mul(4));
        if minimum_overlap == 0 {
            return None;
        }
        let mut shared = vec![0u8; self.slots.len()];
        for gram in &grams {
            if let Some(postings) = self.trigrams.get(gram) {
                for id in postings.iter() {
                    let count = &mut shared[id as usize];
                    *count = count.saturating_add(1);
                }
            }
        }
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
            size: (record.size != UNKNOWN_SIZE).then_some(record.size),
            created: (record.created != UNKNOWN_TIME).then_some(record.created),
            modified: (record.modified != UNKNOWN_TIME).then_some(record.modified),
            is_dir: self.nodes[record.node as usize].flags & DIRECTORY != 0,
            attributes: record.attributes,
        }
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
        let hash = component_hash(&self.hasher, parent, name);
        let (nodes, names) = (&self.nodes, &self.names);
        self.children
            .find(hash, |&id| {
                let node = &nodes[id as usize];
                node.parent == parent && fold_eq(node_name(names, node), name)
            })
            .copied()
    }

    fn find_node(&self, path: &str) -> Option<u32> {
        let (trimmed, _) = trim_trailing(path);
        let mut node = NONE;
        for (_, name) in components(trimmed) {
            node = self.find_child(node, name)?;
        }
        Some(node)
    }

    fn place<'a>(&mut self, path: &'a str) -> (u32, u16, &'a str) {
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
        let hash = node_hash(&self.nodes, &self.names, &self.hasher, node);
        let (nodes, names, hasher) = (&self.nodes, &self.names, &self.hasher);
        self.children
            .insert_unique(hash, node, |&id| node_hash(nodes, names, hasher, id));
    }

    fn unkey(&mut self, node: u32) {
        let hash = node_hash(&self.nodes, &self.names, &self.hasher, node);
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
        }
        self.odd_names.remove(&slot);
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
        const UNKNOWN: u8 = 0;
        const DOOMED: u8 = 1;
        const SPARED: u8 = 2;
        let mut fate = vec![UNKNOWN; self.nodes.len()];
        for &root in &roots {
            fate[root as usize] = DOOMED;
        }
        let mut chain = Vec::new();
        for id in 0..self.nodes.len() as u32 {
            let mut current = id;
            let verdict = loop {
                if current == NONE || chain.len() > self.nodes.len() {
                    break SPARED;
                }
                match fate[current as usize] {
                    UNKNOWN => {
                        chain.push(current);
                        current = self.nodes[current as usize].parent;
                    }
                    known => break known,
                }
            };
            for node in chain.drain(..) {
                fate[node as usize] = verdict;
            }
        }
        for id in 0..self.nodes.len() as u32 {
            if fate[id as usize] != DOOMED || self.nodes[id as usize].flags & DEAD != 0 {
                continue;
            }
            let slot = self.nodes[id as usize].slot;
            if slot != NONE {
                self.free_slot(slot);
            }
        }
        for id in 0..self.nodes.len() as u32 {
            if fate[id as usize] == DOOMED {
                self.prune(id);
            }
        }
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
        for volume in &mut self.volumes {
            volume.root = renumber(volume.root);
            for node in volume.ids.iter_mut() {
                *node = renumbered[*node as usize];
            }
        }
        drop(renumbered);
        self.nodes = nodes;
        self.slots = slots;
        self.signatures = signatures;
        self.names = names;
        self.odd_names = odd_names;
        self.garbage = 0;
        self.name_garbage = 0;
        self.parent_cache = None;

        self.children = HashTable::with_capacity(self.nodes.len());
        for id in 0..self.nodes.len() as u32 {
            if self.nodes[id as usize].flags & UNPLACED == 0 {
                self.key(id);
            }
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

impl SearchIndex {
    pub fn add_volume(&mut self, root: &str, root_file: u64) -> VolumeId {
        let (trimmed, _) = trim_trailing(root);
        let node = self.place_components(trimmed);
        self.parent_cache = None;
        let volume = match self.volumes.iter().position(|volume| volume.root == node) {
            Some(known) => VolumeId(known as u32),
            None => {
                self.volumes.push(Volume {
                    root: node,
                    root_text: root.into(),
                    backslash: root.contains('\\') || !root.contains('/'),
                    ids: HashTable::new(),
                });
                VolumeId(self.volumes.len() as u32 - 1)
            }
        };
        if self.nodes[node as usize].file != root_file {
            self.forget_file(node);
            if root_file != NO_FILE {
                self.attach(node, volume, root_file);
            }
        }
        volume
    }

    pub fn volume_at(&self, root: &str) -> Option<VolumeId> {
        let key = crate::path_identity_key(root);
        self.volumes
            .iter()
            .position(|volume| crate::path_identity_key(&volume.root_text) == key)
            .map(|at| VolumeId(at as u32))
    }

    pub fn file_count(&self, volume: VolumeId) -> usize {
        self.volumes
            .get(volume.0 as usize)
            .map_or(0, |volume| volume.ids.len())
    }

    pub fn knows_file(&self, volume: VolumeId, file: u64) -> bool {
        self.primary(volume, file)
            .is_some_and(|node| self.nodes[node as usize].flags & UNPLACED == 0)
    }

    pub fn name_count(&self, volume: VolumeId, file: u64) -> usize {
        let Some(first) = self.primary(volume, file) else {
            return 0;
        };
        if self.nodes[first as usize].flags & UNPLACED != 0 {
            return 0;
        }
        self.ring(first).count()
    }

    pub fn names_of(&self, volume: VolumeId, file: u64) -> Vec<FileName> {
        let Some(first) = self.primary(volume, file) else {
            return Vec::new();
        };
        self.ring(first)
            .filter_map(|node| self.name_at(volume, node))
            .map(|(parent, name, unicode)| FileName {
                parent,
                name: name.to_owned(),
                unicode,
            })
            .collect()
    }

    pub fn has_name(&self, volume: VolumeId, file: u64, parent: u64, name: &str) -> bool {
        file != NO_FILE
            && self
                .known_directory(volume, parent)
                .and_then(|parent| self.find_child(parent, name))
                .is_some_and(|node| {
                    self.nodes[node as usize].file == file && self.name_of(node) == clip(name)
                })
    }

    pub fn add_name(
        &mut self,
        volume: VolumeId,
        file: u64,
        parent: u64,
        name: &str,
        unicode: bool,
    ) -> bool {
        if file == NO_FILE || volume.0 as usize >= self.volumes.len() {
            return false;
        }
        let name = clip(name);
        let parent_node = self.directory_node(volume, parent);
        if let Some(first) = self.primary(volume, file) {
            if self.nodes[first as usize].flags & UNPLACED != 0 {
                self.move_node(first, parent_node, name, unicode, volume);
                return true;
            }
        }
        match self.find_child(parent_node, name) {
            Some(node) if self.nodes[node as usize].file == file => {
                let respelled = self.name_of(node) != name || self.is_unicode(node) != unicode;
                self.rename(node, name);
                self.set_unicode(node, unicode);
                respelled
            }
            Some(node) => {
                if self.nodes[node as usize].file != NO_FILE {
                    self.displace(node);
                }
                self.rename(node, name);
                self.set_unicode(node, unicode);
                self.attach(node, volume, file);
                true
            }
            None => {
                let backslash = self.volumes[volume.0 as usize].backslash;
                let node = self.add_child(parent_node, backslash, name);
                self.set_unicode(node, unicode);
                self.attach(node, volume, file);
                true
            }
        }
    }

    pub fn set_name(
        &mut self,
        volume: VolumeId,
        file: u64,
        parent: u64,
        name: &str,
        unicode: bool,
    ) -> bool {
        let Some(first) = self.primary(volume, file) else {
            return self.add_name(volume, file, parent, name, unicode);
        };
        let name = clip(name);
        let parent_node = self.directory_node(volume, parent);
        let record = &self.nodes[first as usize];
        if record.next_name == first
            && record.flags & UNPLACED == 0
            && record.parent == parent_node
            && self.name_of(first) == name
            && self.is_unicode(first) == unicode
        {
            return false;
        }
        let others: Vec<u32> = self.ring(first).skip(1).collect();
        for node in others {
            self.forget_file(node);
            self.prune(node);
        }
        self.move_node(first, parent_node, name, unicode, volume);
        true
    }

    pub fn remove_name(&mut self, volume: VolumeId, file: u64, parent: u64, name: &str) -> bool {
        let node = self
            .known_directory(volume, parent)
            .and_then(|parent| self.find_child(parent, name));
        match node {
            Some(node) if file != NO_FILE && self.nodes[node as usize].file == file => {
                self.forget_file(node);
                self.prune(node);
                true
            }
            _ => false,
        }
    }

    pub fn remove_file(&mut self, volume: VolumeId, file: u64) {
        let mut guard = self.nodes.len();
        while let Some(node) = self.primary(volume, file) {
            self.forget_file(node);
            self.prune(node);
            guard -= 1;
            if guard == 0 {
                break;
            }
        }
    }

    pub fn forget_volume(&mut self, volume: VolumeId) {
        let Some(known) = self.volumes.get_mut(volume.0 as usize) else {
            return;
        };
        let firsts: Vec<u32> = std::mem::take(&mut known.ids).into_iter().collect();
        let mut nodes = Vec::new();
        for first in firsts {
            nodes.extend(self.ring(first));
        }
        for &node in &nodes {
            let record = &mut self.nodes[node as usize];
            record.file = NO_FILE;
            record.next_name = NONE;
        }
        for node in nodes {
            self.prune(node);
        }
        self.displaced.retain(|&(owner, _)| owner != volume);
        self.parent_cache = None;
        self.maybe_compact();
    }

    pub fn file_path(&self, volume: VolumeId, file: u64) -> Result<String, NoPath> {
        let Some(known) = self.volumes.get(volume.0 as usize) else {
            return Err(NoPath::Broken);
        };
        let Some(node) = self.primary(volume, file) else {
            return Err(NoPath::Unknown(file));
        };
        if node == known.root {
            return Ok(known.root_text.to_string());
        }
        let mut chain = Vec::new();
        let mut current = node;
        while current != NONE {
            let record = &self.nodes[current as usize];
            if record.flags & UNPLACED != 0 {
                return Err(match record.file {
                    NO_FILE => NoPath::Broken,
                    unknown => NoPath::Unknown(unknown),
                });
            }
            if record.flags & NON_UNICODE != 0 {
                return Err(NoPath::NonUnicode);
            }
            if chain.len() >= MAX_DEPTH {
                return Err(NoPath::Broken);
            }
            chain.push(current);
            current = record.parent;
        }
        let mut path = String::new();
        for (position, &id) in chain.iter().rev().enumerate() {
            if position > 0 {
                path.push(separator(self.nodes[id as usize].flags));
            }
            path.push_str(self.name_of(id));
        }
        Ok(path)
    }

    pub fn place_file(&mut self, volume: VolumeId, file: u64, path: &str) {
        let Some(root) = self.volumes.get(volume.0 as usize).map(|known| known.root) else {
            return;
        };
        if file == NO_FILE {
            return;
        }
        let (trimmed, _) = trim_trailing(path);
        let (parent, last) = match trimmed.rfind(['/', '\\']) {
            None => (NONE, trimmed),
            Some(split) => (
                self.place_components(&trimmed[..split]),
                &trimmed[split + 1..],
            ),
        };
        self.parent_cache = None;
        if self.find_child(parent, last) == Some(root) {
            return;
        }
        let node = match self.primary(volume, file) {
            Some(node) => node,
            None => {
                let node = self.new_node(NONE, "", UNPLACED);
                self.attach(node, volume, file);
                node
            }
        };
        self.move_node(node, parent, last, true, volume);
    }

    pub fn insert_identified(&mut self, entry: Entry, volume: VolumeId, file: u64) -> bool {
        let node = self.insert_at(entry);
        if file == NO_FILE || volume.0 as usize >= self.volumes.len() {
            return false;
        }
        if self.nodes[node as usize].file == file {
            return false;
        }
        if self.nodes[node as usize].file != NO_FILE {
            self.displace(node);
        }
        let known = self.primary(volume, file);
        if let Some(first) = known {
            if self.nodes[first as usize].flags & UNPLACED != 0 {
                self.forget_file(first);
                self.absorb(first, node);
                self.attach(node, volume, file);
                return false;
            }
        }
        self.attach(node, volume, file);
        known.is_some()
    }

    pub fn clear_records_under(&mut self, files: &[(VolumeId, u64)]) {
        let roots: Vec<u32> = files
            .iter()
            .filter_map(|&(volume, file)| self.primary(volume, file))
            .collect();
        self.remove_under(roots);
        self.maybe_compact();
    }

    pub fn for_each_name(&self, volume: VolumeId, visit: &mut NameVisitor<'_>) {
        let Some(known) = self.volumes.get(volume.0 as usize) else {
            return;
        };
        let mut files: Vec<(u64, u32)> = known
            .ids
            .iter()
            .map(|&node| (self.nodes[node as usize].file, node))
            .collect();
        files.sort_unstable_by_key(|&(file, _)| file as i64);
        for (file, first) in files {
            for node in self.ring(first) {
                if let Some((parent, name, unicode)) = self.name_at(volume, node) {
                    visit(file, parent, name, unicode);
                }
            }
        }
    }

    pub fn add_names<'a>(
        &mut self,
        volume: VolumeId,
        count: usize,
        row: impl Fn(usize) -> (u64, u64, &'a str, bool),
    ) {
        const NEW: u8 = 0;
        const WAITING: u8 = 1;
        const DONE: u8 = 2;
        let mut first_row: HashMap<u64, u32> = HashMap::with_capacity(count);
        for index in 0..count {
            first_row.entry(row(index).0).or_insert(index as u32);
        }
        let mut state = vec![NEW; count];
        let mut pending = Vec::new();
        for start in 0..count {
            if state[start] != NEW {
                continue;
            }
            pending.push(start);
            while let Some(&index) = pending.last() {
                let (file, parent, name, unicode) = row(index);
                if state[index] == NEW {
                    state[index] = WAITING;
                    if self.known_directory(volume, parent).is_none() {
                        if let Some(&parent_row) = first_row.get(&parent) {
                            if state[parent_row as usize] == NEW {
                                pending.push(parent_row as usize);
                                continue;
                            }
                        }
                    }
                }
                self.add_name(volume, file, parent, name, unicode);
                state[index] = DONE;
                pending.pop();
            }
        }
    }

    pub fn take_displaced(&mut self) -> Vec<(VolumeId, u64)> {
        std::mem::take(&mut self.displaced)
    }

    fn primary(&self, volume: VolumeId, file: u64) -> Option<u32> {
        if file == NO_FILE {
            return None;
        }
        let nodes = &self.nodes;
        self.volumes
            .get(volume.0 as usize)?
            .ids
            .find(file_hash(&self.hasher, file), |&node| {
                nodes[node as usize].file == file
            })
            .copied()
    }

    fn ring(&self, first: u32) -> impl Iterator<Item = u32> + '_ {
        let mut next = Some(first);
        let mut steps = 0usize;
        std::iter::from_fn(move || {
            let node = next?;
            steps += 1;
            let following = self.nodes[node as usize].next_name;
            next = (following != first && following != NONE && steps <= self.nodes.len())
                .then_some(following);
            Some(node)
        })
    }

    fn name_at(&self, volume: VolumeId, node: u32) -> Option<(u64, &str, bool)> {
        let root = self.volumes[volume.0 as usize].root;
        let record = &self.nodes[node as usize];
        if node == root || record.flags & UNPLACED != 0 || record.parent == NONE {
            return None;
        }
        let parent = self.nodes[record.parent as usize].file;
        if parent == NO_FILE && record.parent != root {
            return None;
        }
        Some((parent, self.name_of(node), record.flags & NON_UNICODE == 0))
    }

    fn is_unicode(&self, node: u32) -> bool {
        self.nodes[node as usize].flags & NON_UNICODE == 0
    }

    fn set_unicode(&mut self, node: u32, unicode: bool) {
        let flags = &mut self.nodes[node as usize].flags;
        if unicode {
            *flags &= !NON_UNICODE;
        } else {
            *flags |= NON_UNICODE;
        }
    }

    fn known_directory(&self, volume: VolumeId, file: u64) -> Option<u32> {
        if file == NO_FILE {
            let root = self.volumes.get(volume.0 as usize)?.root;
            return (self.nodes[root as usize].file == NO_FILE).then_some(root);
        }
        self.primary(volume, file)
    }

    fn directory_node(&mut self, volume: VolumeId, file: u64) -> u32 {
        if let Some(node) = self.known_directory(volume, file) {
            return node;
        }
        let node = self.new_node(NONE, "", UNPLACED);
        if file != NO_FILE {
            self.attach(node, volume, file);
        }
        node
    }

    fn attach(&mut self, node: u32, volume: VolumeId, file: u64) {
        match self.primary(volume, file) {
            Some(first) => {
                let last = self.ring(first).last().unwrap_or(first);
                self.nodes[last as usize].next_name = node;
                self.nodes[node as usize].next_name = first;
            }
            None => {
                self.nodes[node as usize].next_name = node;
                let hash = file_hash(&self.hasher, file);
                let (nodes, hasher) = (&self.nodes, &self.hasher);
                self.volumes[volume.0 as usize]
                    .ids
                    .insert_unique(hash, node, |&id| file_hash(hasher, nodes[id as usize].file));
            }
        }
        self.nodes[node as usize].file = file;
    }

    fn forget_file(&mut self, node: u32) {
        let file = self.nodes[node as usize].file;
        if file == NO_FILE {
            return;
        }
        let next = self.nodes[node as usize].next_name;
        let alone = next == node || next == NONE;
        if !alone {
            let previous = self.ring(node).last().unwrap_or(node);
            self.nodes[previous as usize].next_name = next;
        }
        let hash = file_hash(&self.hasher, file);
        for volume in &mut self.volumes {
            if let Ok(found) = volume.ids.find_entry(hash, |&id| id == node) {
                if alone {
                    found.remove();
                } else {
                    *found.into_mut() = next;
                }
                break;
            }
        }
        let record = &mut self.nodes[node as usize];
        record.file = NO_FILE;
        record.next_name = NONE;
    }

    fn displace(&mut self, node: u32) {
        let file = self.nodes[node as usize].file;
        let volume = (0..self.volumes.len() as u32)
            .map(VolumeId)
            .find(|&volume| {
                self.primary(volume, file)
                    .is_some_and(|first| self.ring(first).any(|other| other == node))
            });
        if let Some(volume) = volume {
            self.displaced.push((volume, file));
        }
        self.forget_file(node);
    }

    fn move_node(
        &mut self,
        node: u32,
        new_parent: u32,
        name: &str,
        unicode: bool,
        volume: VolumeId,
    ) {
        self.parent_cache = None;
        if new_parent == node || self.is_within(new_parent, node) {
            self.unplace(node);
            return;
        }
        let placed = self.nodes[node as usize].flags & UNPLACED == 0;
        let old_parent = self.nodes[node as usize].parent;
        let occupant = self
            .find_child(new_parent, name)
            .filter(|&other| other != node);
        if placed {
            self.unkey(node);
            if old_parent != NONE {
                self.nodes[old_parent as usize].children -= 1;
            }
        }
        let name_start = u32::try_from(self.names.len()).expect("Compass index names exceed 4 GiB");
        make_text_room(&mut self.names, name.len());
        self.names.push_str(name);
        let backslash = self.volumes[volume.0 as usize].backslash;
        let record = &mut self.nodes[node as usize];
        self.name_garbage += record.name_len as usize;
        record.parent = new_parent;
        record.name_start = name_start;
        record.name_len = name.len() as u16;
        record.flags &= !(UNPLACED | NON_UNICODE | BACKSLASH);
        if backslash {
            record.flags |= BACKSLASH;
        }
        if !unicode {
            record.flags |= NON_UNICODE;
        }
        if new_parent != NONE {
            self.nodes[new_parent as usize].children += 1;
        }
        if let Some(occupant) = occupant {
            self.absorb(occupant, node);
        }
        self.key(node);
        if placed && old_parent != NONE && old_parent != new_parent {
            self.prune(old_parent);
        }
        if !self.has_path(node) {
            self.remove_under(vec![node]);
        }
    }

    fn has_path(&self, node: u32) -> bool {
        let mut current = node;
        let mut depth = 0;
        while current != NONE {
            let record = &self.nodes[current as usize];
            if record.flags & (UNPLACED | NON_UNICODE) != 0 || depth > MAX_DEPTH {
                return false;
            }
            depth += 1;
            current = record.parent;
        }
        true
    }

    fn unplace(&mut self, node: u32) {
        if self.nodes[node as usize].flags & UNPLACED != 0
            || self.volumes.iter().any(|volume| volume.root == node)
        {
            return;
        }
        self.remove_under(vec![node]);
        if self.nodes[node as usize].flags & DEAD != 0 {
            return;
        }
        let parent = self.nodes[node as usize].parent;
        self.unkey(node);
        let record = &mut self.nodes[node as usize];
        record.parent = NONE;
        record.name_len = 0;
        record.flags |= UNPLACED;
        if parent != NONE {
            self.nodes[parent as usize].children -= 1;
            self.prune(parent);
        }
        self.parent_cache = None;
    }

    fn absorb(&mut self, from: u32, into: u32) {
        self.parent_cache = None;
        if self.nodes[from as usize].children > 0 {
            let children: Vec<u32> = (0..self.nodes.len() as u32)
                .filter(|&id| {
                    let node = &self.nodes[id as usize];
                    node.parent == from && node.flags & DEAD == 0 && id != into
                })
                .collect();
            for child in children {
                let twin = self
                    .find_child(into, self.name_of(child))
                    .filter(|&twin| twin != child);
                match twin {
                    Some(twin) => self.absorb(child, twin),
                    None => {
                        self.unkey(child);
                        self.nodes[from as usize].children -= 1;
                        self.nodes[child as usize].parent = into;
                        self.nodes[into as usize].children += 1;
                        self.key(child);
                    }
                }
            }
        }
        let slot = self.nodes[from as usize].slot;
        if slot != NONE {
            if self.nodes[into as usize].slot == NONE {
                const OF_THE_RECORD: u16 =
                    DIRECTORY | ODD_NAME | TRAILING_SLASH | TRAILING_BACKSLASH;
                let carried = self.nodes[from as usize].flags & OF_THE_RECORD;
                self.nodes[from as usize].slot = NONE;
                let target = &mut self.nodes[into as usize];
                target.slot = slot;
                target.flags = (target.flags & !OF_THE_RECORD) | carried;
                self.slots[slot as usize].node = into;
            } else {
                self.free_slot(slot);
            }
        }
        if self.nodes[from as usize].file != NO_FILE {
            if self.nodes[into as usize].file == NO_FILE {
                let file = self.nodes[from as usize].file;
                let volume = (0..self.volumes.len() as u32)
                    .map(VolumeId)
                    .find(|&volume| {
                        self.primary(volume, file)
                            .is_some_and(|first| self.ring(first).any(|other| other == from))
                    });
                self.forget_file(from);
                if let Some(volume) = volume {
                    self.attach(into, volume, file);
                }
            } else {
                self.displace(from);
            }
        }
        let parent = self.nodes[from as usize].parent;
        self.unlink(from);
        if parent != NONE && self.nodes[from as usize].flags & UNPLACED == 0 {
            self.nodes[parent as usize].children -= 1;
        }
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

fn separator(flags: u16) -> char {
    if flags & BACKSLASH != 0 {
        '\\'
    } else {
        '/'
    }
}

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

fn trim_trailing(path: &str) -> (&str, u16) {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let trailing = match path.as_bytes().get(trimmed.len()) {
        Some(b'\\') => TRAILING_BACKSLASH,
        Some(_) => TRAILING_SLASH,
        None => 0,
    };
    (trimmed, trailing)
}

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
mod tests;
