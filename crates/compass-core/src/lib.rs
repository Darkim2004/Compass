//! Shared records, search filtering, and SQLite persistence for Compass.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path as FsPath;

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Local, LocalResult, NaiveDate, TimeZone};
use globset::{GlobBuilder, GlobMatcher};
use rusqlite::{params, Connection, Transaction};
use serde::{Deserialize, Serialize};

/// Windows-compatible attribute flags used by [`Entry::attributes`].
pub mod attribute {
    pub const READONLY: u32 = 0x0000_0001;
    pub const HIDDEN: u32 = 0x0000_0002;
    pub const SYSTEM: u32 = 0x0000_0004;
    pub const DIRECTORY: u32 = 0x0000_0010;
    pub const ARCHIVE: u32 = 0x0000_0020;
    pub const REPARSE_POINT: u32 = 0x0000_0400;
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub name: String,
    pub size: Option<u64>,
    pub created: Option<i64>,
    pub modified: Option<i64>,
    pub is_dir: bool,
    pub attributes: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct SearchRequest {
    pub query: Option<String>,
    pub path: Option<String>,
    pub under: Option<String>,
    pub exact: bool,
    pub case_sensitive: bool,
    pub fuzzy: bool,
    pub max_edits: Option<usize>,
    pub extensions: Vec<String>,
    pub size: Option<String>,
    pub created: Option<String>,
    pub modified: Option<String>,
    pub kind: String,
    pub attributes: Vec<String>,
    pub limit: Option<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Response {
    pub entries: Vec<Entry>,
    pub complete: bool,
    pub warnings: Vec<String>,
}

impl Response {
    pub fn new(entries: Vec<Entry>) -> Self {
        Self {
            entries,
            complete: true,
            warnings: Vec::new(),
        }
    }

    pub fn partial(entries: Vec<Entry>, warnings: Vec<String>) -> Self {
        Self {
            entries,
            complete: false,
            warnings,
        }
    }
}

/// Heap bytes held by each part of a `SearchIndex`, from string and vector
/// capacities and map slots. It excludes allocator overhead and approximates
/// B-tree nodes, so it is a breakdown for analysis, not a process total.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryReport {
    /// Backing slots, including tombstoned ones.
    pub slots: usize,
    /// `Entry` structs themselves (`slots` × the size of an `Entry`).
    pub entry_structs: usize,
    pub path_strings: usize,
    pub name_strings: usize,
    /// The identity-keyed path map: key strings plus approximate nodes.
    pub path_keys: usize,
    /// The folded exact-name map: key strings, posting lists and slots.
    pub exact_names: usize,
    /// The trigram map: posting lists and slots.
    pub trigrams: usize,
    /// Number of distinct trigrams.
    pub trigram_count: usize,
    /// Total slot IDs stored across all trigram posting lists.
    pub trigram_postings: usize,
    pub active_flags: usize,
    /// Separate heap blocks, each of which also costs allocator overhead.
    pub allocations: usize,
}

impl MemoryReport {
    pub fn total(&self) -> usize {
        self.entry_structs
            + self.path_strings
            + self.name_strings
            + self.path_keys
            + self.exact_names
            + self.trigrams
            + self.active_flags
    }
}

/// An incrementally maintained index over file records. Search results are
/// returned in insertion order except for fuzzy queries, which are ranked by
/// edit distance then name and path.
pub struct SearchIndex {
    entries: Vec<Entry>,
    active: Vec<bool>,
    inactive_count: usize,
    sorted_paths: BTreeMap<String, u32>,
    exact_folded: HashMap<String, Vec<u32>>,
    trigrams_folded: HashMap<u64, Vec<u32>>,
}

impl SearchIndex {
    pub fn new(entries: Vec<Entry>) -> Self {
        let mut index = Self {
            entries: Vec::new(),
            active: Vec::new(),
            inactive_count: 0,
            sorted_paths: BTreeMap::new(),
            exact_folded: HashMap::new(),
            trigrams_folded: HashMap::new(),
        };
        for entry in entries {
            index.insert_entry(entry);
        }
        index
    }

    /// Returns the backing slots. Removed or superseded records may remain in
    /// this slice until compaction; use `active_entries` for live records.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn active_entries(&self) -> impl Iterator<Item = &Entry> {
        self.entries
            .iter()
            .zip(self.active.iter())
            .filter_map(|(entry, active)| active.then_some(entry))
    }

    /// Number of live records, excluding tombstoned backing slots.
    pub fn len(&self) -> usize {
        self.entries.len() - self.inactive_count
    }

