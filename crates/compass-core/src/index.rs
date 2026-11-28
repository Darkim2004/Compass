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

/// No node, no parent, or no slot.
const NONE: u32 = u32::MAX;
const UNKNOWN_SIZE: u64 = u64::MAX;
const UNKNOWN_TIME: i64 = i64::MIN;

// `Node::flags`.
/// The separator before this component is `\` rather than `/`.
const BACKSLASH: u16 = 1 << 0;
/// The record's path ended with `/` (such as `/`) or `\` (such as `C:\`).
const TRAILING_SLASH: u16 = 1 << 1;
const TRAILING_BACKSLASH: u16 = 1 << 2;
/// The record at this node is a directory.
const DIRECTORY: u16 = 1 << 3;
/// Pruned: no longer reachable, awaiting compaction.
const DEAD: u16 = 1 << 4;
/// The record at this node has an entry in `odd_names`.
const ODD_NAME: u16 = 1 << 5;
/// The name is a lossy stand-in for one that is not valid Unicode, so no
/// path can be built through this node.
const NON_UNICODE: u16 = 1 << 6;
/// A file known only by its ID (something named it as a parent): it has no
/// name and no parent yet, and is not in the `children` table.
const UNPLACED: u16 = 1 << 7;

/// No file ID. Neither NTFS (whose IDs carry a sequence number that starts
/// at one) nor a Unix file system (inode zero) uses it.
const NO_FILE: u64 = 0;

/// The longest component a node stores, in bytes. No file system has names
/// near this long; a longer one is cut at a character boundary.
const MAX_NAME: usize = u16::MAX as usize;

/// Parent chains deeper than this are treated as broken.
const MAX_DEPTH: usize = 1024;

/// Trigram intersection stops narrowing once this few candidates are left.
const ENOUGH_CANDIDATES: usize = 32;

/// Compaction waits for at least this much garbage.
const MIN_GARBAGE: usize = 256;

/// Bytes of names no node refers to any more (left by renames) are
/// reclaimed once they are at least this many and half of all names.
const MIN_NAME_GARBAGE: usize = 1 << 20;

#[derive(Clone, Copy, Debug)]
struct Node {
    parent: u32,
    name_start: u32,
    /// The record whose path ends at this node, or `NONE`.
    slot: u32,
    /// Live child nodes, so a node with none can be removed at once.
    children: u32,
    /// The next node of the same file (a file with hard links has one node
    /// per name), in a ring; `NONE` when the node has no file ID.
    next_name: u32,
    name_len: u16,
    flags: u16,
    /// The ID of the file this component names on its volume, or `NO_FILE`.
    file: u64,
}

// Half a million of these are the bulk of the index's fixed-size part.
const _: () = assert!(std::mem::size_of::<Node>() == 32);

/// A volume whose files are known by ID as well as by path; see
/// [`SearchIndex::add_volume`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct VolumeId(u32);

struct Volume {
    /// The node of the volume's root directory.
    root: u32,
    /// The root's path as it was given, such as `C:\`.
    root_text: Box<str>,
    /// Whether names below the root are joined with `\`.
    backslash: bool,
    /// One node of each known file, found by the file's ID; the file's
    /// other names follow through `Node::next_name`.
    ids: HashTable<u32>,
}

