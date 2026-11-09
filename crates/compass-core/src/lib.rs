//! Shared records, search filtering, and SQLite persistence for Compass.

use std::borrow::{Borrow, Cow};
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

mod index;
mod postings;

pub use index::{MemoryReport, SearchIndex};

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

/// Distinct trigrams of `folded` (already case-folded), sorted. Each is
/// three code points packed into one integer.
fn trigram_keys(folded: &str) -> Vec<u64> {
    let chars: Vec<char> = folded.chars().collect();
    let mut grams: Vec<u64> = chars
        .windows(3)
        .map(|window| ((window[0] as u64) << 42) | ((window[1] as u64) << 21) | (window[2] as u64))
        .collect();
    grams.sort_unstable();
    grams.dedup();
    grams
}

/// The default edit budget of a fuzzy query.
fn default_max_edits(query: &str) -> usize {
    if query.chars().count() <= 5 {
        1
    } else {
        2
    }
}

fn matches_query(
    name: &str,
    query: Option<&str>,
    query_glob: Option<&GlobMatcher>,
    exact: bool,
    case_sensitive: bool,
    fuzzy: bool,
    max_edits: Option<usize>,
) -> bool {
    let Some(query) = query else {
        return true;
    };
    if let Some(matcher) = query_glob {
        return matcher.is_match(name);
    }
    if fuzzy {
        let threshold = max_edits.unwrap_or_else(|| default_max_edits(query));
        return fuzzy_distance_within(query, name, case_sensitive, threshold).is_some();
    }
    if case_sensitive {
        return if exact {
            name == query
        } else {
            name.contains(query)
        };
    }
    if exact && name.is_ascii() && query.is_ascii() {
        return name.eq_ignore_ascii_case(query);
    }
    let (candidate, query) = (name.to_lowercase(), query.to_lowercase());
    if exact {
        candidate == query
    } else {
        candidate.contains(query.as_str())
    }
}

fn fuzzy_distance(query: &str, name: &str, case_sensitive: bool) -> usize {
    let stem = if query.contains('.') {
        name
    } else {
        FsPath::new(name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or(name)
    };
    if case_sensitive {
        strsim::osa_distance(query, stem)
    } else {
        strsim::osa_distance(&query.to_lowercase(), &stem.to_lowercase())
    }
}

fn fuzzy_distance_within(
    query: &str,
    name: &str,
    case_sensitive: bool,
    max_edits: usize,
) -> Option<usize> {
    let stem = if query.contains('.') {
        name
    } else {
        FsPath::new(name)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or(name)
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
    fold(&path)
}

/// The case folding behind path identity and the trigram index: Unicode
/// lowercase, one character at a time, with final sigma (`ς`) treated as
/// sigma (`σ`). Unlike `str::to_lowercase` it does not depend on context,
/// so it can be applied to each path component on its own.
fn fold_chars(value: &str) -> impl Iterator<Item = char> + '_ {
    value.chars().flat_map(char::to_lowercase).map(|character| {
        if character == '\u{3C2}' {
            '\u{3C3}'
        } else {
            character
        }
    })
}

fn fold(value: &str) -> String {
    if value.is_ascii() {
        value.to_ascii_lowercase()
    } else {
        fold_chars(value).collect()
    }
}

/// Whether two strings are equal after `fold`, without allocating.
fn fold_eq(left: &str, right: &str) -> bool {
    if left.is_ascii() && right.is_ascii() {
        left.eq_ignore_ascii_case(right)
    } else {
        fold_chars(left).eq(fold_chars(right))
    }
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
    fn matches(self, attributes: u32, is_dir: bool, name: &str) -> bool {
        let present = (attributes & self.mask) != 0
            || (self.directory && is_dir)
            || (self.dotted_hidden
                && name
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(name)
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
        let mut entries = Vec::new();
        self.for_each_entry(|entry| entries.push(entry))?;
        Ok(entries)
    }

    /// Load the stored entries straight into a search index, without an
    /// intermediate list of every record.
    pub fn load_index(&self) -> Result<SearchIndex> {
        let mut index = SearchIndex::default();
        self.for_each_entry(|entry| index.insert(entry))?;
        index.shrink_to_fit();
        Ok(index)
    }

    fn for_each_entry(&self, mut visit: impl FnMut(Entry)) -> Result<()> {
        let mut statement = self.connection.prepare(
            "SELECT path, name, size, created, modified, is_dir, attributes FROM entries ORDER BY key",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            visit(Entry {
                path: row.get(0)?,
                name: row.get(1)?,
                size: row.get::<_, Option<i64>>(2)?.map(|value| value as u64),
                created: row.get(3)?,
                modified: row.get(4)?,
                is_dir: row.get::<_, i64>(5)? != 0,
                attributes: row.get::<_, i64>(6)? as u32,
            });
        }
        Ok(())
    }

    /// Atomically replace all indexed entries. Accepts any sequence of
    /// entries or references, such as `SearchIndex::active_entries`, so a
    /// caller need not copy the index first.
    pub fn save_entries<E: Borrow<Entry>>(
        &mut self,
        entries: impl IntoIterator<Item = E>,
    ) -> Result<()> {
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

fn insert_entries<E: Borrow<Entry>>(
    transaction: &Transaction<'_>,
    entries: impl IntoIterator<Item = E>,
) -> Result<()> {
    let mut statement = transaction.prepare_cached(
        "INSERT INTO entries (key, path, name, size, created, modified, is_dir, attributes)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(key) DO UPDATE SET
           path=excluded.path, name=excluded.name, size=excluded.size,
           created=excluded.created, modified=excluded.modified,
           is_dir=excluded.is_dir, attributes=excluded.attributes",
    )?;
    for entry in entries {
        let entry = entry.borrow();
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
        assert_eq!(
            fuzzy_distance_within("猫猫猫", &too_short.name, true, 1),
            None
        );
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
        assert_eq!(index.active_entries().next(), Some(sibling));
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

        let estimated_bytes = index.memory_report().total();
        let p95 = |values: &[std::time::Duration]| {
            let mut sorted = values.to_vec();
            sorted.sort_unstable();
            let rank = (sorted.len() * 95).div_ceil(100);
            sorted[rank - 1]
        };
        eprintln!(
            "1M entries: build={:.2?}; 100 searches each: exact hits={} p95={:.2?}, substring hits={} p95={:.2?}, wildcard hits={} p95={:.2?}, fuzzy-short hits={} p95={:.2?}; estimated retained index payload={:.1} MiB (array, arena and posting capacities plus hash table buckets; excludes allocator overhead)",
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