    /// Where this index's heap memory goes; see `MemoryReport`.
    pub fn memory_report(&self) -> MemoryReport {
        use std::mem::size_of;
        // A hashbrown table holds `capacity` slots plus one control byte each.
        fn table<K, V>(map: &HashMap<K, V>) -> usize {
            map.capacity() * (size_of::<(K, V)>() + 1)
        }
        let nonempty = |capacity: usize| usize::from(capacity > 0);
        let mut report = MemoryReport {
            slots: self.entries.len(),
            entry_structs: self.entries.capacity() * size_of::<Entry>(),
            active_flags: self.active.capacity(),
            allocations: 2,
            ..MemoryReport::default()
        };
        for entry in &self.entries {
            report.path_strings += entry.path.capacity();
            report.name_strings += entry.name.capacity();
            report.allocations += nonempty(entry.path.capacity()) + nonempty(entry.name.capacity());
        }
        // B-tree leaves hold up to 11 pairs and run about two-thirds full.
        let pair = size_of::<(String, u32)>();
        report.path_keys = self.sorted_paths.len() * pair * 3 / 2;
        report.allocations += self.sorted_paths.len().div_ceil(7);
        for key in self.sorted_paths.keys() {
            report.path_keys += key.capacity();
            report.allocations += nonempty(key.capacity());
        }
        report.exact_names = table(&self.exact_folded);
        for (key, slots) in &self.exact_folded {
            report.exact_names += key.capacity() + slots.capacity() * size_of::<u32>();
            report.allocations += nonempty(key.capacity()) + nonempty(slots.capacity());
        }
        report.trigrams = table(&self.trigrams_folded);
        report.trigram_count = self.trigrams_folded.len();
        for slots in self.trigrams_folded.values() {
            report.trigrams += slots.capacity() * size_of::<u32>();
            report.trigram_postings += slots.len();
            report.allocations += nonempty(slots.capacity());
        }
        report
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Apply watcher changes without rebuilding the index. Removed paths also
    /// remove separator-bounded descendants. Upserts for an existing path
    /// replace the old record.
    pub fn apply_changes(&mut self, upserts: Vec<Entry>, removed_paths: &[String]) {
        for path in removed_paths {
            self.remove_subtree(path);
        }
        for entry in upserts {
            self.insert_entry(entry);
        }
        self.maybe_compact();
    }

    pub fn delete_subtree(&mut self, path: &str) {
        self.remove_subtree(path);
        self.maybe_compact();
    }

    fn insert_entry(&mut self, entry: Entry) {
        let path_key = path_identity_key(&entry.path);
        if let Some(previous) = self.sorted_paths.get(&path_key).copied() {
            self.deactivate(previous);
        }
        let index = u32::try_from(self.entries.len())
            .expect("Compass index supports up to u32::MAX backing entries");
        self.exact_folded
            .entry(entry.name.to_lowercase())
            .or_default()
            .push(index);
        index_trigrams(&entry.name.to_lowercase(), index, &mut self.trigrams_folded);
        self.sorted_paths.insert(path_key, index);
        self.entries.push(entry);
        self.active.push(true);
    }

    fn remove_subtree(&mut self, path: &str) {
        let root = path_identity_key(path);
        // Fetch the exact path separately, then scan only the separator-bounded
        // descendant range. A similarly named sibling can sort between the
        // root and its descendants (for example, `work-old` before `work/a`).
        let mut indexes: Vec<u32> = self.sorted_paths.get(&root).copied().into_iter().collect();
        let (lower, upper) = descendant_key_range(&root);
        indexes.extend(
            self.sorted_paths
                .range(lower..upper)
                .map(|(_, index)| *index),
        );
        for index in indexes {
            self.deactivate(index);
        }
    }

    fn deactivate(&mut self, index: u32) {
        let slot = index as usize;
        if !self.active.get(slot).copied().unwrap_or(false) {
            return;
        }
        self.active[slot] = false;
        self.inactive_count += 1;
        let path_key = path_identity_key(&self.entries[slot].path);
        if self.sorted_paths.get(&path_key) == Some(&index) {
            self.sorted_paths.remove(&path_key);
        }
    }

    fn maybe_compact(&mut self) {
        if self.inactive_count >= 256 && self.inactive_count.saturating_mul(2) >= self.entries.len()
        {
            let live_entries = self.active_entries().cloned().collect();
            *self = Self::new(live_entries);
        }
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
                        pattern.to_lowercase()
                    };
                    Ok(PathFilter::Substring(pattern))
                }
            })
            .transpose()?;
        let under = request.under.as_deref().map(normalize_path);

        let query = request.query.as_deref();
        let query_is_glob = query.is_some_and(contains_glob_meta);
        let query_glob = if query_is_glob {
            query
                .map(|pattern| build_glob(pattern, request.case_sensitive))
                .transpose()?
        } else {
            None
        };

        // Exact name lookup avoids scanning the whole index. Trigram postings
        // give substring searches a compact candidate set when a query is long
        // enough to have at least one trigram.
        let candidates = if let Some(query) = query {
            if request.fuzzy {
                let max_edits = request.max_edits.unwrap_or_else(|| {
                    if query.chars().count() <= 5 {
                        1
                    } else {
                        2
                    }
                });
                fuzzy_candidates(query, max_edits, &self.trigrams_folded, self.entries.len())
            } else if request.exact && !query_is_glob {
                self.exact_folded
                    .get(&query.to_lowercase())
                    .into_iter()
                    .flatten()
                    .map(|index| *index as usize)
                    .collect()
            } else if !request.exact && !query_is_glob {
                trigram_candidates(query, &self.trigrams_folded, self.entries.len())
            } else {
                (0..self.entries.len()).collect()
            }
        } else {
            (0..self.entries.len()).collect()
        };

        let mut matched = Vec::new();
        for index in candidates {
            if !self.active.get(index).copied().unwrap_or(false) {
                continue;
            }
            let entry = &self.entries[index];
            if !matches_query(
                entry,
                query,
                query_glob.as_ref(),
                request.exact,
                request.case_sensitive,
                request.fuzzy,
                request.max_edits,
            )? {
                continue;
            }
            if let Some(filter) = &path_filter {
                if !filter.matches(&entry.path, request.case_sensitive) {
                    continue;
                }
            }
            if let Some(root) = &under {
                if !is_under(&entry.path, root, request.case_sensitive) {
                    continue;
                }
            }
            if !extensions.is_empty() {
                let extension = extension_of(&entry.name);
                let ext_key = if request.case_sensitive {
                    extension
                } else {
                    extension.to_lowercase()
                };
                if !extensions.iter().any(|allowed| allowed == &ext_key) {
                    continue;
                }
            }
            if let Some(kind) = kind {
                if (kind == EntryKind::Directory) != entry.is_dir {
                    continue;
                }
            }
            if let Some(filter) = size {
                if !entry.size.is_some_and(|value| filter.matches(value as f64)) {
                    continue;
                }
            }
            if let Some(filter) = created {
                if !entry.created.is_some_and(|value| filter.matches(value)) {
                    continue;
                }
            }
            if let Some(filter) = modified {
                if !entry.modified.is_some_and(|value| filter.matches(value)) {
                    continue;
                }
            }
            if !attribute_filters.iter().all(|filter| filter.matches(entry)) {
                continue;
            }
            matched.push((index, entry.clone()));
        }

        let mut results: Vec<Entry> = if request.fuzzy {
            let query = query.expect("validated fuzzy request always has a query");
            let mut ranked: Vec<_> = matched
                .into_iter()
                .map(|(index, entry)| {
                    (
                        fuzzy_distance(query, &entry, request.case_sensitive),
                        index,
                        entry,
                    )
                })
                .collect();
            ranked.sort_by(
                |(left_distance, left_index, left), (right_distance, right_index, right)| {
                    left_distance
                        .cmp(right_distance)
                        .then_with(|| compare_names(left, right, request.case_sensitive))
                        .then_with(|| left.path.cmp(&right.path))
                        .then_with(|| left_index.cmp(right_index))
                },
            );
            ranked.into_iter().map(|(_, _, entry)| entry).collect()
        } else {
            matched.into_iter().map(|(_, entry)| entry).collect()
        };
        if let Some(limit) = request.limit {
            results.truncate(limit);
        }
        Ok(results)
    }
}

enum PathFilter {
    Glob(GlobMatcher),
    Substring(String),
}