/// Why a file known by ID has no path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoPath {
    /// This file (the one asked about, or an ancestor) is known only by
    /// its ID: where it is has to be asked of the file system.
    Unknown(u64),
    /// A component is not valid Unicode.
    NonUnicode,
    /// The parent chain is broken or too deep.
    Broken,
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
    /// The tables finding a node by its file's ID, one per volume.
    pub file_ids: usize,
    /// Separate heap blocks, each of which also costs allocator overhead.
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
    /// Bytes of `names` that renamed nodes no longer use.
    name_garbage: usize,
    /// The parent text and node of the last insertion. Scans insert
    /// directory by directory, so most insertions skip resolving the parent.
    parent_cache: Option<(String, u32)>,
    /// Volumes whose files are also known by ID; see `add_volume`.
    volumes: Vec<Volume>,
    /// Files that lost a name to another file since `take_displaced`.
    displaced: Vec<(VolumeId, u64)>,
    /// Paths whose subtrees `search` does not return (`hide`): records
    /// staged there are kept and changed as any others, but not served
    /// until they are revealed.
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
        self.insert_at(entry);
    }

    /// `insert`, returning the node of the record.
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
        for volume in &mut self.volumes {
            volume
                .ids
                .shrink_to_fit(|&id| file_hash(hasher, nodes[id as usize].file));
        }
        self.displaced.shrink_to_fit();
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

    /// Keep the subtree at `path` (and whatever is added under it later)
    /// out of `search` until `reveal`: what is staged there, say a volume
    /// read back before it is verified, is indexed and kept up to date but
    /// not served. Every other operation sees it as usual.
    pub fn hide(&mut self, path: &str) {
        let key = crate::path_identity_key(path);
        if !self.hidden.contains(&key) {
            self.hidden.push(key);
        }
    }

    /// Serve the subtree at `path` again, at once (see `hide`).
    pub fn reveal(&mut self, path: &str) {
        let key = crate::path_identity_key(path);
        self.hidden.retain(|hidden| *hidden != key);
    }

    /// The paths kept out of `search` (`hide`), as path identity keys.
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
        // Staged subtrees (`hide`), by node: a candidate under one is never
        // a result, so the ranking of the rest stays exact.
        let hidden: Vec<u32> = self
            .hidden
            .iter()
            .filter_map(|path| self.find_node(path))
            .collect();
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
        let candidates = if let Some(fuzzy) = matcher.as_fuzzy() {
            self.fuzzy_candidates(&fuzzy.folded_query(), fuzzy.max_edits())
        } else if let Some(fuzzy) = matcher.tolerance() {
            // Names near the query, and names containing it. A short query
            // has no fuzzy candidates (every record is one), and then the
            // postings of the substring part need not be read.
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

        // Without ranking, matching can stop at the limit.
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
            if hidden.iter().any(|&root| self.is_within(slot.node, root)) {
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
            let signature = self.signatures[id as usize];
            // A ranked fuzzy query whose best kept matches no typo can
            // beat stops computing edit distances.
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

    /// The names of the ancestors of `node`, nearest first, as its path
    /// spells them (at most `MAX_DEPTH`).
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
        let name = clip(name);
        let id = self.new_node(parent, name, if backslash { BACKSLASH } else { 0 });
        if parent != NONE {
            self.nodes[parent as usize].children += 1;
        }
        self.key(id);
        id
    }

    /// A node outside the `children` table, which the caller adds it to
    /// unless it is to stay unplaced.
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

    /// Enter a node in the `children` table under its parent and name.
    fn key(&mut self, node: u32) {
        let hash = node_hash(&self.nodes, &self.names, &self.hasher, node);
        let (nodes, names, hasher) = (&self.nodes, &self.names, &self.hasher);
        self.children
            .insert_unique(hash, node, |&id| node_hash(nodes, names, hasher, id));
    }

    /// Take a node out of the `children` table; it must still have the
    /// parent and name it was entered under.
    fn unkey(&mut self, node: u32) {
        let hash = node_hash(&self.nodes, &self.names, &self.hasher, node);
        if let Ok(found) = self.children.find_entry(hash, |&id| id == node) {
            found.remove();
        }
    }

    /// Respell a node's name. `name` folds to the same text, so the node's
    /// hash is unchanged.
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
            // The old spelling stays in the arena until compaction.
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

    /// Detach a node from the lookup table and mark it dead.
    fn unlink(&mut self, node: u32) {
        if self.nodes[node as usize].flags & UNPLACED == 0 {
            self.unkey(node);
        }
        self.nodes[node as usize].flags |= DEAD;
        self.garbage += 1;
    }

    /// Whether nothing needs `node` any more: it holds no record, has no
    /// children, names no file and is no volume's root. A file known only
    /// by its ID is kept just for the children placed under it.
    fn is_spare(&self, node: u32) -> bool {
        let record = &self.nodes[node as usize];
        record.slot == NONE
            && record.children == 0
            && record.flags & DEAD == 0
            && (record.file == NO_FILE || record.flags & UNPLACED != 0)
            && !self.volumes.iter().any(|volume| volume.root == node)
    }

    /// Remove `node` and then each ancestor, as long as nothing needs them
    /// (see `is_spare`).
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

    /// Remove the records at and below each path.
    fn remove_subtrees(&mut self, paths: &[String]) {
        let roots: Vec<u32> = paths
            .iter()
            .filter_map(|path| self.find_node(path))
            .filter(|&node| node != NONE)
            .collect();
        self.remove_under(roots);
    }

    /// Remove the records at and below each node. The nodes themselves go
    /// too, except those that name a file known by ID (and their
    /// ancestors): what the file system holds there is still known, only
    /// not indexed.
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
        // Whether each node lies at or below a root: unknown, yes or no.
        // A node's answer is its parent's, so each chain is walked once.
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
        // Leaves go first and take their emptied ancestors with them.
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

    /// Drop removed slots and pruned nodes, renumbering what is left in the
    /// same order, and rebuild the lookups. No record is copied as an
    /// `Entry`, so this needs little more than the index's own size.
    fn compact(&mut self) {
        // A node can come before its parent (a moved directory keeps its
        // number), so every node is numbered before any is rewritten.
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
            // A file's hash does not depend on its node's number.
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

/// Files known by ID.
///
/// On a volume registered with [`SearchIndex::add_volume`], a node can also
/// carry the ID of the file its component names (an NTFS file reference
/// number, say), and the volume finds that node again from the ID. The tree
/// of path components then doubles as the volume's namespace: a change
/// journal that reports changes by file ID and parent ID is followed in the
/// same nodes that searches rebuild paths from, instead of in a second copy
/// of every name. A node that names a file stays for as long as the file is
/// known, whether or not a record is indexed at its path, so files outside
/// the indexed scope cost a node each and nothing else.
///
/// A file with hard links has one node per name. A directory can be named
/// as a parent before anything else is known about it: it is then a node
/// without name or parent, under which its children are placed, until
/// [`SearchIndex::add_name`] or [`SearchIndex::place_file`] says where it
/// is.
///
/// Names are identified as paths are, without regard to case. Where two
/// files of one directory have names that differ only in case, the one
/// noted last has the name; the other is reported by
/// [`SearchIndex::take_displaced`].
impl SearchIndex {
    /// Register the volume whose root directory is at `root` (such as
    /// `C:\`) and has the ID `root_file`. Registering a root again returns
    /// the same volume.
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

    /// The volume registered at `root` (`add_volume`), if any, without
    /// registering it. Roots are told apart as paths are.
    pub fn volume_at(&self, root: &str) -> Option<VolumeId> {
        let key = crate::path_identity_key(root);
        self.volumes
            .iter()
            .position(|volume| crate::path_identity_key(&volume.root_text) == key)
            .map(|at| VolumeId(at as u32))
    }

    /// How many files of `volume` are known by ID.
    pub fn file_count(&self, volume: VolumeId) -> usize {
        self.volumes
            .get(volume.0 as usize)
            .map_or(0, |volume| volume.ids.len())
    }

    /// Whether `file` has at least one name (and is not merely known as
    /// some other file's parent).
    pub fn knows_file(&self, volume: VolumeId, file: u64) -> bool {
        self.primary(volume, file)
            .is_some_and(|node| self.nodes[node as usize].flags & UNPLACED == 0)
    }

    /// Under how many names `file` is known.
    pub fn name_count(&self, volume: VolumeId, file: u64) -> usize {
        let Some(first) = self.primary(volume, file) else {
            return 0;
        };
        if self.nodes[first as usize].flags & UNPLACED != 0 {
            return 0;
        }
        self.ring(first).count()
    }

    /// Every known name of `file`, first known first. A name whose
    /// directory is not known by ID (the file was placed by path) is left
    /// out.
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

    /// Whether `file` is known under exactly this name in directory
    /// `parent`.
    pub fn has_name(&self, volume: VolumeId, file: u64, parent: u64, name: &str) -> bool {
        file != NO_FILE
            && self
                .known_directory(volume, parent)
                .and_then(|parent| self.find_child(parent, name))
                .is_some_and(|node| {
                    self.nodes[node as usize].file == file && self.name_of(node) == clip(name)
                })
    }

    /// Note that `file` has the name `name` in directory `parent`, keeping
    /// its other names. Returns false when it was already known under
    /// exactly that name.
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
                // Known only by its ID until now: this is where it is.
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

    /// Give `file` exactly one name, `name` in directory `parent`, dropping
    /// any others: what a directory, which cannot have hard links, is
    /// renamed or moved by. Everything known below it moves with it,
    /// records included. Returns false when nothing changed.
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

    /// Forget one name of `file`. Returns false if it was not known.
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

    /// Forget `file` and all its names.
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

    /// Forget every file `volume` knows by ID, as for a volume that is gone:
    /// the nodes that only named a file go, with the ancestors nothing else
    /// needs. Records are not touched; a node that holds one stays, without
    /// its ID, until the record is removed (`delete_subtree` of the root).
    /// The volume stays registered, knowing nothing, so that registering
    /// its root again finds it.
    pub fn forget_volume(&mut self, volume: VolumeId) {
        let Some(known) = self.volumes.get_mut(volume.0 as usize) else {
            return;
        };
        let firsts: Vec<u32> = std::mem::take(&mut known.ids).into_iter().collect();
        let mut nodes = Vec::new();
        for first in firsts {
            nodes.extend(self.ring(first));
        }
        // Taken out of the table above, so each node is let go directly.
        for &node in &nodes {
            let record = &mut self.nodes[node as usize];
            record.file = NO_FILE;
            record.next_name = NONE;
        }
        for node in nodes {
            // A node pruned already, as an ancestor of another, is dead.
            self.prune(node);
        }
        self.displaced.retain(|&(owner, _)| owner != volume);
        self.parent_cache = None;
        self.maybe_compact();
    }

    /// The path of `file` (by its first known name).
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

    /// Note that the file system says `file` (a directory) is at `path`.
    /// This is for a file that [`SearchIndex::file_path`] reports as
    /// unknown: whatever was placed under it by ID is then found at that
    /// path.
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

    /// [`SearchIndex::insert`] for a record whose file ID is known: the
    /// record's path is noted as a name of `file`. Returns true when that
    /// made it one more name of a file already known under another: a hard
    /// link.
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
                // Known only by its ID until now: what was placed under it
                // belongs here.
                self.forget_file(first);
                self.absorb(first, node);
                self.attach(node, volume, file);
                return false;
            }
        }
        self.attach(node, volume, file);
        known.is_some()
    }

    /// Remove the records at and below each of `files`, keeping what is
    /// known of the files themselves. For directories that moved: their
    /// records moved with them and are indexed again from the disk.
    pub fn clear_records_under(&mut self, files: &[(VolumeId, u64)]) {
        let roots: Vec<u32> = files
            .iter()
            .filter_map(|&(volume, file)| self.primary(volume, file))
            .collect();
        self.remove_under(roots);
        self.maybe_compact();
    }

    /// Hand every name of every file known on `volume` to `visit`: the
    /// file's ID, its directory's, the name, and whether the name is valid
    /// Unicode. Files come in increasing order of ID taken as a signed
    /// integer, a file's names one after another, which is the order
    /// [`crate::Store::save_index`] wants them in. The root has no name.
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

    /// [`SearchIndex::add_name`] for `count` names at once, `row(i)` giving
    /// each as the file's ID, its directory's ID, the name and whether it
    /// is valid Unicode. The names may come in any order: each directory is
    /// placed before what it holds, so that nothing has to be moved
    /// afterwards.
    pub fn add_names<'a>(
        &mut self,
        volume: VolumeId,
        count: usize,
        row: impl Fn(usize) -> (u64, u64, &'a str, bool),
    ) {
        const NEW: u8 = 0;
        const WAITING: u8 = 1;
        const DONE: u8 = 2;
        // The first row of each file: where to look a parent up.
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
                        // A parent that is itself waiting closes a cycle,
                        // which the rows cannot resolve: it stays unknown.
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

    /// The files that lost a name to another file since the last call,
    /// because both had the same name but for its case.
    pub fn take_displaced(&mut self) -> Vec<(VolumeId, u64)> {
        std::mem::take(&mut self.displaced)
    }

    /// One node of `file`: the one its other names are reached from.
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

    /// The nodes of one file, starting with `first`.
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

    /// The name `node` gives its file: the directory's ID, the name and
    /// whether it is valid Unicode. `None` for the volume's root, for a
    /// file known only by its ID, and when the directory's own ID is not
    /// known.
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

    /// The node of directory `file`, if it is known. A volume whose root
    /// has no ID takes "no file" to mean its root.
    fn known_directory(&self, volume: VolumeId, file: u64) -> Option<u32> {
        if file == NO_FILE {
            let root = self.volumes.get(volume.0 as usize)?.root;
            return (self.nodes[root as usize].file == NO_FILE).then_some(root);
        }
        self.primary(volume, file)
    }

    /// The node of directory `file`. One that is not known yet becomes a
    /// file known only by its ID: a node to place its children under.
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

    /// Give `node`, which names no file, the ID `file`: the file's first
    /// name, or one more.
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

    /// Take `node`'s file ID away; the file keeps its other names.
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
        // Only the node the volume finds the file by is in its table.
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

    /// `forget_file` for a node whose name another file is taking.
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

    /// Put `node` under `new_parent` with the name `name`, with everything
    /// below it. A node already there is merged into it.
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
            // The new parent lies below the node itself: what is known of
            // this part of the volume contradicts itself. Where the node
            // is has to be asked of the file system again.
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
        // Records cannot stay where no path leads to them.
        if !self.has_path(node) {
            self.remove_under(vec![node]);
        }
    }

    /// Whether a path can be built for `node`: every component up to the
    /// top has a place and a name in Unicode.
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

    /// Make `node` a file known only by its ID again. The records at and
    /// below it go: their paths are not known any more.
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

    /// Merge `from` into `into`, which has (or is taking) the same place:
    /// the children of `from` become children of `into`, merged in turn
    /// with any of the same name; `into` takes the record and the file ID
    /// of `from` where it has none of its own; `from` is removed.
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