impl PathFilter {
    fn matches(&self, path: &str, case_sensitive: bool) -> bool {
        let path = normalize_path(path);
        match self {
            Self::Glob(matcher) => matcher.is_match(path),
            Self::Substring(pattern) => {
                if case_sensitive {
                    path.contains(pattern.as_str())
                } else {
                    path.to_lowercase().contains(pattern.as_str())
                }
            }
        }
    }
}

fn validate_query(request: &SearchRequest) -> Result<()> {
    let query = request.query.as_deref();
    let has_glob = query.is_some_and(contains_glob_meta);
    if request.fuzzy {
        let Some(query) = query else {
            bail!("fuzzy search requires a query");
        };
        if query.is_empty() {
            bail!("fuzzy search requires a non-empty query");
        }
        if request.exact {
            bail!("fuzzy and exact search cannot be combined");
        }
        if has_glob {
            bail!("fuzzy search cannot be combined with wildcard queries");
        }
    } else if request.max_edits.is_some() {
        bail!("max_edits can only be set for fuzzy search");
    }
    Ok(())
}

fn index_trigrams(value: &str, index: u32, output: &mut HashMap<u64, Vec<u32>>) {
    for gram in unique_trigrams(value) {
        output.entry(gram).or_default().push(index);
    }
}

fn unique_trigrams(value: &str) -> HashSet<u64> {
    let chars: Vec<char> = value.chars().collect();
    chars
        .windows(3)
        .map(|window| ((window[0] as u64) << 42) | ((window[1] as u64) << 21) | (window[2] as u64))
        .collect()
}

fn trigram_candidates(
    query: &str,
    index: &HashMap<u64, Vec<u32>>,
    entry_count: usize,
) -> Vec<usize> {
    let query = query.to_lowercase();
    let grams = unique_trigrams(&query);
    if grams.is_empty() {
        return (0..entry_count).collect();
    }
    let mut postings: Vec<&Vec<u32>> = grams.iter().filter_map(|gram| index.get(gram)).collect();
    if postings.len() != grams.len() {
        return Vec::new();
    }
    postings.sort_by_key(|ids| ids.len());
    let mut candidates = postings[0].clone();
    for ids in postings.iter().skip(1) {
        candidates.retain(|candidate| ids.binary_search(candidate).is_ok());
        if candidates.is_empty() {
            break;
        }
    }
    candidates.into_iter().map(|index| index as usize).collect()
}

/// A name within `k` OSA edits must retain all but at most four distinct query
/// trigrams per edit. The filter therefore stays complete while skipping most
/// entries for longer queries; short queries safely fall back to a full scan.
fn fuzzy_candidates(
    query: &str,
    max_edits: usize,
    index: &HashMap<u64, Vec<u32>>,
    entry_count: usize,
) -> Vec<usize> {
    let grams = unique_trigrams(&query.to_lowercase());
    let minimum_overlap = grams.len().saturating_sub(max_edits.saturating_mul(4));
    if minimum_overlap == 0 {
        return (0..entry_count).collect();
    }

    let mut overlaps = HashMap::<u32, usize>::new();
    for gram in &grams {
        if let Some(postings) = index.get(gram) {
            for index in postings {
                *overlaps.entry(*index).or_default() += 1;
            }
        }
    }
    overlaps
        .into_iter()
        .filter_map(|(index, overlap)| (overlap >= minimum_overlap).then_some(index as usize))
        .collect()
}

fn matches_query(
    entry: &Entry,
    query: Option<&str>,
    query_glob: Option<&GlobMatcher>,
    exact: bool,
    case_sensitive: bool,
    fuzzy: bool,
    max_edits: Option<usize>,
) -> Result<bool> {
    let Some(query) = query else {
        return Ok(true);
    };
    if let Some(matcher) = query_glob {
        return Ok(matcher.is_match(&entry.name));
    }
    if fuzzy {
        let threshold = max_edits.unwrap_or_else(|| if query.chars().count() <= 5 { 1 } else { 2 });
        return Ok(fuzzy_distance_within(query, entry, case_sensitive, threshold).is_some());
    }

    let (candidate, query) = if case_sensitive {
        (entry.name.clone(), query.to_owned())
    } else {
        (entry.name.to_lowercase(), query.to_lowercase())
    };
    if exact {
        Ok(candidate == query)
    } else {
        Ok(candidate.contains(query.as_str()))
    }
}

fn fuzzy_distance(query: &str, entry: &Entry, case_sensitive: bool) -> usize {
    let stem = if query.contains('.') {
        entry.name.as_str()
    } else {
        FsPath::new(&entry.name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or(&entry.name)
    };
    if case_sensitive {
        strsim::osa_distance(query, stem)
    } else {
        strsim::osa_distance(&query.to_lowercase(), &stem.to_lowercase())
    }
}

fn fuzzy_distance_within(
    query: &str,
    entry: &Entry,
    case_sensitive: bool,
    max_edits: usize,
) -> Option<usize> {
    let stem = if query.contains('.') {
        entry.name.as_str()
    } else {
        FsPath::new(&entry.name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or(&entry.name)
    };
    // OSA distance is at least the difference in Unicode scalar counts. This
    // inexpensive bound skips dynamic programming for most differently sized
    // names, especially when fuzzy queries are short.
    let char_count = |value: &str| {
        if case_sensitive {
            value.chars().count()
        } else {
            value.chars().flat_map(char::to_lowercase).count()
        }
    };
    if char_count(query).abs_diff(char_count(stem)) > max_edits {
        return None;
    }

    let query = if case_sensitive {
        Cow::Borrowed(query)
    } else {
        Cow::Owned(query.to_lowercase())
    };
    let stem = if case_sensitive {
        Cow::Borrowed(stem)
    } else {
        Cow::Owned(stem.to_lowercase())
    };
    let distance = strsim::osa_distance(query.as_ref(), stem.as_ref());
    (distance <= max_edits).then_some(distance)
}

fn compare_names(left: &Entry, right: &Entry, case_sensitive: bool) -> std::cmp::Ordering {
    if case_sensitive {
        left.name.cmp(&right.name)
    } else {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.name.cmp(&right.name))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntryKind {
    File,
    Directory,
}

fn parse_kind(value: &str) -> Result<Option<EntryKind>> {
    match value.to_ascii_lowercase().as_str() {
        "" | "any" => Ok(None),
        "file" | "files" => Ok(Some(EntryKind::File)),
        "dir" | "directory" | "directories" => Ok(Some(EntryKind::Directory)),
        other => bail!("unknown kind '{other}'; expected any, file, or dir"),
    }
}

fn build_glob(pattern: &str, case_sensitive: bool) -> Result<GlobMatcher> {
    GlobBuilder::new(pattern)
        .case_insensitive(!case_sensitive)
        .literal_separator(true)
        .build()
        .with_context(|| format!("invalid glob pattern '{pattern}'"))
        .map(|glob| glob.compile_matcher())
}

fn contains_glob_meta(value: &str) -> bool {
    value
        .chars()
        .any(|character| matches!(character, '*' | '?' | '[' | '{'))
}

fn normalize_extensions(values: &[String], case_sensitive: bool) -> Vec<String> {
    values
        .iter()
        .map(|value| {
            let extension = value.trim().trim_start_matches('.');
            if case_sensitive {
                extension.to_owned()
            } else {
                extension.to_lowercase()
            }
        })
        .collect()
}

fn extension_of(name: &str) -> String {
    FsPath::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_owned()
}

fn normalize_path(path: &str) -> String {
    path.replace('\\', "/")
}

/// The identity key used by the index and the store: separators become `/`,
/// trailing separators are removed, and case is folded. Two paths with the
/// same key are treated as the same record.
pub fn path_identity_key(path: &str) -> String {
    let mut path = normalize_path(path);
    while path.len() > 1 && path.ends_with('/') {
        path.pop();
    }
    path.to_lowercase()
}

/// Half-open `[lower, upper)` range containing exactly the identity keys of
/// the descendants of `key` (itself an identity key; for `/` the range also
/// contains `/`). `/` and `0` are adjacent code points, so every key beginning
/// with `key/` sorts inside it, in both Rust and SQLite binary collation.
pub fn descendant_key_range(key: &str) -> (String, String) {
    let mut lower = key.to_owned();
    if !lower.ends_with('/') {
        lower.push('/');
    }
    let mut upper = lower.clone();
    upper.pop();
    upper.push('0');
    (lower, upper)
}

fn is_under(path: &str, root: &str, case_sensitive: bool) -> bool {
    let path = normalize_path(path);
    let mut root = normalize_path(root);
    while root.len() > 1 && root.ends_with('/') {
        root.pop();
    }
    let (path, root) = if case_sensitive {
        (path, root)
    } else {
        (path.to_lowercase(), root.to_lowercase())
    };
    path == root
        || (root == "/" && path.starts_with('/'))
        || path
            .strip_prefix(&root)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

#[derive(Clone, Copy)]
enum CompareOp {
    Lt,
    Le,
    Eq,
    Ne,
    Ge,
    Gt,
}

#[derive(Clone, Copy)]
struct NumericFilter {
    op: CompareOp,
    value: f64,
}

impl NumericFilter {
    fn matches(self, actual: f64) -> bool {
        match self.op {
            CompareOp::Lt => actual < self.value,
            CompareOp::Le => actual <= self.value,
            CompareOp::Eq => actual == self.value,
            CompareOp::Ne => actual != self.value,
            CompareOp::Ge => actual >= self.value,
            CompareOp::Gt => actual > self.value,
        }
    }
}

#[derive(Clone, Copy)]
struct DateFilter {
    op: CompareOp,
    value: f64,
    day_end: Option<f64>,
}

impl DateFilter {
    fn matches(self, timestamp: i64) -> bool {
        let actual = timestamp as f64;
        if let Some(end) = self.day_end {
            return match self.op {
                CompareOp::Lt => actual < self.value,
                CompareOp::Le => actual < end,
                CompareOp::Eq => actual >= self.value && actual < end,
                CompareOp::Ne => actual < self.value || actual >= end,
                CompareOp::Ge => actual >= self.value,
                CompareOp::Gt => actual >= end,
            };
        }
        NumericFilter {
            op: self.op,
            value: self.value,
        }
        .matches(actual)
    }
}

fn parse_operator(value: &str) -> (CompareOp, &str) {
    for (prefix, op) in [
        (">=", CompareOp::Ge),
        ("<=", CompareOp::Le),
        ("!=", CompareOp::Ne),
        (">", CompareOp::Gt),
        ("<", CompareOp::Lt),
        ("=", CompareOp::Eq),
    ] {
        if let Some(rest) = value.strip_prefix(prefix) {
            return (op, rest.trim());
        }
    }
    (CompareOp::Eq, value.trim())
}

fn parse_size_filter(value: &str) -> Result<NumericFilter> {
    let (op, body) = parse_operator(value);
    let split = body
        .find(|character: char| !(character.is_ascii_digit() || character == '.'))
        .unwrap_or(body.len());
    let (number, suffix) = body.split_at(split);
    if number.is_empty() {
        bail!("size filter '{value}' has no numeric value");
    }
    let amount: f64 = number
        .parse()
        .with_context(|| format!("invalid size value '{number}'"))?;
    if !amount.is_finite() || amount < 0.0 {
        bail!("size filter must be a finite non-negative number");
    }
    let multiplier = match suffix.trim().to_ascii_lowercase().as_str() {
        "" | "b" | "byte" | "bytes" => 1.0,
        "k" | "kb" => 1_000.0,
        "m" | "mb" => 1_000_000.0,
        "g" | "gb" => 1_000_000_000.0,
        "t" | "tb" => 1_000_000_000_000.0,
        "ki" | "kib" => 1_024.0,
        "mi" | "mib" => 1_048_576.0,
        "gi" | "gib" => 1_073_741_824.0,
        "ti" | "tib" => 1_099_511_627_776.0,
        _ => bail!("unknown size unit '{suffix}'"),
    };
    Ok(NumericFilter {
        op,
        value: amount * multiplier,
    })
}

fn parse_date_filter(value: &str) -> Result<DateFilter> {
    let (op, body) = parse_operator(value);
    if let Ok(date) = NaiveDate::parse_from_str(body, "%Y-%m-%d") {
        let start = local_midnight(date, body)?.timestamp() as f64;
        let next_date = date
            .succ_opt()
            .ok_or_else(|| anyhow!("date '{body}' is out of range"))?;
        let end = local_midnight(next_date, body)?.timestamp() as f64;
        Ok(DateFilter {
            op,
            value: start,
            day_end: Some(end),
        })
    } else {
        let date_time: DateTime<chrono::FixedOffset> = DateTime::parse_from_rfc3339(body)
            .with_context(|| format!("invalid date filter '{value}'; use YYYY-MM-DD or RFC3339"))?;
        Ok(DateFilter {
            op,
            value: date_time.timestamp() as f64,
            day_end: None,
        })
    }
}

fn local_midnight(date: NaiveDate, requested_date: &str) -> Result<DateTime<Local>> {
    let midnight = date
        .and_hms_opt(0, 0, 0)
        .ok_or_else(|| anyhow!("invalid local midnight for date '{requested_date}'"))?;
    match Local.from_local_datetime(&midnight) {
        LocalResult::Single(value) => Ok(value),
        LocalResult::Ambiguous(first, _) => Ok(first),
        LocalResult::None => bail!("date '{requested_date}' has no local midnight"),
    }
}

#[derive(Clone, Copy)]
struct AttributeFilter {
    mask: u32,
    set: bool,
    dotted_hidden: bool,
    directory: bool,
}

impl AttributeFilter {
    fn matches(self, entry: &Entry) -> bool {
        let present = (entry.attributes & self.mask) != 0
            || (self.directory && entry.is_dir)
            || (self.dotted_hidden
                && entry
                    .name
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(&entry.name)
                    .starts_with('.'));
        present == self.set
    }
}

fn parse_attribute_filter(value: &str) -> Result<AttributeFilter> {
    let value = value.trim();
    let (set, name) = if let Some(name) = value.strip_prefix('!') {
        (false, name.trim())
    } else if let Some(name) = value.strip_prefix('-') {
        (false, name.trim())
    } else {
        (true, value)
    };
    let (mask, dotted_hidden, directory) = match name.to_ascii_lowercase().as_str() {
        "hidden" | "h" => (attribute::HIDDEN, true, false),
        "system" | "s" => (attribute::SYSTEM, false, false),
        "readonly" | "read-only" | "ro" => (attribute::READONLY, false, false),
        "archive" | "a" => (attribute::ARCHIVE, false, false),
        "reparse" | "reparse-point" | "symlink" => (attribute::REPARSE_POINT, false, false),
        "directory" | "dir" => (attribute::DIRECTORY, false, true),
        other => bail!("unknown attribute '{other}'"),
    };
    Ok(AttributeFilter {
        mask,
        set,
        dotted_hidden,
        directory,
    })
}

pub const SCHEMA_VERSION: i32 = 2;

/// SQLite-backed entry store. Schema upgrades are guarded by `user_version`.
///
/// Rows are keyed by [`path_identity_key`], the same identity the in-memory
/// index uses, so subtree deletes are indexed range scans. The store is a
/// startup cache rebuilt by the first full scan: databases from an older
/// schema are discarded rather than migrated.
pub struct Store {
    connection: Connection,
}

impl Store {
    pub fn open(path: impl AsRef<FsPath>) -> Result<Self> {
        let connection = Connection::open(path).context("opening Compass SQLite database")?;
        Self::from_connection(connection)
    }

    pub fn in_memory() -> Result<Self> {
        Self::from_connection(Connection::open_in_memory()?)
    }

    fn from_connection(connection: Connection) -> Result<Self> {
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        let version: i32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            bail!("database schema version {version} is newer than supported version {SCHEMA_VERSION}");
        }
        if version < SCHEMA_VERSION {
            // Version 1 keyed rows by the raw path, so its rows cannot satisfy
            // the identity-key invariant. The cache is rebuilt by the next scan.
            connection.execute_batch(
                "BEGIN IMMEDIATE;
                 DROP INDEX IF EXISTS entries_name_idx;
                 DROP TABLE IF EXISTS entries;
                 CREATE TABLE entries (
                    key TEXT PRIMARY KEY NOT NULL,
                    path TEXT NOT NULL,
                    name TEXT NOT NULL,
                    size INTEGER,
                    created INTEGER,
                    modified INTEGER,
                    is_dir INTEGER NOT NULL,
                    attributes INTEGER NOT NULL
                 ) WITHOUT ROWID;
                 PRAGMA user_version = 2;
                 COMMIT;",
            )?;
        }
        Ok(Self { connection })
    }

    pub fn load_entries(&self) -> Result<Vec<Entry>> {
        let mut statement = self.connection.prepare(
            "SELECT path, name, size, created, modified, is_dir, attributes FROM entries ORDER BY key",
        )?;
        let entries = statement
            .query_map([], |row| {
                Ok(Entry {
                    path: row.get(0)?,
                    name: row.get(1)?,
                    size: row.get::<_, Option<i64>>(2)?.map(|value| value as u64),
                    created: row.get(3)?,
                    modified: row.get(4)?,
                    is_dir: row.get::<_, i64>(5)? != 0,
                    attributes: row.get::<_, i64>(6)? as u32,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(entries)
    }

    /// Atomically replace all indexed entries.
    pub fn save_entries(&mut self, entries: &[Entry]) -> Result<()> {
        let transaction = self.connection.transaction()?;
        transaction.execute("DELETE FROM entries", [])?;
        insert_entries(&transaction, entries)?;
        transaction.commit()?;
        Ok(())
    }

    /// Atomically insert or replace entries by path.
    pub fn upsert_entries(&mut self, entries: &[Entry]) -> Result<()> {
        let transaction = self.connection.transaction()?;
        insert_entries(&transaction, entries)?;
        transaction.commit()?;
        Ok(())
    }

    /// Apply watcher changes atomically. Each removed path deletes that entry
    /// and any descendants at a path-separator boundary, then upserts are
    /// applied. This is useful for both file removals and removed directories.
    pub fn apply_changes(&mut self, upserts: &[Entry], removed_paths: &[String]) -> Result<()> {
        let transaction = self.connection.transaction()?;
        for path in removed_paths {
            delete_subtree_in(&transaction, path)?;
        }
        insert_entries(&transaction, upserts)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn delete_subtree(&mut self, path: &str) -> Result<()> {
        let transaction = self.connection.transaction()?;
        delete_subtree_in(&transaction, path)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn clear(&mut self) -> Result<()> {
        self.connection.execute("DELETE FROM entries", [])?;
        Ok(())
    }

    pub fn schema_version(&self) -> Result<i32> {
        Ok(self
            .connection
            .pragma_query_value(None, "user_version", |row| row.get(0))?)
    }
}

fn insert_entries(transaction: &Transaction<'_>, entries: &[Entry]) -> Result<()> {
    let mut statement = transaction.prepare_cached(
        "INSERT INTO entries (key, path, name, size, created, modified, is_dir, attributes)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(key) DO UPDATE SET
           path=excluded.path, name=excluded.name, size=excluded.size,
           created=excluded.created, modified=excluded.modified,
           is_dir=excluded.is_dir, attributes=excluded.attributes",
    )?;
    for entry in entries {
        let size: Option<i64> = entry
            .size
            .map(|value| i64::try_from(value).context("file size exceeds SQLite integer range"))
            .transpose()?;
        statement.execute(params![
            path_identity_key(&entry.path),
            entry.path,
            entry.name,
            size,
            entry.created,
            entry.modified,
            if entry.is_dir { 1_i64 } else { 0_i64 },
            i64::from(entry.attributes),
        ])?;
    }
    Ok(())
}

fn delete_subtree_in(transaction: &Transaction<'_>, path: &str) -> Result<()> {
    let key = path_identity_key(path);
    let (lower, upper) = descendant_key_range(&key);
    // Separate primary-key lookup and range statements, so a delete costs the
    // size of the removed subtree rather than a scan of the whole table.
    transaction
        .prepare_cached("DELETE FROM entries WHERE key = ?1")?
        .execute([&key])?;
    transaction
        .prepare_cached("DELETE FROM entries WHERE key >= ?1 AND key < ?2")?
        .execute([&lower, &upper])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn entry(path: &str, name: &str, size: Option<u64>, is_dir: bool, attributes: u32) -> Entry {
        Entry {
            path: path.to_owned(),
            name: name.to_owned(),
            size,
            created: Some(1_735_689_600),
            modified: Some(1_735_689_600),
            is_dir,
            attributes,
        }
    }

    #[test]
    fn substring_trigram_and_case_sensitivity() {
        let index = SearchIndex::new(vec![
            entry("C:/docs/Readme.md", "Readme.md", Some(10), false, 0),
            entry("C:/docs/read-me.md", "read-me.md", Some(11), false, 0),
        ]);
        let mut request = SearchRequest {
            query: Some("read".into()),
            ..Default::default()
        };
        assert_eq!(index.search(&request).unwrap().len(), 2);
        request.case_sensitive = true;
        assert_eq!(index.search(&request).unwrap().len(), 1);
        request.exact = true;
        assert!(index.search(&request).unwrap().is_empty());
    }

    #[test]
    fn wildcard_under_and_extension_filters_compose() {
        let index = SearchIndex::new(vec![
            entry("C:/work/project/a.rs", "a.rs", Some(5), false, 0),
            entry("C:/work/project2/b.rs", "b.rs", Some(5), false, 0),
            entry("C:/work/project/c.txt", "c.txt", Some(5), false, 0),
        ]);
        let request = SearchRequest {
            query: Some("*.rs".into()),
            under: Some("C:\\work\\project".into()),
            extensions: vec!["rs".into()],
            ..Default::default()
        };
        let results = index.search(&request).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].path, "C:/work/project/a.rs");
    }

    #[test]
    fn plain_path_filter_is_a_substring_and_unicode_trigrams_are_complete() {
        let index = SearchIndex::new(vec![
            entry(
                "C:/Users/Ana/Ångström.txt",
                "Ångström.txt",
                Some(2),
                false,
                0,
            ),
            entry("C:/Users/Bob/other.txt", "other.txt", Some(2), false, 0),
        ]);
        let request = SearchRequest {
            query: Some("NGS".into()),
            path: Some("users/ana".into()),
            ..Default::default()
        };
        let results = index.search(&request).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, "Ångström.txt");
    }

    #[test]
    fn fuzzy_options_are_validated_before_scanning_even_an_empty_index() {
        let index = SearchIndex::new(Vec::new());
        let request = SearchRequest {
            fuzzy: true,
            ..Default::default()
        };
        assert!(index.search(&request).is_err());

        let request = SearchRequest {
            query: Some("readme".into()),
            fuzzy: true,
            exact: true,
            ..Default::default()
        };
        assert!(index.search(&request).is_err());

        let request = SearchRequest {
            query: Some("read*".into()),
            fuzzy: true,
            ..Default::default()
        };
        assert!(index.search(&request).is_err());
    }

    #[test]
    fn size_date_kind_attributes_and_unknown_metadata() {
        let index = SearchIndex::new(vec![
            entry("/tmp/.secret.txt", ".secret.txt", Some(2_000), false, 0),
            entry("/tmp/folder", "folder", None, true, attribute::DIRECTORY),
        ]);
        let request = SearchRequest {
            size: Some(">=1KiB".into()),
            created: Some(">=2024-12-01".into()),
            kind: "file".into(),
            attributes: vec!["hidden".into()],
            ..Default::default()
        };
        let results = index.search(&request).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].name, ".secret.txt");

        let unknown_size = SearchIndex::new(vec![entry("/x", "x", None, false, 0)]);
        let request = SearchRequest {
            size: Some(">0".into()),
            ..Default::default()
        };
        assert!(unknown_size.search(&request).unwrap().is_empty());
    }

    #[test]
    fn iso_date_filter_matches_the_local_calendar_day() {
        let date = NaiveDate::from_ymd_opt(2025, 1, 1).unwrap();
        let created = local_midnight(date, "test").unwrap().timestamp() + 4_321;
        let index = SearchIndex::new(vec![Entry {
            created: Some(created),
            ..entry("/x/a", "a", Some(1), false, 0)
        }]);
        let request = SearchRequest {
            created: Some("2025-01-01".into()),
            ..Default::default()
        };
        assert_eq!(index.search(&request).unwrap().len(), 1);
    }

    #[test]
    fn fuzzy_matches_stem_and_ranks_closest_first() {
        let index = SearchIndex::new(vec![
            entry("/x/foobaz.txt", "foobaz.txt", Some(1), false, 0),
            entry("/x/foo.txt", "foo.txt", Some(1), false, 0),
            entry("/x/fob.txt", "fob.txt", Some(1), false, 0),
        ]);
        let request = SearchRequest {
            query: Some("foo".into()),
            fuzzy: true,
            ..Default::default()
        };
        let results = index.search(&request).unwrap();
        assert_eq!(results[0].name, "foo.txt");
        assert!(results.iter().any(|entry| entry.name == "fob.txt"));
        assert!(!results.iter().any(|entry| entry.name == "foobaz.txt"));
    }

    #[test]
    fn fuzzy_length_filter_uses_case_folded_unicode_scalar_counts() {
        let index = SearchIndex::new(vec![
            entry("/x/İ.txt", "İ.txt", Some(1), false, 0),
            entry("/x/猫猫猫.txt", "猫猫猫.txt", Some(1), false, 0),
        ]);
        let request = SearchRequest {
            query: Some("i\u{307}".into()),
            fuzzy: true,
            max_edits: Some(0),
            ..Default::default()
        };
        assert_eq!(
            index
                .search(&request)
                .unwrap()
                .into_iter()
                .map(|entry| entry.name)
                .collect::<Vec<_>>(),
            vec!["İ.txt"]
        );

        let too_short = entry("/x/猫.txt", "猫.txt", Some(1), false, 0);
        assert_eq!(fuzzy_distance_within("猫猫猫", &too_short, true, 1), None);
    }

    #[test]
    fn fuzzy_trigram_candidates_preserve_all_matches_within_threshold() {
        let entries = vec![
            entry(
                "/x/abcdefghijklmn.txt",
                "abcdefghijklmn.txt",
                Some(1),
                false,
                0,
            ),
            entry(
                "/x/abcedfghijklmn.txt",
                "abcedfghijklmn.txt",
                Some(1),
                false,
                0,
            ),
            entry(
                "/x/abcdxfghijklmn.txt",
                "abcdxfghijklmn.txt",
                Some(1),
                false,
                0,
            ),
            entry(
                "/x/zzzzzzzzzzzzzz.txt",
                "zzzzzzzzzzzzzz.txt",
                Some(1),
                false,
                0,
            ),
        ];
        let query = "abcdefghijklmn";
        let expected: Vec<_> = entries
            .iter()
            .filter(|entry| {
                strsim::osa_distance(
                    query,
                    FsPath::new(&entry.name)
                        .file_stem()
                        .unwrap()
                        .to_str()
                        .unwrap(),
                ) <= 2
            })
            .map(|entry| entry.name.clone())
            .collect();
        let index = SearchIndex::new(entries);
        let request = SearchRequest {
            query: Some(query.into()),
            fuzzy: true,
            max_edits: Some(2),
            ..Default::default()
        };
        let actual: Vec<_> = index
            .search(&request)
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert_eq!(actual.len(), expected.len());
        for name in expected {
            assert!(
                actual.contains(&name),
                "fuzzy candidate filter omitted {name}"
            );
        }
    }

    #[test]
    fn incremental_index_updates_remove_subtrees_and_replace_paths() {
        let mut index = SearchIndex::new(vec![
            entry("/work/project/a.rs", "old-a.rs", Some(1), false, 0),
            entry("/work/project/sub/b.rs", "old-b.rs", Some(1), false, 0),
            entry("/work/project2/c.rs", "other.rs", Some(1), false, 0),
        ]);
        index.apply_changes(
            vec![entry("/work/project/new.rs", "new.rs", Some(2), false, 0)],
            &["\\work\\project".into()],
        );
        let request = SearchRequest {
            query: Some("old".into()),
            ..Default::default()
        };
        assert!(index.search(&request).unwrap().is_empty());
        assert_eq!(index.active_entries().count(), 2);

        let replacement = entry("/work/project2/c.rs", "updated.rs", Some(3), false, 0);
        index.apply_changes(vec![replacement.clone()], &[]);
        let exact = SearchRequest {
            query: Some("updated.rs".into()),
            exact: true,
            ..Default::default()
        };
        assert_eq!(index.search(&exact).unwrap(), vec![replacement]);
        let stale = SearchRequest {
            query: Some("other.rs".into()),
            ..Default::default()
        };
        assert!(index.search(&stale).unwrap().is_empty());

        index.delete_subtree("/work");
        assert_eq!(index.active_entries().count(), 0);
        assert!(index.search(&SearchRequest::default()).unwrap().is_empty());
    }

    #[test]
    fn deleting_subtree_scans_descendants_past_lexically_interleaved_sibling() {
        let root = entry("C:/work", "work", Some(0), true, attribute::DIRECTORY);
        let descendant = entry("C:/work/a/file.rs", "file.rs", Some(1), false, 0);
        let sibling = entry("C:/work-old/file.rs", "sibling.rs", Some(1), false, 0);
        let mut index = SearchIndex::new(vec![root, descendant, sibling.clone()]);

        index.delete_subtree("c:\\work\\");

        assert_eq!(index.active_entries().count(), 1);
        assert_eq!(index.active_entries().next(), Some(&sibling));
    }

    #[test]
    fn sqlite_round_trip_and_schema_version() {
        let mut store = Store::in_memory().unwrap();
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        let entries = vec![entry("/x/a", "a", Some(0), false, attribute::HIDDEN)];
        store.save_entries(&entries).unwrap();
        assert_eq!(store.load_entries().unwrap(), entries);
        store
            .upsert_entries(&[entry("/x/a", "renamed", Some(1), false, 0)])
            .unwrap();
        assert_eq!(store.load_entries().unwrap()[0].name, "renamed");
        store.clear().unwrap();
        assert!(store.load_entries().unwrap().is_empty());
    }

    #[test]
    fn sqlite_apply_changes_deletes_only_separator_bounded_subtrees() {
        let mut store = Store::in_memory().unwrap();
        store
            .save_entries(&[
                entry("C:/work/project/a.rs", "a.rs", Some(5), false, 0),
                entry("C:/work/project/sub/b.rs", "b.rs", Some(6), false, 0),
                entry("C:/work/project2/c.rs", "c.rs", Some(7), false, 0),
            ])
            .unwrap();
        store
            .apply_changes(
                &[entry("C:/work/project/new.rs", "new.rs", Some(8), false, 0)],
                &["C:\\work\\project".into()],
            )
            .unwrap();
        let paths: Vec<String> = store
            .load_entries()
            .unwrap()
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        assert_eq!(
            paths,
            vec![
                "C:/work/project/new.rs".to_owned(),
                "C:/work/project2/c.rs".to_owned(),
            ]
        );
    }

    #[test]
    fn sqlite_uses_index_identity_for_upserts_and_subtree_deletes() {
        let mut store = Store::in_memory().unwrap();
        store
            .save_entries(&[
                entry("C:\\Été", "Été", None, true, attribute::DIRECTORY),
                entry("C:\\Été\\a.txt", "a.txt", Some(1), false, 0),
                entry("C:\\Été-old\\b.txt", "b.txt", Some(1), false, 0),
            ])
            .unwrap();
        // Same identity (slashes and Unicode case differ): replaces, not duplicates.
        store
            .upsert_entries(&[entry("c:/été/A.TXT", "A.TXT", Some(2), false, 0)])
            .unwrap();
        let loaded = store.load_entries().unwrap();
        assert_eq!(loaded.len(), 3);
        assert!(loaded.iter().any(|entry| entry.path == "c:/été/A.TXT"));

        store.delete_subtree("c:/ÉTÉ/").unwrap();
        let paths: Vec<_> = store
            .load_entries()
            .unwrap()
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        assert_eq!(paths, vec!["C:\\Été-old\\b.txt".to_owned()]);
    }

    #[test]
    fn sqlite_subtree_delete_is_an_indexed_range_not_a_table_scan() {
        let store = Store::in_memory().unwrap();
        for sql in [
            "DELETE FROM entries WHERE key = 'c:/x'",
            "DELETE FROM entries WHERE key >= 'c:/x/' AND key < 'c:/x0'",
        ] {
            let plan: Vec<String> = store
                .connection
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap()
                .query_map([], |row| row.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            assert!(
                plan.iter().any(|step| step.contains("PRIMARY KEY")),
                "{sql} does not use the primary key: {plan:?}"
            );
        }
    }

    #[test]
    fn sqlite_discards_version_one_cache() {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE entries (path TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL,
                   size INTEGER, created INTEGER, modified INTEGER, is_dir INTEGER NOT NULL,
                   attributes INTEGER NOT NULL);
                 CREATE INDEX entries_name_idx ON entries(name);
                 INSERT INTO entries VALUES ('C:/old', 'old', 1, NULL, NULL, 0, 0);
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        let mut store = Store::from_connection(connection).unwrap();
        assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
        assert!(store.load_entries().unwrap().is_empty());
        store
            .save_entries(&[entry("C:/new", "new", Some(1), false, 0)])
            .unwrap();
        assert_eq!(store.load_entries().unwrap().len(), 1);
    }

    #[test]
    fn index_len_counts_live_records_only() {
        let mut index = SearchIndex::new(vec![
            entry("/a/x", "x", Some(1), false, 0),
            entry("/a/y", "y", Some(1), false, 0),
        ]);
        index.apply_changes(vec![entry("/A/X", "X", Some(2), false, 0)], &[]);
        assert_eq!(index.len(), 2);
        index.delete_subtree("/a");
        assert!(index.is_empty());
    }

    /// Manual release-mode benchmark: `cargo test -p compass-core --release
    /// benchmark_one_million_entries -- --ignored --nocapture`. Reports p95
    /// latency for exact, substring, wildcard, and short fuzzy searches.
    #[test]
    #[ignore = "manual 1M-entry memory/performance benchmark"]
    fn benchmark_one_million_entries() {
        let build_started = Instant::now();
        let entries: Vec<Entry> = (0..1_000_000)
            .map(|index| {
                let name = if index % 5_000 == 0 {
                    format!("x{:02}.txt", (index / 5_000) % 100)
                } else {
                    format!("document-{index:07}.txt")
                };
                let path = if index % 5_000 == 0 {
                    format!("C:/benchmark/{index}/{name}")
                } else {
                    format!("C:/benchmark/{name}")
                };
                Entry {
                    path,
                    name,
                    size: Some((index % 1_000_000) as u64),
                    created: None,
                    modified: None,
                    is_dir: false,
                    attributes: 0,
                }
            })
            .collect();
        let index = SearchIndex::new(entries);
        let build_elapsed = build_started.elapsed();

        let mut samples: [Vec<std::time::Duration>; 4] =
            std::array::from_fn(|_| Vec::with_capacity(100));
        let mut total_hits = [0usize; 4];
        for iteration in 0..100 {
            let mut value = 900_001 + iteration;
            if value % 5_000 == 0 {
                value += 1;
            }
            let expected_name = format!("document-{value:07}.txt");
            let cases = [
                SearchRequest {
                    query: Some(expected_name.clone()),
                    exact: true,
                    ..Default::default()
                },
                SearchRequest {
                    query: Some(format!("{value:07}")),
                    ..Default::default()
                },
                SearchRequest {
                    query: Some(format!("document-{value:07}.*")),
                    ..Default::default()
                },
                SearchRequest {
                    query: Some("x0O".into()),
                    fuzzy: true,
                    max_edits: Some(1),
                    ..Default::default()
                },
            ];

            for (case_index, request) in cases.iter().enumerate() {
                let started = Instant::now();
                let results = index.search(request).unwrap();
                samples[case_index].push(started.elapsed());
                total_hits[case_index] += results.len();
                if case_index < 3 {
                    assert_eq!(results.len(), 1);
                    assert_eq!(results[0].name, expected_name);
                } else {
                    // There are two records for each x00 through x09 name.
                    // Each is one edit from this short fuzzy query.
                    assert_eq!(results.len(), 20);
                }
            }
        }

        let entry_heap: usize = index
            .entries
            .iter()
            .map(|entry| entry.path.capacity() + entry.name.capacity())
            .sum();
        let sorted_path_heap: usize = index.sorted_paths.keys().map(String::capacity).sum();
        let exact_heap: usize = index
            .exact_folded
            .iter()
            .map(|(key, values)| key.capacity() + values.capacity() * std::mem::size_of::<u32>())
            .sum();
        let trigram_heap: usize = index
            .trigrams_folded
            .iter()
            .map(|(key, values)| {
                std::mem::size_of_val(key) + values.capacity() * std::mem::size_of::<u32>()
            })
            .sum();
        let table_slots = index.exact_folded.capacity() * std::mem::size_of::<(String, Vec<u32>)>()
            + index.trigrams_folded.capacity() * std::mem::size_of::<(u64, Vec<u32>)>()
            + index.sorted_paths.len() * std::mem::size_of::<(String, u32)>();
        let estimated_bytes = index.entries.capacity() * std::mem::size_of::<Entry>()
            + index.active.capacity() * std::mem::size_of::<bool>()
            + entry_heap
            + sorted_path_heap
            + exact_heap
            + trigram_heap
            + table_slots;
        let p95 = |values: &[std::time::Duration]| {
            let mut sorted = values.to_vec();
            sorted.sort_unstable();
            let rank = (sorted.len() * 95).div_ceil(100);
            sorted[rank - 1]
        };
        eprintln!(
            "1M entries: build={:.2?}; 100 searches each: exact hits={} p95={:.2?}, substring hits={} p95={:.2?}, wildcard hits={} p95={:.2?}, fuzzy-short hits={} p95={:.2?}; estimated retained index payload={:.1} MiB (string/vector capacities and nominal map slots; excludes allocator, B-tree node, and hash control overhead)",
            build_elapsed,
            total_hits[0], p95(&samples[0]),
            total_hits[1], p95(&samples[1]),
            total_hits[2], p95(&samples[2]),
            total_hits[3], p95(&samples[3]),
            estimated_bytes as f64 / (1024.0 * 1024.0),
        );
        assert_eq!(total_hits, [100, 100, 100, 2_000]);
    }
}