/// What the store needs to compare itself with the index record by record.
impl SearchIndex {
    /// Slots in use, removed ones included: slot numbers are below this.
    pub(crate) fn slot_count(&self) -> usize {
        self.slots.len()
    }

    /// The slot of the live record with the same path identity as `path`.
    pub(crate) fn slot_of(&self, path: &str) -> Option<u32> {
        let node = self.find_node(path)?;
        if node == NONE {
            return None;
        }
        let slot = self.nodes[node as usize].slot;
        (slot != NONE).then_some(slot)
    }

    /// The record in `slot`, or `None` when it was removed.
    pub(crate) fn entry_at(&self, slot: u32) -> Option<Entry> {
        if self.slots.get(slot as usize)?.node == NONE {
            return None;
        }
        Some(self.entry(slot, &mut Vec::new()))
    }

    /// Total length of the names of the live records, without building paths.
    pub(crate) fn name_bytes(&self) -> usize {
        (0..self.slots.len() as u32)
            .filter(|&slot| self.slots[slot as usize].node != NONE)
            .map(|slot| self.entry_name(slot).len())
            .sum()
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

fn separator(flags: u16) -> char {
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

fn file_hash(hasher: &DefaultHashBuilder, file: u64) -> u64 {
    let mut state = hasher.build_hasher();
    state.write_u64(file);
    state.finish()
}

/// `name` cut to what a node can store; see `MAX_NAME`.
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

/// `path` without trailing separators, and flags recording which one it
/// ended with. `/` becomes the empty top-level component, the parent of
/// every absolute Unix path.
fn trim_trailing(path: &str) -> (&str, u16) {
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

    /// A hidden subtree (issue #39) is indexed and changed as any other but
    /// never returned, by any kind of query, so the ranking of what is
    /// returned is exact; revealed, it is returned at once.
    #[test]
    fn a_hidden_subtree_is_kept_but_never_returned_until_revealed() {
        let mut index = SearchIndex::new(vec![
            record("C:\\a\\report.txt"),
            record("E:\\report.txt"),
            record("E:\\docs\\report2.txt"),
        ]);
        index.hide("e:\\");
        // Added after it was hidden: hidden too.
        index.insert(record("E:\\docs\\new report.txt"));
        let found = |index: &SearchIndex, request: SearchRequest| -> Vec<String> {
            let mut paths: Vec<String> = index
                .search(&request)
                .unwrap()
                .into_iter()
                .map(|entry| entry.path)
                .collect();
            paths.sort();
            paths
        };
        let plain = SearchRequest {
            query: Some("report".into()),
            ..Default::default()
        };
        let ranked = SearchRequest {
            rank: true,
            limit: Some(1),
            ..plain.clone()
        };
        let fuzzy = SearchRequest {
            query: Some("reprot".into()),
            fuzzy: true,
            ..Default::default()
        };
        let under = SearchRequest {
            under: Some("E:\\".into()),
            ..plain.clone()
        };
        let everything = SearchRequest::default();
        assert_eq!(found(&index, plain.clone()), ["C:\\a\\report.txt"]);
        assert_eq!(found(&index, ranked.clone()), ["C:\\a\\report.txt"]);
        assert_eq!(found(&index, fuzzy.clone()), ["C:\\a\\report.txt"]);
        assert!(found(&index, under.clone()).is_empty());
        assert_eq!(found(&index, everything.clone()), ["C:\\a\\report.txt"]);
        // Every other operation sees it.
        assert_eq!(index.len(), 4);
        assert!(index.contains_path("E:\\docs\\new report.txt"));
        assert_eq!(index.hidden(), ["e:"]);

        index.reveal("E:");
        assert!(index.hidden().is_empty());
        assert_eq!(found(&index, plain).len(), 4);
        assert_eq!(found(&index, under).len(), 3);
        assert_eq!(found(&index, everything).len(), 4);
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

    // Ranked search.

    fn ranked(index: &SearchIndex, query: &str, fuzzy: bool, limit: Option<usize>) -> Vec<String> {
        let request = SearchRequest {
            query: Some(query.into()),
            fuzzy,
            rank: true,
            limit,
            ..Default::default()
        };
        index
            .search(&request)
            .unwrap()
            .into_iter()
            .map(|entry| entry.path)
            .collect()
    }

    #[test]
    fn ranking_puts_exact_names_before_prefixes_before_substrings() {
        let index = SearchIndex::new(vec![
            record("C:\\a\\undiscovered.txt"),
            record("C:\\a\\my-disc.txt"),
            record("C:\\a\\discount.txt"),
            record("C:\\a\\disc"),
            record("C:\\a\\disc.iso"),
        ]);
        assert_eq!(
            ranked(&index, "disc", false, None),
            vec![
                "C:\\a\\disc",
                "C:\\a\\disc.iso",
                "C:\\a\\discount.txt",
                "C:\\a\\my-disc.txt",
                "C:\\a\\undiscovered.txt",
            ]
        );
        // Without ranking, results stay in insertion order.
        let unranked = SearchRequest {
            query: Some("disc".into()),
            ..Default::default()
        };
        assert_eq!(
            index
                .search(&unranked)
                .unwrap()
                .into_iter()
                .map(|entry| entry.name)
                .collect::<Vec<_>>(),
            vec![
                "undiscovered.txt",
                "my-disc.txt",
                "discount.txt",
                "disc",
                "disc.iso"
            ]
        );
    }

    #[test]
    fn a_start_menu_shortcut_beats_a_deep_cache_file_of_the_same_name() {
        let menu =
            "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\Discord Inc\\Discord.lnk";
        let index = SearchIndex::new(vec![
            record("C:\\Users\\a\\AppData\\Local\\Temp\\Discord.lnk"),
            record("C:\\Users\\a\\AppData\\Roaming\\discord\\Cache\\Discord.png"),
            Entry {
                is_dir: true,
                ..record("C:\\Users\\a\\AppData\\Local\\Discord")
            },
            record("C:\\Users\\a\\AppData\\Local\\Discord\\app-1.0.9\\Discord.exe"),
            record(menu),
        ]);
        let results = ranked(&index, "discord", false, Some(5));
        assert_eq!(results[0], menu);
        assert_eq!(
            results[1],
            "C:\\Users\\a\\AppData\\Local\\Discord\\app-1.0.9\\Discord.exe"
        );
        // The shortcut among temporary files comes after the plain folder.
        let temporary = results
            .iter()
            .position(|path| path.contains("Temp"))
            .unwrap();
        let folder = results
            .iter()
            .position(|path| path.ends_with("Local\\Discord"))
            .unwrap();
        assert!(folder < temporary, "{results:?}");
    }

    #[test]
    fn a_start_menu_shortcut_and_the_application_beat_a_recent_folder_of_the_same_name() {
        let menu = "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\Google Chrome.lnk";
        let program = "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe";
        let folder = "C:\\Program Files\\Google\\Chrome";
        let recent = "C:\\Users\\a\\AppData\\Roaming\\Microsoft\\Windows\\Recent\\chrome.lnk";
        let index = SearchIndex::new(vec![
            record(recent),
            Entry {
                is_dir: true,
                // A folder's time changes with its contents: no recency.
                modified: Some(i64::MAX / 2),
                ..record(folder)
            },
            record(program),
            record(menu),
        ]);
        for fuzzy in [false, true] {
            assert_eq!(
                ranked(&index, "chrome", fuzzy, None),
                vec![menu, program, folder, recent]
            );
        }
    }

    #[test]
    fn a_32_bit_copy_comes_after_the_64_bit_program() {
        let wow = "C:\\Windows\\SysWOW64\\WindowsPowerShell\\v1.0\\powershell.exe";
        let native = "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe";
        let index = SearchIndex::new(vec![record(wow), record(native)]);
        assert_eq!(ranked(&index, "powershell", false, None), vec![native, wow]);
    }

    #[test]
    fn hidden_and_system_records_rank_below_plain_ones() {
        let index = SearchIndex::new(vec![
            Entry {
                attributes: crate::attribute::HIDDEN,
                ..record("C:\\a\\notes.txt")
            },
            record("C:\\b\\notes.txt"),
        ]);
        assert_eq!(
            ranked(&index, "notes", false, None),
            vec!["C:\\b\\notes.txt", "C:\\a\\notes.txt"]
        );
    }

    #[test]
    fn a_ranked_search_with_a_limit_returns_the_best_not_the_first() {
        // Many weak matches first, the best ones last.
        let mut records: Vec<Entry> = (0..500)
            .map(|i| record(&format!("C:\\deep\\x\\y\\z\\undiscord{i}.txt")))
            .collect();
        records.push(record("C:\\apps\\Discord.exe"));
        records.push(record("C:\\apps\\discord-notes.txt"));
        let index = SearchIndex::new(records);
        assert_eq!(
            ranked(&index, "discord", false, Some(2)),
            vec!["C:\\apps\\Discord.exe", "C:\\apps\\discord-notes.txt"]
        );
        let all = ranked(&index, "discord", false, None);
        assert_eq!(all.len(), 502);
        // Ties are broken by the shorter name, then the depth, then the
        // index order.
        assert_eq!(all[2], "C:\\deep\\x\\y\\z\\undiscord0.txt");
        assert_eq!(all[3], "C:\\deep\\x\\y\\z\\undiscord1.txt");
        assert_eq!(all[12], "C:\\deep\\x\\y\\z\\undiscord10.txt");
        assert!(ranked(&index, "discord", false, Some(0)).is_empty());
    }

    #[test]
    fn ranked_fuzzy_keeps_prefixes_and_adds_typos() {
        let index = SearchIndex::new(vec![
            record("C:\\x\\dsicord.txt"),
            record("C:\\x\\Discord.exe"),
            record("C:\\x\\disk.sys"),
            record("C:\\x\\unrelated.txt"),
        ]);
        // `disc` is three edits from `Discord`: plain fuzzy loses it.
        let plain = SearchRequest {
            query: Some("disc".into()),
            fuzzy: true,
            ..Default::default()
        };
        assert!(!index
            .search(&plain)
            .unwrap()
            .iter()
            .any(|entry| entry.name == "Discord.exe"));
        assert_eq!(
            ranked(&index, "disc", true, None),
            vec!["C:\\x\\Discord.exe", "C:\\x\\disk.sys"]
        );
        // A typo still finds the application, after the exact match.
        assert_eq!(
            ranked(&index, "dsicord", true, None),
            vec!["C:\\x\\dsicord.txt", "C:\\x\\Discord.exe"]
        );
        assert_eq!(
            ranked(&index, "discrod", true, None),
            vec!["C:\\x\\Discord.exe", "C:\\x\\dsicord.txt"]
        );
    }

    #[test]
    fn ranked_fuzzy_finds_typos_when_the_trigrams_narrow_the_candidates() {
        // Nine trigrams and two edits: both candidate lists are computed
        // (rather than every record checked), and only their union holds
        // both names.
        let mut records: Vec<Entry> = (0..200)
            .map(|i| record(&format!("C:\\x\\other{i}.txt")))
            .collect();
        records.push(record("C:\\x\\Screenshots folder.lnk"));
        records.push(record("C:\\x\\screnshots.png"));
        let index = SearchIndex::new(records);
        assert_eq!(
            ranked(&index, "screenshots", true, None),
            vec!["C:\\x\\Screenshots folder.lnk", "C:\\x\\screnshots.png"]
        );
    }

    #[test]
    fn a_start_menu_application_outranks_a_flood_of_shallower_equal_ones() {
        // Before the walk the shallower copies score better; the Start Menu
        // bonus, known only from the ancestors, must still count.
        let menu = "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\setup.exe";
        let mut records: Vec<Entry> = (0..300)
            .map(|i| record(&format!("C:\\d{i}\\x\\setup.exe")))
            .collect();
        records.push(record(menu));
        let index = SearchIndex::new(records);
        assert_eq!(ranked(&index, "setup", false, Some(1)), vec![menu]);
    }

    #[test]
    fn a_flood_of_noisy_matches_does_not_hide_the_best_plain_one() {
        let plain = "C:\\work\\site\\pages\\docs\\index.html";
        let mut records: Vec<Entry> = (0..1000)
            .map(|i| record(&format!("C:\\p\\node_modules\\m{i}\\index.js")))
            .collect();
        records.push(record(plain));
        let index = SearchIndex::new(records);
        assert_eq!(ranked(&index, "index", false, Some(5))[0], plain);
    }

    #[test]
    fn ties_go_to_the_shallower_path_then_the_index_order_not_the_path_text() {
        // Beyond the depth penalty's cap, depth decides only ties.
        let deep =
            |levels: usize, top: &str| format!("C:\\{top}{}\\notes.txt", "\\d".repeat(levels));
        let index = SearchIndex::new(vec![
            record(&deep(30, "a")),
            record(&deep(25, "b")),
            record("C:\\z\\same.txt"),
            record("C:\\y\\same.txt"),
        ]);
        assert_eq!(
            ranked(&index, "notes", false, None),
            vec![deep(25, "b"), deep(30, "a")]
        );
        assert_eq!(
            ranked(&index, "same", false, Some(1)),
            vec!["C:\\z\\same.txt"]
        );
    }

    #[test]
    fn ranked_fuzzy_starts_at_three_characters() {
        let index = SearchIndex::new(vec![
            record("C:\\x\\do.txt"),
            record("C:\\x\\dig.txt"),
            record("C:\\x\\disc.iso"),
        ]);
        // `do` is one edit from `di`, but two characters match as text.
        assert_eq!(
            ranked(&index, "di", true, None),
            vec!["C:\\x\\dig.txt", "C:\\x\\disc.iso"]
        );
        // Three characters are fuzzy: `dsc` is one edit from `disc`.
        assert_eq!(ranked(&index, "dsc", true, None), vec!["C:\\x\\disc.iso"]);
        // Plain fuzzy keeps its meaning for short queries.
        let plain = SearchRequest {
            query: Some("di".into()),
            fuzzy: true,
            ..Default::default()
        };
        assert!(index
            .search(&plain)
            .unwrap()
            .iter()
            .any(|entry| entry.name == "do.txt"));
    }

    /// A small deterministic generator for the differential test.
    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            // xorshift64*
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
            from[(self.next() % from.len() as u64) as usize]
        }
    }

    #[test]
    fn ranked_results_equal_a_full_score_and_sort_of_every_match() {
        const FOLDERS: [&str; 17] = [
            "Windows",
            "WinSxS",
            "SysWOW64",
            "Temp",
            "Installer",
            "Start Menu",
            "Programs",
            "AppData",
            "Local",
            "node_modules",
            ".git",
            "target",
            "$Recycle.Bin",
            "src",
            "Docs",
            "x",
            "y",
        ];
        const NAMES: [&str; 18] = [
            "My Index.exe",
            "Better Discord.lnk",
            "index.js",
            "index.html",
            "Index",
            "my-index.txt",
            "reindex.log",
            "indx.txt",
            "setup.exe",
            "Setup.lnk",
            "setup-notes.txt",
            "Discord.lnk",
            "discord",
            "dsicord.exe",
            "disc.iso",
            "BetterDiscord.zip",
            "undiscovered.txt",
            "notes.txt",
        ];
        for seed in 1..=8u64 {
            let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
            let mut seen = std::collections::HashSet::new();
            let mut records = Vec::new();
            while records.len() < 600 {
                let mut path = String::from("C:");
                for _ in 0..random.next() % 9 {
                    path.push('\\');
                    path.push_str(random.pick(&FOLDERS));
                }
                path.push('\\');
                path.push_str(random.pick(&NAMES));
                if random.next().is_multiple_of(3) {
                    path.push_str(&format!("{}", random.next() % 4));
                }
                if !seen.insert(fold(&path)) {
                    continue;
                }
                let flags = random.next();
                records.push(Entry {
                    attributes: if flags.is_multiple_of(5) {
                        crate::attribute::HIDDEN
                    } else {
                        0
                    },
                    // Never recent by a second's difference: recency is
                    // either none or all (a future time counts as now).
                    modified: match flags / 5 % 3 {
                        0 => None,
                        1 => Some(0),
                        _ => Some(i64::MAX / 2),
                    },
                    is_dir: (flags / 15).is_multiple_of(4),
                    ..record(&path)
                });
            }
            let index = SearchIndex::new(records);
            // The ancestor walk reads the path as its text does.
            for (id, slot) in index.slots.iter().enumerate() {
                if slot.node == NONE {
                    continue;
                }
                let path = index.entry(id as u32, &mut Vec::new()).path;
                let (_, start_menu, noisy) =
                    crate::rank::path_terms(index.ancestor_names(slot.node));
                assert_eq!(
                    (start_menu, noisy),
                    crate::rank::path_terms_from_text(&path),
                    "{path}"
                );
            }
            for query in [
                "index", "setup", "disc", "discord", "dsicord", "notes", "in", "x", "s",
            ] {
                for fuzzy in [false, true] {
                    // A `Scorer` scores every result from its path as the
                    // search ranked it: the launcher merges by these scores.
                    let request = SearchRequest {
                        query: Some(query.into()),
                        fuzzy,
                        rank: true,
                        ..Default::default()
                    };
                    let scorer = crate::Scorer::new(&request).unwrap();
                    let scores: Vec<i32> = index
                        .search(&request)
                        .unwrap()
                        .iter()
                        .map(|entry| {
                            scorer
                                .score(&entry.path, entry.is_dir, entry.attributes, entry.modified)
                                .unwrap_or_else(|| panic!("{} does not score", entry.path))
                        })
                        .collect();
                    assert!(
                        scores.windows(2).all(|pair| pair[0] >= pair[1]),
                        "seed {seed}, {query:?}, fuzzy {fuzzy}: {scores:?}"
                    );
                    let all = ranked(&index, query, fuzzy, None);
                    for limit in [1, 3, 10, 50] {
                        let expected = &all[..limit.min(all.len())];
                        assert_eq!(
                            ranked(&index, query, fuzzy, Some(limit)),
                            expected,
                            "seed {seed}, {query:?}, fuzzy {fuzzy}, limit {limit}"
                        );
                    }
                }
            }
        }
    }

    // Files known by ID.

    fn named(index: &SearchIndex, volume: VolumeId, file: u64) -> Vec<(u64, String)> {
        index
            .names_of(volume, file)
            .into_iter()
            .map(|name| (name.parent, name.name))
            .collect()
    }

    fn saved_names(index: &SearchIndex, volume: VolumeId) -> Vec<(u64, u64, String)> {
        let mut names = Vec::new();
        index.for_each_name(volume, &mut |file, parent, name, _| {
            names.push((file, parent, name.to_owned()));
        });
        names
    }

    /// `C:\` (5) holding `docs` (10) holding `a.txt` (11), each indexed.
    fn small_volume() -> (SearchIndex, VolumeId) {
        let mut index = SearchIndex::default();
        let volume = index.add_volume("C:\\", 5);
        index.add_name(volume, 10, 5, "docs", true);
        index.add_name(volume, 11, 10, "a.txt", true);
        index.insert(Entry {
            is_dir: true,
            ..record("C:\\docs")
        });
        index.insert(record("C:\\docs\\a.txt"));
        (index, volume)
    }

    #[test]
    fn files_are_found_by_id_at_the_nodes_their_records_use() {
        let (mut index, volume) = small_volume();
        assert_eq!(index.file_path(volume, 5).as_deref(), Ok("C:\\"));
        assert_eq!(index.file_path(volume, 10).as_deref(), Ok("C:\\docs"));
        assert_eq!(
            index.file_path(volume, 11).as_deref(),
            Ok("C:\\docs\\a.txt")
        );
        assert_eq!(index.file_path(volume, 99), Err(NoPath::Unknown(99)));
        assert_eq!(named(&index, volume, 11), vec![(10, "a.txt".to_owned())]);
        assert!(index.has_name(volume, 11, 10, "a.txt"));
        assert!(
            !index.has_name(volume, 11, 10, "A.TXT"),
            "the spelling counts"
        );
        assert!(!index.has_name(volume, 11, 5, "a.txt"));
        // The names and the records share their nodes: three components
        // (`C:`, `docs`, `a.txt`), not six.
        assert_eq!(index.memory_report().nodes, 3);
        assert_eq!(index.file_count(volume), 3);

        // A name already known is not news; a new spelling of it is.
        assert!(!index.add_name(volume, 11, 10, "a.txt", true));
        assert!(index.add_name(volume, 11, 10, "A.txt", true));
        assert_eq!(paths(&index), vec!["C:\\docs", "C:\\docs\\A.txt"]);
        assert_eq!(index.memory_report().nodes, 3);
    }

    #[test]
    fn a_forgotten_volume_keeps_its_records_until_they_are_removed() {
        let (mut index, volume) = small_volume();
        // A file outside what is indexed, and a parent known only by ID.
        index.add_name(volume, 12, 10, "unindexed.txt", true);
        index.add_name(volume, 31, 30, "orphan.txt", true);
        let other = index.add_volume("D:\\", 5);
        index.add_name(other, 10, 5, "keep", true);
        index.insert(record("D:\\keep"));
        // Found by its root, however that is spelled, without registering.
        assert_eq!(index.volume_at("c:/"), Some(volume));
        assert_eq!(index.volume_at("D:"), Some(other));
        assert_eq!(index.volume_at("E:\\"), None);
        assert_eq!(index.volume_at("E:\\"), None);

        index.forget_volume(volume);
        assert_eq!(index.file_count(volume), 0);
        assert_eq!(index.file_path(volume, 11), Err(NoPath::Unknown(11)));
        assert!(saved_names(&index, volume).is_empty());
        assert_eq!(
            paths(&index),
            vec!["C:\\docs", "C:\\docs\\a.txt", "D:\\keep"]
        );

        index.delete_subtree("C:\\");
        assert_eq!(paths(&index), vec!["D:\\keep"]);
        assert_eq!(index.file_path(other, 10).as_deref(), Ok("D:\\keep"));
        assert_eq!(index.file_count(other), 2);
        // The volume can be followed again from scratch.
        assert_eq!(index.add_volume("C:\\", 5), volume);
        index.add_name(volume, 10, 5, "docs", true);
        assert_eq!(index.file_path(volume, 10).as_deref(), Ok("C:\\docs"));
    }

    #[test]
    fn a_renamed_directory_takes_its_names_and_records_along() {
        let (mut index, volume) = small_volume();
        index.add_name(volume, 20, 5, "archive", true);
        assert!(
            !index.set_name(volume, 10, 5, "docs", true),
            "nothing changed"
        );
        assert!(index.set_name(volume, 10, 20, "papers", true));
        assert_eq!(
            index.file_path(volume, 11).as_deref(),
            Ok("C:\\archive\\papers\\a.txt")
        );
        assert_eq!(
            paths(&index),
            vec!["C:\\archive\\papers", "C:\\archive\\papers\\a.txt"]
        );
        assert!(!index.contains_path("C:\\docs\\a.txt"));
        let request = SearchRequest {
            query: Some("a.txt".into()),
            under: Some("C:\\archive".into()),
            ..Default::default()
        };
        assert_eq!(index.search(&request).unwrap().len(), 1);

        // The records below a moved directory can be dropped on their own,
        // to be indexed again from the disk; the names stay.
        index.clear_records_under(&[(volume, 10)]);
        assert!(index.is_empty());
        assert_eq!(
            index.file_path(volume, 11).as_deref(),
            Ok("C:\\archive\\papers\\a.txt")
        );
        index.insert(record("C:\\archive\\papers\\a.txt"));
        assert_eq!(index.memory_report().nodes, 4, "C:, archive, papers, a.txt");

        // A directory cannot be moved below itself: where it is then has to
        // be asked again.
        index.add_name(volume, 30, 10, "inner", true);
        assert!(index.set_name(volume, 10, 30, "papers", true));
        assert_eq!(index.file_path(volume, 10), Err(NoPath::Unknown(10)));
        assert_eq!(index.file_path(volume, 11), Err(NoPath::Unknown(10)));
        assert!(index.is_empty(), "records without a path are dropped");
    }

    #[test]
    fn a_parent_named_before_it_is_known_is_placed_later() {
        let mut index = SearchIndex::default();
        let volume = index.add_volume("C:\\", 5);
        index.add_name(volume, 11, 10, "a.txt", true);
        index.add_name(volume, 12, 10, "b.txt", true);
        assert_eq!(index.file_path(volume, 11), Err(NoPath::Unknown(10)));
        assert!(!index.knows_file(volume, 10));
        assert_eq!(named(&index, volume, 11), vec![(10, "a.txt".to_owned())]);

        // Its own name arrives.
        index.add_name(volume, 10, 5, "docs", true);
        assert!(index.knows_file(volume, 10));
        assert_eq!(
            index.file_path(volume, 12).as_deref(),
            Ok("C:\\docs\\b.txt")
        );

        // Or the file system says where it is, with records already there.
        index.add_name(volume, 21, 20, "c.txt", true);
        index.insert(record("C:\\System\\hidden\\c.txt"));
        index.insert(record("C:\\System\\hidden\\d.txt"));
        index.place_file(volume, 20, "C:\\System\\hidden");
        assert_eq!(
            index.file_path(volume, 21).as_deref(),
            Ok("C:\\System\\hidden\\c.txt")
        );
        assert_eq!(index.len(), 2);
        assert!(index.contains_path("C:\\System\\hidden\\c.txt"));
        assert!(index.contains_path("C:\\System\\hidden\\d.txt"));
        // `System` is known by path only, so `hidden` has no name to save.
        assert!(named(&index, volume, 20).is_empty());
        assert!(saved_names(&index, volume)
            .iter()
            .all(|(file, _, _)| *file != 20));

        // The last file known under a parent that never got a place takes
        // the parent with it.
        index.add_name(volume, 41, 40, "lost.txt", true);
        let before = index.file_count(volume);
        index.remove_file(volume, 41);
        assert_eq!(index.file_count(volume), before - 2);
    }

    #[test]
    fn a_file_keeps_every_name_until_each_is_removed() {
        let (mut index, volume) = small_volume();
        index.add_name(volume, 20, 5, "links", true);
        assert!(index.add_name(volume, 11, 20, "b.txt", true));
        assert!(index.add_name(volume, 11, 20, "c.txt", true));
        assert_eq!(index.name_count(volume, 11), 3);
        assert_eq!(
            named(&index, volume, 11),
            vec![
                (10, "a.txt".to_owned()),
                (20, "b.txt".to_owned()),
                (20, "c.txt".to_owned())
            ]
        );
        // Saved in ID order, a file's names together.
        assert_eq!(
            saved_names(&index, volume),
            vec![
                (10, 5, "docs".to_owned()),
                (11, 10, "a.txt".to_owned()),
                (11, 20, "b.txt".to_owned()),
                (11, 20, "c.txt".to_owned()),
                (20, 5, "links".to_owned()),
            ]
        );

        // The first name goes: the file is still found by the others, and
        // the record indexed under that name is untouched until removed.
        assert!(index.remove_name(volume, 11, 10, "a.txt"));
        assert!(!index.remove_name(volume, 11, 10, "a.txt"));
        assert_eq!(
            index.file_path(volume, 11).as_deref(),
            Ok("C:\\links\\b.txt")
        );
        assert!(index.contains_path("C:\\docs\\a.txt"));
        index.delete_subtree("C:\\docs\\a.txt");
        assert!(!index.contains_path("C:\\docs\\a.txt"));

        index.remove_file(volume, 11);
        assert_eq!(index.name_count(volume, 11), 0);
        assert_eq!(index.file_path(volume, 11), Err(NoPath::Unknown(11)));
        // Nodes that neither name a file nor hold a record are gone.
        assert!(index.find_node("C:\\links\\b.txt").is_none());
        assert!(index.find_node("C:\\links").is_some());
        assert_eq!(paths(&index), vec!["C:\\docs"]);
    }

    #[test]
    fn a_record_inserted_with_its_file_id_names_the_file() {
        let mut index = SearchIndex::default();
        let volume = index.add_volume("C:\\", 5);
        let directory = Entry {
            is_dir: true,
            ..record("C:\\one")
        };
        assert!(!index.insert_identified(directory, volume, 10));
        assert!(!index.insert_identified(record("C:\\one\\a.txt"), volume, 11));
        assert!(
            index.insert_identified(record("C:\\one\\b.txt"), volume, 11),
            "a second name of a known file"
        );
        assert!(!index.insert_identified(record("C:\\one\\b.txt"), volume, 11));
        assert_eq!(
            named(&index, volume, 11),
            vec![(10, "a.txt".to_owned()), (10, "b.txt".to_owned())]
        );
        // What was placed under a file known only by its ID is found at the
        // path the file turns out to have.
        index.add_name(volume, 31, 30, "deep.txt", true);
        index.insert_identified(
            Entry {
                is_dir: true,
                ..record("C:\\two")
            },
            volume,
            30,
        );
        assert_eq!(
            index.file_path(volume, 31).as_deref(),
            Ok("C:\\two\\deep.txt")
        );
    }

    #[test]
    fn names_differing_only_in_case_go_to_the_file_noted_last() {
        let (mut index, volume) = small_volume();
        assert!(index.add_name(volume, 12, 10, "A.TXT", true));
        assert_eq!(index.take_displaced(), vec![(volume, 11)]);
        assert_eq!(index.name_count(volume, 11), 0);
        assert_eq!(
            index.file_path(volume, 12).as_deref(),
            Ok("C:\\docs\\A.TXT")
        );
        assert!(index.take_displaced().is_empty());

        // A directory moved onto another's name takes over what is there.
        index.add_name(volume, 20, 5, "Docs2", true);
        index.add_name(volume, 21, 20, "A.txt", true);
        index.add_name(volume, 22, 20, "only-here.txt", true);
        index.insert(record("C:\\Docs2\\only-here.txt"));
        assert!(index.set_name(volume, 10, 5, "DOCS2", true));
        assert_eq!(
            index.file_path(volume, 22).as_deref(),
            Ok("C:\\DOCS2\\only-here.txt")
        );
        assert_eq!(
            index.file_path(volume, 12).as_deref(),
            Ok("C:\\DOCS2\\A.TXT")
        );
        let mut displaced: Vec<u64> = index
            .take_displaced()
            .into_iter()
            .map(|(_, file)| file)
            .collect();
        displaced.sort_unstable();
        assert_eq!(displaced, vec![20, 21]);
        assert!(index.contains_path("C:\\docs2\\only-here.txt"));
        assert!(index.contains_path("C:\\docs2\\a.txt"));
    }

    #[test]
    fn removing_records_keeps_the_files_known_by_id() {
        let (mut index, volume) = small_volume();
        index.insert(record("C:\\docs\\by-path-only.txt"));
        index.insert(record("C:\\other\\x.txt"));
        index.delete_subtree("C:\\docs");
        assert_eq!(paths(&index), vec!["C:\\other\\x.txt"]);
        assert_eq!(
            index.file_path(volume, 11).as_deref(),
            Ok("C:\\docs\\a.txt")
        );
        // The node known by path only went with its record.
        assert!(index.find_node("C:\\docs\\by-path-only.txt").is_none());
        index.remove_file(volume, 11);
        index.remove_file(volume, 10);
        assert!(index.find_node("C:\\docs").is_none());
        assert_eq!(index.file_path(volume, 5).as_deref(), Ok("C:\\"));
    }

    #[test]
    fn compaction_keeps_files_findable_by_id() {
        let mut index = SearchIndex::default();
        let volume = index.add_volume("C:\\", 5);
        index.add_name(volume, 10, 5, "keep", true);
        index.add_name(volume, 20, 5, "late-parent", true);
        for file in 0..2_000u64 {
            let path = format!("C:\\keep\\f{file}.txt");
            index.insert_identified(record(&path), volume, 1_000 + file);
        }
        index.add_name(volume, 1_000, 20, "second-name.txt", true);
        // A directory moved below one created after it: its number is lower
        // than its parent's from here on.
        index.add_name(volume, 30, 5, "z-new-parent", true);
        index.set_name(volume, 10, 30, "kept", true);
        let removed: Vec<String> = (10..2_000)
            .map(|file| format!("C:\\z-new-parent\\kept\\f{file}.txt"))
            .collect();
        for file in 10..2_000u64 {
            index.remove_file(volume, 1_000 + file);
        }
        index.apply_changes(Vec::new(), &removed);
        let report = index.memory_report();
        assert_eq!(report.entries, 10);
        assert_eq!(report.slots, 10, "compacted");
        assert_eq!(
            index.file_path(volume, 1_003).as_deref(),
            Ok("C:\\z-new-parent\\kept\\f3.txt")
        );
        assert_eq!(index.name_count(volume, 1_000), 2);
        assert_eq!(
            index.file_path(volume, 10).as_deref(),
            Ok("C:\\z-new-parent\\kept")
        );
        assert!(index.contains_path("C:\\z-new-parent\\kept\\f9.txt"));
        assert!(index.add_name(volume, 5_000, 10, "after.txt", true));
        assert_eq!(
            index.file_path(volume, 5_000).as_deref(),
            Ok("C:\\z-new-parent\\kept\\after.txt")
        );
    }

    #[test]
    fn many_names_can_be_added_in_any_order() {
        let rows: Vec<(u64, u64, &str, bool)> = vec![
            (13, 12, "deep.txt", true),
            (12, 11, "c", true),
            (11, 10, "b", true),
            (10, 5, "a", true),
            (13, 10, "link.txt", true),
            (40, 99, "orphan.txt", true),
            (20, 21, "loop-a", true),
            (21, 20, "loop-b", true),
            (30, 5, "bad\u{FFFD}", false),
            (31, 30, "below.txt", true),
        ];
        let mut index = SearchIndex::default();
        let volume = index.add_volume("C:\\", 5);
        index.insert(record("C:\\a\\b\\c\\deep.txt"));
        let nodes_before = index.memory_report().nodes;
        index.add_names(volume, rows.len(), |row| rows[row]);
        assert_eq!(
            index.file_path(volume, 13).as_deref(),
            Ok("C:\\a\\b\\c\\deep.txt")
        );
        assert_eq!(index.name_count(volume, 13), 2);
        assert_eq!(index.file_path(volume, 40), Err(NoPath::Unknown(99)));
        assert!(index.file_path(volume, 20).is_err());
        assert!(index.file_path(volume, 21).is_err());
        assert_eq!(index.file_path(volume, 31), Err(NoPath::NonUnicode));
        // The names found the nodes of the record's path: only `link.txt`,
        // the orphan and its parent, the loop and the two odd names are new.
        assert_eq!(index.memory_report().nodes, nodes_before + 7);
        let mut saved = saved_names(&index, volume);
        saved.sort();
        let mut expected: Vec<(u64, u64, String)> = rows
            .iter()
            .map(|&(file, parent, name, _)| (file, parent, name.to_owned()))
            .collect();
        expected.sort();
        // One name of the loop cannot be placed, so it is not saved.
        saved.retain(|(file, _, _)| *file != 20 && *file != 21);
        expected.retain(|(file, _, _)| *file != 20 && *file != 21);
        assert_eq!(saved, expected);
    }
}
