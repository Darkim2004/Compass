//! Shared records, search filtering, and SQLite persistence for Compass.

use std::borrow::Borrow;
use std::path::Path as FsPath;

use anyhow::{anyhow, bail, ensure, Context, Result};
use chrono::{DateTime, Local, LocalResult, NaiveDate, TimeZone};
use globset::{GlobBuilder, GlobMatcher};
use rusqlite::{params, Connection, OpenFlags, Rows, Transaction};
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
    /// Return the best matches first instead of in index order; see
    /// `rank.rs`. With `fuzzy`, names containing the query match as well
    /// as names within the edit budget. Absent from older requests.
    pub rank: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Response {
    pub entries: Vec<Entry>,
    pub complete: bool,
    /// The messages of `conditions`, kept for clients that predate them.
    pub warnings: Vec<String>,
    /// The index is still changing on its own (a full scan, the cached
    /// index loading, or the journal replay after a restart), so the same
    /// search may soon answer differently. An incomplete reply that is not
    /// indexing has a lasting gap (a folder that cannot be read, say), which
    /// asking again will not fill. Absent from older replies.
    #[serde(default)]
    pub indexing: bool,
    /// What the service knows to be wrong, or worth knowing, each with a
    /// severity and a code. Absent from older replies: see
    /// [`conditions_or_legacy`].
    #[serde(default)]
    pub conditions: Vec<Condition>,
}

impl Response {
    pub fn new(entries: Vec<Entry>) -> Self {
        Self {
            entries,
            complete: true,
            warnings: Vec::new(),
            indexing: false,
            conditions: Vec::new(),
        }
    }

    /// The reply's conditions, or one legacy warning per message from a
    /// service that predates them.
    pub fn conditions(&self) -> Vec<Condition> {
        conditions_or_legacy(&self.conditions, &self.warnings)
    }
}

pub mod condition;
mod index;
pub mod input;
mod matcher;
mod postings;
mod rank;

pub use condition::{conditions_or_legacy, Condition, Severity};
pub use index::{MemoryReport, NoPath, SearchIndex, VolumeId};
pub use rank::Scorer;

enum PathFilter {
    Glob(GlobMatcher),
    /// Folded unless the search is case-sensitive.
    Substring(String),
}

impl PathFilter {
    /// `scratch` is reused between calls.
    fn matches(&self, path: &str, case_sensitive: bool, scratch: &mut String) -> bool {
        match self {
            Self::Glob(matcher) => matcher.is_match(normalize_path(path)),
            Self::Substring(pattern) if case_sensitive => {
                normalize_path(path).contains(pattern.as_str())
            }
            Self::Substring(pattern) => {
                // Folding leaves separators alone, so they are normalized
                // in the folded copy.
                matcher::fold_into(path, scratch);
                if scratch.contains('\\') {
                    *scratch = scratch.replace('\\', "/");
                }
                scratch.contains(pattern.as_str())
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
                fold(extension)
            }
        })
        .collect()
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
        _ => {
            bail!("unknown size unit '{suffix}'; expected B, KB, MB, GB, TB or KiB, MiB, GiB, TiB")
        }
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
        other => bail!(
            "unknown attribute '{other}'; expected hidden, system, readonly, archive, reparse or directory, with ! to exclude"
        ),
    };
    Ok(AttributeFilter {
        mask,
        set,
        dotted_hidden,
        directory,
    })
}

pub const SCHEMA_VERSION: i32 = 5;

/// How far a volume's change journal has been applied to the stored
/// entries. It is saved in the same transaction as the changes it covers,
/// so after any interruption the store holds a consistent state to resume
/// from: entries, file names, position and renames under way all as of the
/// same record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    /// Names the volume. The caller chooses the form and looks it up by it.
    pub volume: String,
    /// File ID of the volume's root directory.
    pub root_id: u64,
    /// Identifies the journal; a different one cannot be resumed.
    pub journal_id: u64,
    /// The first journal record not yet applied.
    pub next_usn: i64,
    /// The renames under way at `next_usn`, in increasing order of file ID:
    /// each file whose old-name record was applied and whose new-name record
    /// was not, with the name it is renamed from. Only the old-name record
    /// says which name that is, and it is not read again (issue #96).
    pub renames: Vec<(u64, FileName)>,
}

/// One name of a file on a volume: the directory holding it, by file ID,
/// and the name within it. A file with hard links has several.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileName {
    pub parent: u64,
    pub name: String,
    /// False when `name` is a lossy stand-in for a name that is not valid
    /// Unicode.
    pub unicode: bool,
}

/// Receives one name of a file: the file's ID, its parent's, the name, and
/// whether the name is valid Unicode.
pub type NameVisitor<'a> = dyn FnMut(u64, u64, &str, bool) + 'a;

/// A whole volume to save: its checkpoint and every name of every file.
pub struct VolumeImage<'a> {
    pub checkpoint: Checkpoint,
    /// Hands every name to its argument, a file's names one after another,
    /// first known first. Files come in increasing order of ID taken as a
    /// signed 64-bit integer (the order of `ORDER BY id` in SQLite, where IDs
    /// are stored as `i64`), which [`Store::save_index`] relies on to compare
    /// with the stored names in one pass. It is run once.
    pub names: &'a dyn Fn(&mut NameVisitor<'_>),
}

/// How a batch changes the recovery state
/// ([`Store::apply_checkpointed_with_recovery`]).
#[derive(Clone, Copy, Debug, Default)]
pub struct Recovery<'a> {
    /// Recovery paths to add.
    pub add: &'a [Condition],
    /// Paths whose contents were read again: the recovery paths at and
    /// under them are settled (before `add` is added).
    pub rescanned: &'a [String],
}

/// What a save of the whole index leaves as the store holds it
/// ([`Store::save_index_keeping`]): the entries and recovery paths at or
/// under one of `roots` and not at or under one of `inside`, and the
/// checkpoint and names of each of `volumes`. What the index holds there is
/// not written either.
#[derive(Clone, Copy, Debug, Default)]
pub struct Kept<'a> {
    pub roots: &'a [String],
    /// Subtrees of `roots` that are saved as usual (another volume mounted
    /// in a folder of a kept one, say).
    pub inside: &'a [String],
    pub volumes: &'a [String],
}

/// [`Kept`] as identity-key ranges, for checking each row.
struct KeptKeys {
    roots: Vec<(String, String, String)>,
    inside: Vec<(String, String, String)>,
    volumes: Vec<String>,
}

impl KeptKeys {
    fn of(kept: &Kept<'_>) -> Self {
        let ranges = |paths: &[String]| {
            paths
                .iter()
                .map(|path| {
                    let key = path_identity_key(path);
                    let (lower, upper) = descendant_key_range(&key);
                    (key, lower, upper)
                })
                .collect()
        };
        Self {
            roots: ranges(kept.roots),
            inside: ranges(kept.inside),
            volumes: kept.volumes.to_vec(),
        }
    }

    fn is_empty(&self) -> bool {
        self.roots.is_empty() && self.volumes.is_empty()
    }

    /// Whether the row with the identity key `key` is kept as stored.
    fn holds(&self, key: &str) -> bool {
        let within = |ranges: &[(String, String, String)]| {
            ranges.iter().any(|(root, lower, upper)| {
                key == root || (key >= lower.as_str() && key < upper.as_str())
            })
        };
        within(&self.roots) && !within(&self.inside)
    }
}

/// What a volume exported by [`Store::export_volume`] holds besides its rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportedVolume {
    pub checkpoint: Checkpoint,
    /// The notes it was exported with, in key order.
    pub meta: Vec<(String, String)>,
}

/// What a batch of journal records changed on a volume, besides entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeChange {
    /// The position after the batch.
    pub checkpoint: Checkpoint,
    /// Each file whose names changed, with all the names it has now (none
    /// when the file is gone).
    pub files: Vec<(u64, Vec<FileName>)>,
}

/// SQLite-backed entry store. Schema upgrades are guarded by `user_version`.
///
/// Rows are keyed by [`path_identity_key`], the same identity the in-memory
/// index uses, so subtree deletes are indexed range scans. The store is a
/// startup cache rebuilt by the first full scan: databases from an older
/// schema are discarded rather than migrated.
pub struct Store {
    connection: Connection,
}

/// Why a store's database file itself cannot be used, as opposed to a
/// failure of the environment (a locked file, a full disk, an access
/// check) that may pass. The store is a cache, so a faulty file is set
/// aside and rebuilt; see [`store_fault`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreFault {
    /// SQLite reports the file as corrupt or as not a database, or a row
    /// holds a value of the wrong type.
    Corrupt,
    /// The file was written by a newer Compass (after a downgrade).
    NewerSchema { found: i32 },
}

#[derive(Debug)]
struct NewerSchema(i32);

impl std::fmt::Display for NewerSchema {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "database schema version {} is newer than supported version {SCHEMA_VERSION}",
            self.0
        )
    }
}

impl std::error::Error for NewerSchema {}

/// Whether `error`, returned by a [`Store`] operation, means that the
/// database file is unusable. `None` for every other failure.
pub fn store_fault(error: &anyhow::Error) -> Option<StoreFault> {
    use rusqlite::{Error, ErrorCode};
    for cause in error.chain() {
        if let Some(newer) = cause.downcast_ref::<NewerSchema>() {
            return Some(StoreFault::NewerSchema { found: newer.0 });
        }
        match cause.downcast_ref::<Error>() {
            Some(Error::SqliteFailure(failure, _))
                if matches!(
                    failure.code,
                    ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase
                ) =>
            {
                return Some(StoreFault::Corrupt);
            }
            Some(
                Error::InvalidColumnType(..)
                | Error::FromSqlConversionFailure(..)
                | Error::IntegralValueOutOfRange(..)
                | Error::Utf8Error(..),
            ) => return Some(StoreFault::Corrupt),
            _ => {}
        }
    }
    None
}

/// Rows read between two checks of a cancellable load.
const LOAD_CHECK_INTERVAL: usize = 4096;

/// The write-ahead log is truncated to this size once it is checkpointed.
const WAL_SIZE_LIMIT: i64 = 16 * 1024 * 1024;

impl Store {
    /// Open (creating if needed) the database at `path` in write-ahead-log
    /// mode: a commit appends to the log beside the database (`-wal`, with
    /// its `-shm` index) instead of first saving the pages it replaces to
    /// a rollback journal. With `synchronous = NORMAL` only checkpoints
    /// wait for the disk, so after a power failure the latest commits can
    /// be missing but the database stays consistent, which is all a cache
    /// that every start reconciles needs.
    pub fn open(path: impl AsRef<FsPath>) -> Result<Self> {
        let connection = Connection::open(path).context("opening Compass SQLite database")?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        // The reply names the mode actually in use; a file system without
        // shared memory keeps the rollback journal, which also works.
        let _mode: String =
            connection.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        connection.pragma_update(None, "journal_size_limit", WAL_SIZE_LIMIT)?;
        Self::from_connection(connection)
    }

    pub fn in_memory() -> Result<Self> {
        Self::from_connection(Connection::open_in_memory()?)
    }

    fn from_connection(connection: Connection) -> Result<Self> {
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        let version: i32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(NewerSchema(version).into());
        }
        if version < SCHEMA_VERSION {
            // Version 1 keyed rows by the raw path, so its rows cannot satisfy
            // the identity-key invariant; version 2 had no volume state. Version 3 had no
            // recovery state. Version 4 had no renames under way (issue #96). The cache
            // is rebuilt by the next scan.
            connection.execute_batch(
                "BEGIN IMMEDIATE;
                 DROP INDEX IF EXISTS entries_name_idx;
                 DROP TABLE IF EXISTS entries;
                 DROP TABLE IF EXISTS volumes;
                 DROP TABLE IF EXISTS names;
                 DROP TABLE IF EXISTS meta;
                 DROP TABLE IF EXISTS recovery;
                 DROP TABLE IF EXISTS renames;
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
                 CREATE TABLE volumes (
                    volume TEXT PRIMARY KEY NOT NULL,
                    root_id INTEGER NOT NULL,
                    journal_id INTEGER NOT NULL,
                    next_usn INTEGER NOT NULL
                 ) WITHOUT ROWID;
                 CREATE TABLE names (
                    volume TEXT NOT NULL,
                    id INTEGER NOT NULL,
                    position INTEGER NOT NULL,
                    parent INTEGER NOT NULL,
                    name TEXT NOT NULL,
                    is_unicode INTEGER NOT NULL,
                    PRIMARY KEY (volume, id, position)
                 ) WITHOUT ROWID;
                 CREATE TABLE meta (
                    key TEXT PRIMARY KEY NOT NULL,
                    value TEXT NOT NULL
                 ) WITHOUT ROWID;
                 CREATE TABLE recovery (
                    key TEXT PRIMARY KEY NOT NULL,
                    path TEXT NOT NULL,
                    severity TEXT NOT NULL,
                    code TEXT NOT NULL,
                    message TEXT NOT NULL
                 ) WITHOUT ROWID;
                 CREATE TABLE renames (
                    volume TEXT NOT NULL,
                    id INTEGER NOT NULL,
                    parent INTEGER NOT NULL,
                    name TEXT NOT NULL,
                    is_unicode INTEGER NOT NULL,
                    PRIMARY KEY (volume, id)
                 ) WITHOUT ROWID;
                 PRAGMA user_version = 5;
                 COMMIT;",
            )?;
        }
        Ok(Self { connection })
    }

    pub fn load_entries(&self) -> Result<Vec<Entry>> {
        let mut entries = Vec::new();
        self.for_each_entry(|entry| {
            entries.push(entry);
            true
        })?;
        Ok(entries)
    }

    /// Load the stored entries straight into a search index, without an
    /// intermediate list of every record.
    pub fn load_index(&self) -> Result<SearchIndex> {
        Ok(self
            .load_index_while(|| true)?
            .expect("an unconditional load is never cancelled"))
    }

    /// [`Store::load_index`] that asks `keep_going` every few thousand rows
    /// and returns `None` as soon as it answers no, so a long load does
    /// not hold up a shutdown.
    pub fn load_index_while(
        &self,
        mut keep_going: impl FnMut() -> bool,
    ) -> Result<Option<SearchIndex>> {
        let mut index = SearchIndex::default();
        // Sized from what the last full save counted, so that loading does
        // not grow the index piece by piece. Later changes make the counts
        // approximate, which costs nothing but a little growing or trimming.
        let hint = |key| -> usize {
            self.meta(key)
                .ok()
                .flatten()
                .and_then(|value| value.parse().ok())
                .unwrap_or(0)
        };
        index.reserve(hint(ENTRY_COUNT), hint(NAME_BYTES));
        let mut loaded = 0usize;
        let finished = self.for_each_entry(|entry| {
            index.insert(entry);
            loaded += 1;
            !loaded.is_multiple_of(LOAD_CHECK_INTERVAL) || keep_going()
        })?;
        if !finished {
            return Ok(None);
        }
        index.shrink_to_fit();
        Ok(Some(index))
    }

    /// [`Store::load_index_while`] for the entries at or under `roots`
    /// alone, those `admit` accepts. Nothing else is read into memory.
    pub fn load_index_under_while(
        &self,
        roots: &[String],
        mut admit: impl FnMut(&Entry) -> bool,
        mut keep_going: impl FnMut() -> bool,
    ) -> Result<Option<SearchIndex>> {
        let mut index = SearchIndex::default();
        let mut read = 0usize;
        let finished = self.for_each_entry_under(roots, |entry| {
            if admit(&entry) {
                index.insert(entry);
            }
            read += 1;
            !read.is_multiple_of(LOAD_CHECK_INTERVAL) || keep_going()
        })?;
        if !finished {
            return Ok(None);
        }
        index.shrink_to_fit();
        Ok(Some(index))
    }

    /// Hand every stored entry to `visit` until it returns false. Returns
    /// whether every entry was visited.
    fn for_each_entry(&self, mut visit: impl FnMut(Entry) -> bool) -> Result<bool> {
        let mut statement = self.connection.prepare(
            "SELECT path, name, size, created, modified, is_dir, attributes FROM entries ORDER BY key",
        )?;
        let rows = statement.query([])?;
        visit_entries(rows, &mut visit)
    }

    /// Hand every stored entry at or under each of `roots` to `visit` until
    /// it returns false. Returns whether every entry was visited.
    pub fn for_each_entry_under(
        &self,
        roots: &[String],
        mut visit: impl FnMut(Entry) -> bool,
    ) -> Result<bool> {
        let mut statement = self.connection.prepare(
            "SELECT path, name, size, created, modified, is_dir, attributes FROM entries
             WHERE key = ?1 OR (key >= ?2 AND key < ?3) ORDER BY key",
        )?;
        for root in roots {
            let key = path_identity_key(root);
            let (lower, upper) = descendant_key_range(&key);
            let rows = statement.query(params![key, lower, upper])?;
            if !visit_entries(rows, &mut visit)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Copy what is saved of the volume `volume` into a new database at
    /// `path`, which must not exist, for a volume that goes away but may come
    /// back: its entries and recovery paths at and under each of `roots`, its
    /// checkpoint and names, and the notes `meta`. The copy is a store of its
    /// own (the same schema), written in one transaction. This store is not
    /// changed. Fails when nothing is saved of the volume.
    pub fn export_volume(
        &mut self,
        volume: &str,
        roots: &[String],
        meta: &[(&str, &str)],
        path: &FsPath,
    ) -> Result<()> {
        ensure!(!path.exists(), "{} exists already", path.to_string_lossy());
        {
            // Created with the schema, then made to stand alone: no
            // write-ahead log beside it once it is closed.
            let created = Store::open(path)?;
            created
                .connection
                .pragma_update(None, "journal_mode", "DELETE")?;
        }
        self.attach(path)?;
        let copied = (|| -> Result<()> {
            let transaction = self.connection.transaction()?;
            let saved: i64 = transaction.query_row(
                "SELECT COUNT(*) FROM main.volumes WHERE volume = ?1",
                [volume],
                |row| row.get(0),
            )?;
            ensure!(saved == 1, "nothing is saved of the volume {volume}");
            for root in roots {
                let key = path_identity_key(root);
                let (lower, upper) = descendant_key_range(&key);
                for table in ["entries", "recovery"] {
                    transaction.execute(
                        &format!(
                            "INSERT OR IGNORE INTO exported.{table} SELECT * FROM main.{table}
                             WHERE key = ?1 OR (key >= ?2 AND key < ?3)"
                        ),
                        params![key, lower, upper],
                    )?;
                }
            }
            for table in ["volumes", "names", "renames"] {
                transaction.execute(
                    &format!(
                        "INSERT INTO exported.{table} SELECT * FROM main.{table} WHERE volume = ?1"
                    ),
                    [volume],
                )?;
            }
            for (key, value) in meta {
                transaction.execute(
                    "INSERT INTO exported.meta (key, value) VALUES (?1, ?2)",
                    params![key, value],
                )?;
            }
            transaction.commit()?;
            Ok(())
        })();
        let detached = self.detach();
        copied.and(detached)
    }

    /// Bring back a volume exported to `path` (`export_volume`), in one
    /// transaction: whatever this store holds at and under `roots` and of
    /// the volume's names first goes, so nothing of another volume stays
    /// beside it, then its entries, recovery paths, checkpoint and names
    /// are copied in, and the notes in `meta` are set (others are kept).
    /// Its own notes are not taken over; read them with `exported_volume`.
    pub fn import_volume(
        &mut self,
        path: &FsPath,
        roots: &[String],
        meta: &[(&str, &str)],
    ) -> Result<()> {
        self.import_volume_on(path, roots, meta, None)
    }

    /// [`Store::import_volume`] for a volume exported from one drive letter
    /// that is now on the drive letter `letter`: every path, path key and
    /// volume name it holds (entries, recovery paths, checkpoint and names,
    /// all of which start with its drive letter) is rewritten to start with
    /// `letter` as it is copied in, and what this store holds of the volume
    /// on `letter` goes first. Its file IDs and names are its own, wherever
    /// it is mounted.
    pub fn import_volume_as(
        &mut self,
        path: &FsPath,
        roots: &[String],
        meta: &[(&str, &str)],
        letter: char,
    ) -> Result<()> {
        ensure!(
            letter.is_ascii_alphabetic(),
            "{letter} is not a drive letter"
        );
        self.import_volume_on(path, roots, meta, Some(letter))
    }

    fn import_volume_on(
        &mut self,
        path: &FsPath,
        roots: &[String],
        meta: &[(&str, &str)],
        letter: Option<char>,
    ) -> Result<()> {
        let exported = Self::exported_volume(path)?;
        if letter.is_some() {
            ensure!(
                is_drive_letter_key(&exported.checkpoint.volume),
                "{} is not a drive letter's volume",
                exported.checkpoint.volume
            );
        }
        // The volume's name in this store, and the drive letter, lower case
        // for keys and names of volumes, upper case for paths, that each
        // row is rewritten to start with (`?1`, `?2`).
        let (volume, lower, upper) = match letter {
            Some(letter) => {
                let lower = letter.to_ascii_lowercase().to_string();
                (
                    format!("{lower}{}", &exported.checkpoint.volume[1..]),
                    lower,
                    letter.to_ascii_uppercase().to_string(),
                )
            }
            None => (
                exported.checkpoint.volume.clone(),
                String::new(),
                String::new(),
            ),
        };
        self.attach(path)?;
        let copied = (|| -> Result<()> {
            let transaction = self.connection.transaction()?;
            // SQLite stores what it is given: a row whose values are not of
            // the types this store writes would make it look corrupt when it
            // is read later, so such a file is refused before anything moves.
            let malformed: i64 = transaction.query_row(
                "SELECT
                   (SELECT COUNT(*) FROM exported.entries
                     WHERE typeof(key) != 'text' OR typeof(path) != 'text'
                        OR typeof(name) != 'text'
                        OR typeof(size) NOT IN ('integer', 'null')
                        OR typeof(created) NOT IN ('integer', 'null')
                        OR typeof(modified) NOT IN ('integer', 'null')
                        OR typeof(is_dir) != 'integer' OR typeof(attributes) != 'integer')
                 + (SELECT COUNT(*) FROM exported.names
                     WHERE typeof(id) != 'integer' OR typeof(position) != 'integer'
                        OR typeof(parent) != 'integer' OR typeof(name) != 'text'
                        OR typeof(is_unicode) != 'integer')
                 + (SELECT COUNT(*) FROM exported.volumes
                     WHERE typeof(root_id) != 'integer' OR typeof(journal_id) != 'integer'
                        OR typeof(next_usn) != 'integer')
                 + (SELECT COUNT(*) FROM exported.recovery
                     WHERE typeof(path) != 'text' OR typeof(severity) != 'text'
                        OR typeof(code) != 'text' OR typeof(message) != 'text')
                 + (SELECT COUNT(*) FROM exported.renames
                     WHERE typeof(id) != 'integer' OR typeof(parent) != 'integer'
                        OR typeof(name) != 'text' OR typeof(is_unicode) != 'integer')",
                [],
                |row| row.get(0),
            )?;
            ensure!(
                malformed == 0,
                "{} holds {malformed} rows of the wrong types",
                path.to_string_lossy()
            );
            for root in roots {
                delete_subtree_in(&transaction, root)?;
            }
            transaction.execute("DELETE FROM main.names WHERE volume = ?1", [&volume])?;
            transaction.execute("DELETE FROM main.renames WHERE volume = ?1", [&volume])?;
            if letter.is_none() {
                for table in ["entries", "recovery", "volumes", "names", "renames"] {
                    transaction.execute(
                        &format!(
                            "INSERT OR REPLACE INTO main.{table} SELECT * FROM exported.{table}"
                        ),
                        [],
                    )?;
                }
            } else {
                // Only a drive root's own name holds a colon, which no file
                // name may.
                for copy in [
                    "INSERT OR REPLACE INTO main.entries
                     SELECT ?1 || substr(key, 2), ?2 || substr(path, 2),
                            CASE WHEN substr(name, 2, 1) = ':' THEN ?2 || substr(name, 2)
                                 ELSE name END,
                            size, created, modified, is_dir, attributes
                     FROM exported.entries",
                    "INSERT OR REPLACE INTO main.recovery
                     SELECT ?1 || substr(key, 2), ?2 || substr(path, 2), severity, code, message
                     FROM exported.recovery",
                ] {
                    transaction.execute(copy, params![lower, upper])?;
                }
                for copy in [
                    "INSERT OR REPLACE INTO main.volumes
                     SELECT ?1 || substr(volume, 2), root_id, journal_id, next_usn
                     FROM exported.volumes",
                    "INSERT OR REPLACE INTO main.names
                     SELECT ?1 || substr(volume, 2), id, position, parent, name, is_unicode
                     FROM exported.names",
                    "INSERT OR REPLACE INTO main.renames
                     SELECT ?1 || substr(volume, 2), id, parent, name, is_unicode
                     FROM exported.renames",
                ] {
                    transaction.execute(copy, [&lower])?;
                }
            }
            write_meta(&transaction, meta)?;
            transaction.commit()?;
            Ok(())
        })();
        let detached = self.detach();
        copied.and(detached)
    }

    /// What a volume exported to `path` holds: its checkpoint and notes,
    /// read without changing the file. Fails for a file that is not such an
    /// export of this schema.
    pub fn exported_volume(path: &FsPath) -> Result<ExportedVolume> {
        let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("open {}", path.to_string_lossy()))?;
        let version: i32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        ensure!(
            version == SCHEMA_VERSION,
            "{} has schema version {version}, not {SCHEMA_VERSION}",
            path.to_string_lossy()
        );
        let checkpoint = read_checkpoints(&connection)?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("{} holds no volume", path.to_string_lossy()))?;
        let mut statement = connection.prepare("SELECT key, value FROM meta ORDER BY key")?;
        let meta = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ExportedVolume { checkpoint, meta })
    }

    /// Set the note `key` of a volume exported to `path` to `value`.
    pub fn note_exported(path: &FsPath, key: &str, value: &str) -> Result<()> {
        let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .with_context(|| format!("open {}", path.to_string_lossy()))?;
        connection.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    fn attach(&self, path: &FsPath) -> Result<()> {
        self.connection.execute(
            "ATTACH DATABASE ?1 AS exported",
            [path.to_string_lossy().as_ref()],
        )?;
        Ok(())
    }

    fn detach(&self) -> Result<()> {
        self.connection.execute("DETACH DATABASE exported", [])?;
        Ok(())
    }

    /// Atomically replace all indexed entries. Accepts any sequence of
    /// entries or references, such as `SearchIndex::active_entries`, so a
    /// caller need not copy the index first. Saved volume state and notes
    /// described the entries replaced, so they are cleared.
    pub fn save_entries<E: Borrow<Entry>>(
        &mut self,
        entries: impl IntoIterator<Item = E>,
    ) -> Result<()> {
        self.save_snapshot(entries, &[], &[])
    }

    /// Atomically replace everything the store holds: the entries, each
    /// volume's checkpoint and file names, and the notes in `meta`.
    pub fn save_snapshot<E: Borrow<Entry>>(
        &mut self,
        entries: impl IntoIterator<Item = E>,
        volumes: &[VolumeImage<'_>],
        meta: &[(&str, &str)],
    ) -> Result<()> {
        let transaction = self.connection.transaction()?;
        transaction.execute_batch(
            "DELETE FROM entries; DELETE FROM volumes; DELETE FROM names; DELETE FROM meta;
             DELETE FROM recovery; DELETE FROM renames;",
        )?;
        let (count, name_bytes) = insert_entries(&transaction, entries)?;
        write_meta(
            &transaction,
            &[
                (ENTRY_COUNT, &count.to_string()),
                (NAME_BYTES, &name_bytes.to_string()),
            ],
        )?;
        for volume in volumes {
            write_checkpoint(&transaction, &volume.checkpoint)?;
            let mut statement = transaction.prepare_cached(INSERT_NAME)?;
            let mut failure = None;
            // A file's names arrive together, so each gets the next position.
            let (mut current, mut position) = (None, 0i64);
            (volume.names)(&mut |id, parent, name, unicode| {
                if failure.is_some() {
                    return;
                }
                position = if current == Some(id) { position + 1 } else { 0 };
                current = Some(id);
                failure = statement
                    .execute(params![
                        volume.checkpoint.volume,
                        id as i64,
                        position,
                        parent as i64,
                        name,
                        unicode
                    ])
                    .err();
            });
            if let Some(error) = failure {
                return Err(error.into());
            }
        }
        write_meta(&transaction, meta)?;
        transaction.commit()?;
        Ok(())
    }

    /// Make the store hold exactly `index`, `volumes` and `meta`, in one
    /// transaction, writing only the rows that differ from what it holds.
    ///
    /// A full scan usually finds almost what the store already has, so
    /// rewriting every row (hundreds of thousands, through the write-ahead
    /// log) costs far more than comparing and writing the few that changed.
    /// Each volume's `names` must hand over files in increasing ID order (see
    /// [`VolumeImage::names`]); otherwise this fails and the store is left
    /// as it was.
    pub fn save_index(
        &mut self,
        index: &SearchIndex,
        volumes: &[VolumeImage<'_>],
        meta: &[(&str, &str)],
    ) -> Result<()> {
        self.save_index_limited(index, volumes, meta, &[], &Kept::default(), MAX_DOOMED_KEYS)
    }

    /// [`Store::save_index`] that also makes `recovery` the saved recovery
    /// state: the paths the index could not cover, each a condition with
    /// its path (see [`Store::recovery`]).
    pub fn save_index_with_recovery(
        &mut self,
        index: &SearchIndex,
        volumes: &[VolumeImage<'_>],
        meta: &[(&str, &str)],
        recovery: &[Condition],
    ) -> Result<()> {
        self.save_index_limited(
            index,
            volumes,
            meta,
            recovery,
            &Kept::default(),
            MAX_DOOMED_KEYS,
        )
    }

    /// [`Store::save_index_with_recovery`] that leaves `kept` as the store
    /// holds it: the saved state of volumes whose fate is not known yet,
    /// which the index does not hold. A volume of `volumes` that is kept is
    /// not written.
    pub fn save_index_keeping(
        &mut self,
        index: &SearchIndex,
        volumes: &[VolumeImage<'_>],
        meta: &[(&str, &str)],
        recovery: &[Condition],
        kept: &Kept<'_>,
    ) -> Result<()> {
        self.save_index_limited(index, volumes, meta, recovery, kept, MAX_DOOMED_KEYS)
    }

    fn save_index_limited(
        &mut self,
        index: &SearchIndex,
        volumes: &[VolumeImage<'_>],
        meta: &[(&str, &str)],
        recovery: &[Condition],
        kept: &Kept<'_>,
        doomed_limit: usize,
    ) -> Result<()> {
        let kept = KeptKeys::of(kept);
        let transaction = self.connection.transaction()?;
        sync_entries(&transaction, index, &kept, doomed_limit)?;
        sync_volumes(&transaction, volumes, &kept)?;
        if kept.is_empty() {
            transaction.execute("DELETE FROM recovery", [])?;
            insert_recovery(&transaction, recovery)?;
        } else {
            let stored: Vec<String> = {
                let mut statement = transaction.prepare("SELECT key FROM recovery")?;
                let rows = statement.query_map([], |row| row.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            let mut delete = transaction.prepare_cached("DELETE FROM recovery WHERE key = ?1")?;
            for key in stored.iter().filter(|key| !kept.holds(key)) {
                delete.execute([key])?;
            }
            let recovery: Vec<Condition> = recovery
                .iter()
                .filter(|condition| {
                    !condition
                        .path
                        .as_deref()
                        .is_some_and(|path| kept.holds(&path_identity_key(path)))
                })
                .cloned()
                .collect();
            insert_recovery(&transaction, &recovery)?;
        }
        let mut wanted: Vec<(&str, String)> = vec![
            (ENTRY_COUNT, index.len().to_string()),
            (NAME_BYTES, index.name_bytes().to_string()),
        ];
        wanted.extend(meta.iter().map(|&(key, value)| (key, value.to_owned())));
        sync_meta(&transaction, &wanted)?;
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
        self.apply_checkpointed(upserts, removed_paths, &[], &[])
    }

    /// [`Store::apply_changes`] for a batch of journal records: in the same
    /// transaction, the names of the files the batch touched are replaced,
    /// each volume's checkpoint moves past the batch, and the notes in
    /// `meta` are set (others are kept).
    pub fn apply_checkpointed(
        &mut self,
        upserts: &[Entry],
        removed_paths: &[String],
        volumes: &[VolumeChange],
        meta: &[(&str, &str)],
    ) -> Result<()> {
        self.apply_checkpointed_with_recovery(
            upserts,
            removed_paths,
            volumes,
            meta,
            &Recovery::default(),
        )
    }

    /// [`Store::apply_checkpointed`] that keeps the recovery state in step,
    /// as the live index keeps its path conditions: a removed path or a
    /// rescanned one drops the recovery paths at and under it, an upserted
    /// file its own (a directory's entry is its own metadata, not what is in
    /// it), and then `recovery.add` is added (replacing any for the same
    /// path).
    pub fn apply_checkpointed_with_recovery(
        &mut self,
        upserts: &[Entry],
        removed_paths: &[String],
        volumes: &[VolumeChange],
        meta: &[(&str, &str)],
        recovery: &Recovery<'_>,
    ) -> Result<()> {
        let transaction = self.connection.transaction()?;
        for path in removed_paths {
            delete_subtree_in(&transaction, path)?;
        }
        for path in recovery.rescanned {
            delete_recovery_subtree(&transaction, &path_identity_key(path))?;
        }
        insert_entries(&transaction, upserts)?;
        {
            let mut forget = transaction.prepare_cached("DELETE FROM recovery WHERE key = ?1")?;
            for entry in upserts.iter().filter(|entry| !entry.is_dir) {
                forget.execute([path_identity_key(&entry.path)])?;
            }
        }
        insert_recovery(&transaction, recovery.add)?;
        for volume in volumes {
            let key = &volume.checkpoint.volume;
            write_checkpoint(&transaction, &volume.checkpoint)?;
            let mut forget =
                transaction.prepare_cached("DELETE FROM names WHERE volume = ?1 AND id = ?2")?;
            let mut insert = transaction.prepare_cached(INSERT_NAME)?;
            for (id, names) in &volume.files {
                forget.execute(params![key, *id as i64])?;
                for (position, name) in names.iter().enumerate() {
                    insert.execute(params![
                        key,
                        *id as i64,
                        position as i64,
                        name.parent as i64,
                        name.name,
                        name.unicode
                    ])?;
                }
            }
        }
        write_meta(&transaction, meta)?;
        transaction.commit()?;
        Ok(())
    }

    /// Forget a volume that is no longer indexed, in one transaction: the
    /// entries and recovery paths at and under each of `roots`, the
    /// volume's checkpoint and names (if it has any), and set the notes in
    /// `meta` (others are kept).
    pub fn forget_volume(
        &mut self,
        volume: &str,
        roots: &[String],
        meta: &[(&str, &str)],
    ) -> Result<()> {
        let transaction = self.connection.transaction()?;
        for root in roots {
            delete_subtree_in(&transaction, root)?;
        }
        transaction.execute("DELETE FROM volumes WHERE volume = ?1", [volume])?;
        transaction.execute("DELETE FROM names WHERE volume = ?1", [volume])?;
        transaction.execute("DELETE FROM renames WHERE volume = ?1", [volume])?;
        write_meta(&transaction, meta)?;
        transaction.commit()?;
        Ok(())
    }

    /// The saved checkpoint of every volume.
    pub fn checkpoints(&self) -> Result<Vec<Checkpoint>> {
        read_checkpoints(&self.connection)
    }

    /// Hand every saved name of every file on `volume` to `visit`, with the
    /// file's ID: a file's names one after another, in the order they were
    /// saved. Stops when `visit` returns false; returns whether it ran to
    /// the end.
    pub fn for_each_name(
        &self,
        volume: &str,
        mut visit: impl FnMut(u64, FileName) -> bool,
    ) -> Result<bool> {
        let mut statement = self.connection.prepare(
            "SELECT id, parent, name, is_unicode FROM names WHERE volume = ?1
             ORDER BY id, position",
        )?;
        let mut rows = statement.query([volume])?;
        while let Some(row) = rows.next()? {
            let name = FileName {
                parent: row.get::<_, i64>(1)? as u64,
                name: row.get(2)?,
                unicode: row.get(3)?,
            };
            if !visit(row.get::<_, i64>(0)? as u64, name) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The saved recovery state: the paths a saved index could not cover
    /// (a folder the service may not read, say), each as the condition
    /// that says so, in path order. A start that resumes from the index
    /// restores them, so the index stays as incomplete as it was and the
    /// paths are retried.
    pub fn recovery(&self) -> Result<Vec<Condition>> {
        let mut statement = self
            .connection
            .prepare("SELECT path, severity, code, message FROM recovery ORDER BY key")?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        let mut conditions = Vec::new();
        for row in rows {
            let (path, severity, code, message) = row?;
            conditions.push(
                Condition::new(Severity::from_name(&severity), &code, message).with_path(path),
            );
        }
        Ok(conditions)
    }

    /// Set one note, keeping the others.
    pub fn set_meta(&mut self, key: &str, value: &str) -> Result<()> {
        let transaction = self.connection.transaction()?;
        write_meta(&transaction, &[(key, value)])?;
        transaction.commit()?;
        Ok(())
    }

    /// A note saved with the index, such as whether it can be resumed.
    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        use rusqlite::OptionalExtension;
        Ok(self
            .connection
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?)
    }

    pub fn delete_subtree(&mut self, path: &str) -> Result<()> {
        let transaction = self.connection.transaction()?;
        delete_subtree_in(&transaction, path)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn clear(&mut self) -> Result<()> {
        self.save_entries(std::iter::empty::<Entry>())
    }

    pub fn schema_version(&self) -> Result<i32> {
        Ok(self
            .connection
            .pragma_query_value(None, "user_version", |row| row.get(0))?)
    }
}

const INSERT_NAME: &str = "INSERT INTO names (volume, id, position, parent, name, is_unicode)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6)";

fn write_checkpoint(transaction: &Transaction<'_>, checkpoint: &Checkpoint) -> Result<()> {
    transaction
        .prepare_cached(
            "INSERT INTO volumes (volume, root_id, journal_id, next_usn)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(volume) DO UPDATE SET
               root_id=excluded.root_id, journal_id=excluded.journal_id,
               next_usn=excluded.next_usn",
        )?
        .execute(params![
            checkpoint.volume,
            checkpoint.root_id as i64,
            checkpoint.journal_id as i64,
            checkpoint.next_usn
        ])?;
    transaction
        .prepare_cached("DELETE FROM renames WHERE volume = ?1")?
        .execute([&checkpoint.volume])?;
    let mut insert = transaction.prepare_cached(
        "INSERT INTO renames (volume, id, parent, name, is_unicode) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for (id, from) in &checkpoint.renames {
        insert.execute(params![
            checkpoint.volume,
            *id as i64,
            from.parent as i64,
            from.name,
            from.unicode
        ])?;
    }
    Ok(())
}

/// Every checkpoint `connection` holds, in order of volume, each with its
/// renames under way.
fn read_checkpoints(connection: &Connection) -> Result<Vec<Checkpoint>> {
    let mut statement = connection
        .prepare("SELECT volume, root_id, journal_id, next_usn FROM volumes ORDER BY volume")?;
    let rows = statement.query_map([], |row| {
        Ok(Checkpoint {
            volume: row.get(0)?,
            root_id: row.get::<_, i64>(1)? as u64,
            journal_id: row.get::<_, i64>(2)? as u64,
            next_usn: row.get(3)?,
            renames: Vec::new(),
        })
    })?;
    let mut checkpoints: Vec<Checkpoint> = rows.collect::<rusqlite::Result<_>>()?;
    let mut statement = connection
        .prepare("SELECT volume, id, parent, name, is_unicode FROM renames ORDER BY volume, id")?;
    let renames = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)? as u64,
            FileName {
                parent: row.get::<_, i64>(2)? as u64,
                name: row.get(3)?,
                unicode: row.get(4)?,
            },
        ))
    })?;
    for rename in renames {
        let (volume, id, from) = rename?;
        if let Some(checkpoint) = checkpoints
            .iter_mut()
            .find(|checkpoint| checkpoint.volume == volume)
        {
            checkpoint.renames.push((id, from));
        }
    }
    // SQLite orders the IDs as signed integers.
    for checkpoint in &mut checkpoints {
        checkpoint.renames.sort_by_key(|(id, _)| *id);
    }
    Ok(checkpoints)
}

fn write_meta(transaction: &Transaction<'_>, meta: &[(&str, &str)]) -> Result<()> {
    let mut statement = transaction.prepare_cached(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
    )?;
    for (key, value) in meta {
        statement.execute(params![key, value])?;
    }
    Ok(())
}

/// More stale keys than this and [`Store::save_index`] stops comparing and
/// rewrites the table, so that the list of keys to delete stays bounded.
const MAX_DOOMED_KEYS: usize = 100_000;

/// Bring the `entries` table to the records of `index`, writing only rows
/// that differ, and leaving the rows `kept` holds as they are.
fn sync_entries(
    transaction: &Transaction<'_>,
    index: &SearchIndex,
    kept: &KeptKeys,
    doomed_limit: usize,
) -> Result<()> {
    let mut seen = vec![false; index.slot_count()];
    let mut doomed: Vec<String> = Vec::new();
    let mut rewrite: Vec<u32> = Vec::new();
    let mut overflow = false;
    {
        // Read-only while the statement is open: all writes come after.
        let mut statement = transaction.prepare(
            "SELECT key, path, name, size, created, modified, is_dir, attributes
             FROM entries ORDER BY key",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let key: String = row.get(0)?;
            if kept.holds(&key) {
                continue;
            }
            let path: String = row.get(1)?;
            let current = index.slot_of(&path).and_then(|slot| {
                let entry = index.entry_at(slot)?;
                Some((slot, entry))
            });
            let Some((slot, current)) = current else {
                doomed.push(key);
                if doomed.len() > doomed_limit {
                    overflow = true;
                    break;
                }
                continue;
            };
            seen[slot as usize] = true;
            let stored = Entry {
                path,
                name: row.get(2)?,
                size: row.get::<_, Option<i64>>(3)?.map(|value| value as u64),
                created: row.get(4)?,
                modified: row.get(5)?,
                is_dir: row.get::<_, i64>(6)? != 0,
                attributes: row.get::<_, i64>(7)? as u32,
            };
            let key_differs = key != path_identity_key(&current.path);
            if key_differs || stored != current {
                if key_differs {
                    doomed.push(key);
                    if doomed.len() > doomed_limit {
                        overflow = true;
                        break;
                    }
                }
                rewrite.push(slot);
            }
        }
    }
    // What the index holds where the store's rows are kept is not written.
    let live = |slot: u32| {
        index
            .entry_at(slot)
            .filter(|entry| kept.roots.is_empty() || !kept.holds(&path_identity_key(&entry.path)))
    };
    if overflow {
        if kept.roots.is_empty() {
            transaction.execute("DELETE FROM entries", [])?;
        } else {
            delete_entries_but_kept(transaction, kept)?;
        }
        insert_entries(transaction, (0..seen.len() as u32).filter_map(live))?;
        return Ok(());
    }
    {
        let mut delete = transaction.prepare_cached("DELETE FROM entries WHERE key = ?1")?;
        for key in &doomed {
            delete.execute([key])?;
        }
    }
    // A slot found stale is written again even if a duplicate row marked it
    // seen; the rest of the unseen slots are the new records.
    for &slot in &rewrite {
        seen[slot as usize] = false;
    }
    let missing = (0..seen.len() as u32).filter(|&slot| !seen[slot as usize]);
    insert_entries(transaction, missing.filter_map(live))?;
    Ok(())
}

/// Delete every entry but those `kept` holds.
fn delete_entries_but_kept(transaction: &Transaction<'_>, kept: &KeptKeys) -> Result<()> {
    let held = vec!["(key = ? OR (key >= ? AND key < ?))"; kept.roots.len()].join(" OR ");
    let values = kept
        .roots
        .iter()
        .flat_map(|(root, lower, upper)| [root, lower, upper]);
    transaction.execute(
        &format!("DELETE FROM entries WHERE NOT ({held})"),
        rusqlite::params_from_iter(values),
    )?;
    let mut exact = transaction.prepare_cached("DELETE FROM entries WHERE key = ?1")?;
    let mut range =
        transaction.prepare_cached("DELETE FROM entries WHERE key >= ?1 AND key < ?2")?;
    for (root, lower, upper) in &kept.inside {
        exact.execute([root])?;
        range.execute([lower, upper])?;
    }
    Ok(())
}

/// Bring `volumes` and `names` to the given volumes, writing only the files
/// whose names differ, and leaving those of the volumes `kept` holds as they
/// are.
fn sync_volumes(
    transaction: &Transaction<'_>,
    volumes: &[VolumeImage<'_>],
    kept: &KeptKeys,
) -> Result<()> {
    let wanted = |volume: &str| {
        kept.volumes.iter().any(|kept| kept == volume)
            || volumes
                .iter()
                .any(|image| image.checkpoint.volume == volume)
    };
    let stored: Vec<String> = {
        let mut statement = transaction.prepare("SELECT volume FROM volumes")?;
        let rows = statement.query_map([], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for volume in stored {
        if !wanted(&volume) {
            transaction.execute("DELETE FROM volumes WHERE volume = ?1", [&volume])?;
        }
    }
    // Names of volumes that are gone, including any left without a checkpoint.
    let named: Vec<String> = {
        let mut statement = transaction.prepare("SELECT DISTINCT volume FROM names")?;
        let rows = statement.query_map([], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for volume in named {
        if !wanted(&volume) {
            transaction.execute("DELETE FROM names WHERE volume = ?1", [&volume])?;
        }
    }
    let volumes = volumes
        .iter()
        .filter(|image| !kept.volumes.contains(&image.checkpoint.volume));
    for volume in volumes {
        write_checkpoint(transaction, &volume.checkpoint)?;
        sync_names(transaction, volume)?;
    }
    // Renames under way of volumes that are gone: every volume kept or
    // written has its checkpoint by now.
    transaction.execute(
        "DELETE FROM renames WHERE volume NOT IN (SELECT volume FROM volumes)",
        [],
    )?;
    Ok(())
}

fn out_of_order(previous: i64, id: i64) -> anyhow::Error {
    anyhow!(
        "file names are not in increasing ID order (file {id} follows file {previous}); \
         the names of a volume must be handed over in increasing order of signed 64-bit ID"
    )
}

fn sync_names(transaction: &Transaction<'_>, volume: &VolumeImage<'_>) -> Result<()> {
    let key = &volume.checkpoint.volume;
    let any_stored: bool = transaction.query_row(
        "SELECT EXISTS (SELECT 1 FROM names WHERE volume = ?1)",
        [key],
        |row| row.get(0),
    )?;
    if !any_stored {
        let mut statement = transaction.prepare_cached(INSERT_NAME)?;
        let mut failure: Option<anyhow::Error> = None;
        let (mut current, mut position) = (None::<i64>, 0i64);
        (volume.names)(&mut |id, parent, name, unicode| {
            if failure.is_some() {
                return;
            }
            let id = id as i64;
            position = match current {
                Some(previous) if previous == id => position + 1,
                Some(previous) if previous > id => {
                    failure = Some(out_of_order(previous, id));
                    return;
                }
                _ => 0,
            };
            current = Some(id);
            if let Err(error) =
                statement.execute(params![key, id, position, parent as i64, name, unicode])
            {
                failure = Some(error.into());
            }
        });
        return failure.map_or(Ok(()), Err);
    }

    let mut replace: Vec<(i64, Vec<FileName>)> = Vec::new();
    let mut remove: Vec<i64> = Vec::new();
    {
        let mut statement = transaction.prepare(
            "SELECT id, position, parent, name, is_unicode FROM names WHERE volume = ?1
             ORDER BY id, position",
        )?;
        let mut merge = NameMerge {
            stored: StoredFiles {
                rows: statement.query([key])?,
                head: None,
                started: false,
            },
            stored_file: None,
            current: None,
            replace: &mut replace,
            remove: &mut remove,
        };
        let mut failure: Option<anyhow::Error> = None;
        (volume.names)(&mut |id, parent, name, unicode| {
            if failure.is_none() {
                if let Err(error) = merge.push(id as i64, parent, name, unicode) {
                    failure = Some(error);
                }
            }
        });
        if let Some(error) = failure {
            return Err(error);
        }
        merge.finish()?;
    }
    let mut forget =
        transaction.prepare_cached("DELETE FROM names WHERE volume = ?1 AND id = ?2")?;
    for id in &remove {
        forget.execute(params![key, id])?;
    }
    let mut insert = transaction.prepare_cached(INSERT_NAME)?;
    for (id, names) in &replace {
        forget.execute(params![key, id])?;
        for (position, name) in names.iter().enumerate() {
            insert.execute(params![
                key,
                id,
                position as i64,
                name.parent as i64,
                name.name,
                name.unicode
            ])?;
        }
    }
    Ok(())
}

/// The stored names of a volume, a file at a time.
struct StoredFiles<'a> {
    rows: rusqlite::Rows<'a>,
    /// The first name of the next file, read ahead.
    head: Option<(i64, FileName)>,
    started: bool,
}

impl StoredFiles<'_> {
    fn read_row(&mut self) -> Result<Option<(i64, FileName)>> {
        Ok(match self.rows.next()? {
            Some(row) => Some((
                row.get(0)?,
                FileName {
                    parent: row.get::<_, i64>(2)? as u64,
                    name: row.get(3)?,
                    unicode: row.get(4)?,
                },
            )),
            None => None,
        })
    }

    fn next_file(&mut self) -> Result<Option<(i64, Vec<FileName>)>> {
        if !self.started {
            self.started = true;
            self.head = self.read_row()?;
        }
        let Some((id, first)) = self.head.take() else {
            return Ok(None);
        };
        let mut names = vec![first];
        loop {
            match self.read_row()? {
                Some((next, name)) if next == id => names.push(name),
                other => {
                    self.head = other;
                    break;
                }
            }
        }
        Ok(Some((id, names)))
    }
}

/// A merge join of the given names with the stored ones, both in ID order.
struct NameMerge<'a, 'b> {
    stored: StoredFiles<'a>,
    /// The stored file not yet matched, read ahead.
    stored_file: Option<(i64, Vec<FileName>)>,
    /// The given file being collected.
    current: Option<(i64, Vec<FileName>)>,
    replace: &'b mut Vec<(i64, Vec<FileName>)>,
    remove: &'b mut Vec<i64>,
}

impl NameMerge<'_, '_> {
    fn push(&mut self, id: i64, parent: u64, name: &str, unicode: bool) -> Result<()> {
        let file_name = FileName {
            parent,
            name: name.to_owned(),
            unicode,
        };
        match &mut self.current {
            Some((current, names)) if *current == id => names.push(file_name),
            Some((current, _)) if *current > id => return Err(out_of_order(*current, id)),
            _ => {
                self.complete()?;
                self.current = Some((id, vec![file_name]));
            }
        }
        Ok(())
    }

    /// Settle the collected file against the stored ones.
    fn complete(&mut self) -> Result<()> {
        let Some((id, names)) = self.current.take() else {
            return Ok(());
        };
        if self.stored_file.is_none() {
            self.stored_file = self.stored.next_file()?;
        }
        // Stored files below this ID are not given any more.
        while let Some((stored_id, _)) = &self.stored_file {
            if *stored_id >= id {
                break;
            }
            self.remove.push(*stored_id);
            self.stored_file = self.stored.next_file()?;
        }
        match self.stored_file.take() {
            Some((stored_id, stored_names)) if stored_id == id => {
                if stored_names != names {
                    self.replace.push((id, names));
                }
            }
            other => {
                self.stored_file = other;
                self.replace.push((id, names));
            }
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<()> {
        self.complete()?;
        if self.stored_file.is_none() {
            self.stored_file = self.stored.next_file()?;
        }
        while let Some((stored_id, _)) = self.stored_file.take() {
            self.remove.push(stored_id);
            self.stored_file = self.stored.next_file()?;
        }
        Ok(())
    }
}

/// Bring the notes to exactly `wanted`, writing only what differs.
fn sync_meta(transaction: &Transaction<'_>, wanted: &[(&str, String)]) -> Result<()> {
    let mut stored: std::collections::HashMap<String, String> = {
        let mut statement = transaction.prepare("SELECT key, value FROM meta")?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    // A key given twice means its last value, as writing them in turn would.
    let mut wanted_map: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
    for (key, value) in wanted {
        wanted_map.insert(key, value);
    }
    for key in stored
        .keys()
        .filter(|key| !wanted_map.contains_key(key.as_str()))
    {
        transaction.execute("DELETE FROM meta WHERE key = ?1", [key])?;
    }
    stored.retain(|key, _| wanted_map.contains_key(key.as_str()));
    let changed: Vec<(&str, &str)> = wanted_map
        .into_iter()
        .filter(|(key, value)| stored.get(*key).map(String::as_str) != Some(*value))
        .collect();
    write_meta(transaction, &changed)
}

/// Notes the store keeps for itself: how much the last full save held.
const ENTRY_COUNT: &str = "store.entries";
const NAME_BYTES: &str = "store.name_bytes";

/// Insert or replace `entries`; returns how many there were and the total
/// length of their names.
/// Hand the entries of `rows` (path, name, size, created, modified, is_dir,
/// attributes) to `visit` until it returns false; returns whether all were.
fn visit_entries(mut rows: Rows<'_>, visit: &mut impl FnMut(Entry) -> bool) -> Result<bool> {
    while let Some(row) = rows.next()? {
        let wanted = visit(Entry {
            path: row.get(0)?,
            name: row.get(1)?,
            size: row.get::<_, Option<i64>>(2)?.map(|value| value as u64),
            created: row.get(3)?,
            modified: row.get(4)?,
            is_dir: row.get::<_, i64>(5)? != 0,
            attributes: row.get::<_, i64>(6)? as u32,
        });
        if !wanted {
            return Ok(false);
        }
    }
    Ok(true)
}

fn insert_entries<E: Borrow<Entry>>(
    transaction: &Transaction<'_>,
    entries: impl IntoIterator<Item = E>,
) -> Result<(usize, usize)> {
    let (mut count, mut name_bytes) = (0usize, 0usize);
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
        count += 1;
        name_bytes += entry.name.len();
    }
    Ok((count, name_bytes))
}

/// Whether `volume` names a volume by its drive letter (`e:`), which every
/// path saved of it starts with.
fn is_drive_letter_key(volume: &str) -> bool {
    let bytes = volume.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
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
    // A recovery path goes with the path it is about.
    delete_recovery_subtree(transaction, &key)
}

/// Delete the recovery paths at and under `key`.
fn delete_recovery_subtree(transaction: &Transaction<'_>, key: &str) -> Result<()> {
    let (lower, upper) = descendant_key_range(key);
    transaction
        .prepare_cached("DELETE FROM recovery WHERE key = ?1 OR (key >= ?2 AND key < ?3)")?
        .execute([key, &lower, &upper])?;
    Ok(())
}

/// Insert or replace recovery paths (conditions without a path are not
/// recovery state and are skipped).
fn insert_recovery(transaction: &Transaction<'_>, recovery: &[Condition]) -> Result<()> {
    let mut statement = transaction.prepare_cached(
        "INSERT INTO recovery (key, path, severity, code, message) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(key) DO UPDATE SET path=excluded.path, severity=excluded.severity,
           code=excluded.code, message=excluded.message",
    )?;
    for condition in recovery {
        let Some(path) = &condition.path else {
            continue;
        };
        statement.execute(params![
            path_identity_key(path),
            path,
            condition.severity.name(),
            condition.code,
            condition.message
        ])?;
    }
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
            matcher::FuzzyMatcher::new("猫猫猫", 1, true).distance(&too_short.name),
            None
        );
    }

    fn named(names: &[&str]) -> SearchIndex {
        names
            .iter()
            .enumerate()
            // Its own directory each: names differing only in case would
            // otherwise be one record.
            .map(|(number, name)| {
                entry(
                    &format!("C:\\files\\{number}\\{name}"),
                    name,
                    Some(1),
                    false,
                    0,
                )
            })
            .collect()
    }

    fn found(index: &SearchIndex, request: &SearchRequest) -> Vec<String> {
        index
            .search(request)
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect()
    }

    /// What a search finds when every record is checked by the matcher
    /// alone, with no trigram candidates.
    fn found_by_matcher_alone(index: &SearchIndex, request: &SearchRequest) -> Vec<String> {
        let (matcher, _) = matcher::NameMatcher::compile(request).unwrap();
        let extensions = normalize_extensions(&request.extensions, request.case_sensitive);
        let mut scratch = String::new();
        index
            .active_entries()
            .filter(|entry| {
                extensions.is_empty()
                    || extensions
                        .iter()
                        .any(|allowed| fold_eq(allowed, matcher::extension_of(&entry.name)))
            })
            .filter(|entry| matcher.distance(&entry.name, &mut scratch).is_some())
            .map(|entry| entry.name)
            .collect()
    }

    #[test]
    fn wildcard_and_extension_candidates_lose_no_match() {
        let mut names: Vec<String> = Vec::new();
        for stem in [
            "report",
            "Report-2024",
            "annual report",
            "rep",
            "re",
            "kernel32",
            "KERNEL32",
            "api-ms-win-core-file",
            "api-ms-win-crt-heap",
            "x",
            "notes.final",
            ".hidden",
            "\u{c5}ngstr\u{f6}m",
            "\u{39f}\u{394}\u{39f}\u{3a3}",
            "\u{3bf}\u{3b4}\u{3bf}\u{3c2}",
        ] {
            for extension in ["dll", "DLL", "pdf", "docx", "c", "rs", "tar.gz", ""] {
                names.push(if extension.is_empty() {
                    stem.to_owned()
                } else {
                    format!("{stem}.{extension}")
                });
            }
        }
        // Enough records that trigram intersection does not stop early.
        for filler in 0..200 {
            names.push(format!("filler-{filler:03}.dll"));
            names.push(format!("filler-{filler:03}.report.pdf"));
        }
        let index = named(&names.iter().map(String::as_str).collect::<Vec<_>>());
        let globs = [
            "*.dll",
            "*.DLL",
            "*.pdf",
            "report*",
            "*report*",
            "*REPORT*.{pdf,docx}",
            "api-ms-*core*.dll",
            "*.{c,rs}",
            "*.tar.gz",
            "re?ort.*",
            "[rR]eport*.pdf",
            "kernel32.d[il]l",
            "*",
            "*.*",
            "filler-0?[0-5].dll",
            "{report,kernel32}.{dll,pdf}",
            "*\u{3bf}\u{3b4}\u{3bf}\u{3c3}*",
            "*\u{39f}\u{394}\u{39f}\u{3a3}.dll",
            "\u{e5}ngs*",
        ];
        for case_sensitive in [false, true] {
            for glob in globs {
                let request = SearchRequest {
                    query: Some(glob.into()),
                    case_sensitive,
                    kind: "any".into(),
                    ..Default::default()
                };
                let expected = found_by_matcher_alone(&index, &request);
                assert_eq!(
                    found(&index, &request),
                    expected,
                    "{glob} (case-sensitive: {case_sensitive})"
                );
            }
        }
        // The patterns above are not vacuous.
        let dll = SearchRequest {
            query: Some("*.dll".into()),
            ..Default::default()
        };
        assert_eq!(found(&index, &dll).len(), 15 * 2 + 200);
        let either = SearchRequest {
            query: Some("*REPORT*.{pdf,docx}".into()),
            ..Default::default()
        };
        assert_eq!(found(&index, &either).len(), 3 * 2 + 200);

        for extensions in [
            vec!["dll"],
            vec!["DLL", "pdf"],
            vec!["c"],
            vec!["c", "dll"],
            vec!["gz"],
            vec![".rs"],
        ] {
            for query in [None, Some("re"), Some("report"), Some("*port*")] {
                let request = SearchRequest {
                    query: query.map(str::to_owned),
                    extensions: extensions.iter().map(|value| value.to_string()).collect(),
                    kind: "any".into(),
                    ..Default::default()
                };
                assert_eq!(
                    found(&index, &request),
                    found_by_matcher_alone(&index, &request),
                    "{query:?} with extensions {extensions:?}"
                );
            }
        }
        let by_extension = SearchRequest {
            extensions: vec!["dll".into()],
            limit: Some(20),
            ..Default::default()
        };
        assert_eq!(found(&index, &by_extension).len(), 20);
    }

    #[test]
    fn every_kind_of_query_folds_case_the_way_the_trigram_index_does() {
        // Capital sigma lowercases to a final sigma at the end of a word
        // and to a plain one elsewhere; all three are one letter here.
        let index = named(&[
            "\u{39f}\u{394}\u{39f}\u{3a3}",
            "\u{3bf}\u{3b4}\u{3bf}\u{3c2}.txt",
        ]);
        let plain = "\u{3bf}\u{3b4}\u{3bf}\u{3c3}";
        let search = |request: SearchRequest| found(&index, &request).len();
        assert_eq!(
            search(SearchRequest {
                query: Some(plain.into()),
                ..Default::default()
            }),
            2
        );
        assert_eq!(
            search(SearchRequest {
                query: Some(plain.into()),
                exact: true,
                ..Default::default()
            }),
            1
        );
        assert_eq!(
            search(SearchRequest {
                query: Some(format!("{plain}*")),
                ..Default::default()
            }),
            2
        );
        assert_eq!(
            search(SearchRequest {
                query: Some(plain.into()),
                fuzzy: true,
                max_edits: Some(0),
                ..Default::default()
            }),
            2
        );
        assert_eq!(
            search(SearchRequest {
                path: Some(format!("/{plain}")),
                ..Default::default()
            }),
            2
        );
        // Case-sensitive searches still tell the spellings apart.
        assert_eq!(
            search(SearchRequest {
                query: Some(plain.into()),
                case_sensitive: true,
                ..Default::default()
            }),
            0
        );
    }

    #[test]
    fn fuzzy_search_finds_exactly_the_names_within_the_edit_budget() {
        let mut names: Vec<String> = Vec::new();
        let stems = [
            "notepad",
            "notpad",
            "ntoepad",
            "notepadd",
            "nodepad",
            "notebook",
            "note",
            "pad",
            "wordpad",
            "NOTEPAD",
            "notepad++",
            "n0tep4d",
            "keypad",
            "notepads",
            "onenote",
            "microsoft-windows-shell",
            "microsoft-windows-shel",
            "microsoft-window-shell",
            "micros0ft-windows-shell",
            "microsoft-windows-kernel",
            "mcirosoft-windows-shell",
        ];
        for stem in stems {
            names.push(format!("{stem}.exe"));
            names.push(stem.to_owned());
        }
        let index = named(&names.iter().map(String::as_str).collect::<Vec<_>>());
        for query in [
            "notepad",
            "notpad",
            "pad",
            "microsoft-windows-shell",
            "wordpad.exe",
        ] {
            for max_edits in 0..=2 {
                let request = SearchRequest {
                    query: Some(query.into()),
                    fuzzy: true,
                    max_edits: Some(max_edits),
                    ..Default::default()
                };
                let mut expected: Vec<String> = names
                    .iter()
                    .filter(|name| {
                        let target = if query.contains('.') {
                            name.as_str()
                        } else {
                            FsPath::new(name).file_stem().unwrap().to_str().unwrap()
                        };
                        strsim::osa_distance(query, &target.to_lowercase()) <= max_edits
                    })
                    .cloned()
                    .collect();
                let mut actual = found(&index, &request);
                expected.sort();
                actual.sort();
                assert_eq!(actual, expected, "{query} within {max_edits}");
            }
        }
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
    fn stored_stem_signatures_never_hide_a_fuzzy_match() {
        // Random short names over few characters, so that near misses,
        // swaps and repeats are common, plus the cases the signature has
        // to get right: stems longer than it can count, characters outside
        // ASCII, a character that folds to two, dots, and no stem at all.
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let alphabet = ['a', 'b', 'c', 'A', '1', '-', '\u{e9}', '\u{c9}', '\u{130}'];
        let mut names: Vec<String> = (0..1_500)
            .map(|_| {
                let length = next() % 9;
                let stem: String = (0..length)
                    .map(|_| alphabet[(next() % alphabet.len() as u64) as usize])
                    .collect();
                match next() % 3 {
                    0 => stem,
                    1 => format!("{stem}.txt"),
                    _ => format!("{stem}.a.b"),
                }
            })
            .collect();
        let long = "abc".repeat(30);
        names.extend([
            long.clone(),
            format!("{long}x.txt"),
            format!("{}.txt", &long[..62]),
            format!("{}.txt", &long[..63]),
            format!("{}.txt", &long[..64]),
            ".hidden".into(),
            "..".into(),
        ]);
        let mut index = named(&names.iter().map(String::as_str).collect::<Vec<_>>());
        let check = |index: &SearchIndex, names: &[String]| {
            for query in [
                "a",
                "ab",
                "abc",
                "ba1",
                "a-b",
                "\u{e9}a",
                "i\u{307}b",
                "abcab",
                &long[..63],
                &long,
                ".hidden",
            ] {
                for max_edits in 0..=2 {
                    let request = SearchRequest {
                        query: Some(query.into()),
                        fuzzy: true,
                        max_edits: Some(max_edits),
                        kind: "any".into(),
                        ..Default::default()
                    };
                    let folded_query = fold(query);
                    let mut expected: Vec<&String> = names
                        .iter()
                        .filter(|name| {
                            let target = if query.contains('.') {
                                name.as_str()
                            } else {
                                matcher::stem_of(name)
                            };
                            strsim::osa_distance(&folded_query, &fold(target)) <= max_edits
                        })
                        .collect();
                    let mut actual = found(index, &request);
                    expected.sort();
                    actual.sort();
                    assert_eq!(
                        actual.iter().collect::<Vec<_>>(),
                        expected,
                        "{query:?} within {max_edits}"
                    );
                }
            }
        };
        check(&index, &names);

        // Signatures follow their records through removals and compaction.
        let removed: Vec<String> = (0..names.len())
            .filter(|number| number % 3 != 0)
            .map(|number| format!("C:\\files\\{number}"))
            .collect();
        index.apply_changes(Vec::new(), &removed);
        let kept: Vec<String> = names.iter().step_by(3).cloned().collect();
        assert_eq!(index.len(), kept.len());
        assert_eq!(index.memory_report().slots, kept.len(), "compacted");
        check(&index, &kept);
    }

    #[test]
    fn an_insertion_into_a_trimmed_index_does_not_double_its_memory() {
        let mut index: SearchIndex = (0..50_000)
            .map(|i| {
                entry(
                    &format!("C:\\data\\dir{}\\file-{i:06}.bin", i % 100),
                    &format!("file-{i:06}.bin"),
                    Some(1),
                    false,
                    0,
                )
            })
            .collect();
        let trimmed = index.memory_report();
        index.apply_changes(
            vec![entry(
                "C:\\data\\dir0\\one-more.bin",
                "one-more.bin",
                Some(1),
                false,
                0,
            )],
            &[],
        );
        let grown = index.memory_report();
        for (label, before, after) in [
            ("slots", trimmed.slot_structs, grown.slot_structs),
            ("nodes", trimmed.node_structs, grown.node_structs),
            ("names", trimmed.names, grown.names),
        ] {
            assert!(
                after > before && after <= before + before / 7,
                "{label}: {before} bytes grew to {after}"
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

    fn file_name(parent: u64, name: &str) -> FileName {
        FileName {
            parent,
            name: name.into(),
            unicode: true,
        }
    }

    fn saved_names(store: &Store, volume: &str) -> Vec<(u64, FileName)> {
        let mut names = Vec::new();
        assert!(store
            .for_each_name(volume, |id, name| {
                names.push((id, name));
                true
            })
            .unwrap());
        names
    }

    #[test]
    fn volume_state_is_saved_with_the_entries_and_moves_with_each_batch() {
        let mut store = Store::in_memory().unwrap();
        // A file ID with its top bit set must survive SQLite's signed integers.
        let high = 0xFFFE_0000_0000_0010u64;
        let checkpoint = Checkpoint {
            volume: "c:".into(),
            root_id: 5,
            journal_id: u64::MAX - 7,
            next_usn: 1_000,
            // In increasing order of ID taken as unsigned, as replay keeps
            // them: read back in that order, not SQLite's.
            renames: vec![
                (11, file_name(10, "a-before.txt")),
                (
                    high,
                    FileName {
                        parent: 10,
                        name: "\u{fffd}-before.bin".into(),
                        unicode: false,
                    },
                ),
            ],
        };
        let image = |visit: &mut NameVisitor<'_>| {
            visit(10, 5, "docs", true);
            visit(11, 10, "a.txt", true);
            visit(11, 5, "a-link.txt", true);
            visit(high, 10, "\u{fffd}.bin", false);
        };
        store
            .save_snapshot(
                &[entry("C:\\docs\\a.txt", "a.txt", Some(1), false, 0)],
                &[VolumeImage {
                    checkpoint: checkpoint.clone(),
                    names: &image,
                }],
                &[("resumable", "1"), ("scope", "c:")],
            )
            .unwrap();
        assert_eq!(store.checkpoints().unwrap(), vec![checkpoint.clone()]);
        assert_eq!(
            saved_names(&store, "c:"),
            // Stored as a signed integer, the high ID sorts first.
            vec![
                (
                    high,
                    FileName {
                        parent: 10,
                        name: "\u{fffd}.bin".into(),
                        unicode: false
                    }
                ),
                (10, file_name(5, "docs")),
                (11, file_name(10, "a.txt")),
                (11, file_name(5, "a-link.txt")),
            ]
        );
        assert!(saved_names(&store, "d:").is_empty());
        assert_eq!(store.meta("resumable").unwrap().as_deref(), Some("1"));
        assert_eq!(store.meta("missing").unwrap(), None);

        // A batch: one file loses a name, one is gone, one is new; the
        // checkpoint moves; one note changes and the other stays.
        // The renames under way are replaced: one ended, one began.
        let moved = Checkpoint {
            next_usn: 2_000,
            renames: vec![(12, file_name(10, "b-before.txt"))],
            ..checkpoint
        };
        store
            .apply_checkpointed(
                &[entry("C:\\docs\\b.txt", "b.txt", Some(2), false, 0)],
                &["C:\\docs\\a.txt".into()],
                &[VolumeChange {
                    checkpoint: moved.clone(),
                    files: vec![
                        (11, vec![file_name(5, "a-link.txt")]),
                        (high, Vec::new()),
                        (12, vec![file_name(10, "b.txt")]),
                    ],
                }],
                &[("resumable", "0")],
            )
            .unwrap();
        assert_eq!(store.checkpoints().unwrap(), vec![moved.clone()]);
        assert_eq!(
            saved_names(&store, "c:"),
            vec![
                (10, file_name(5, "docs")),
                (11, file_name(5, "a-link.txt")),
                (12, file_name(10, "b.txt")),
            ]
        );
        assert_eq!(store.meta("resumable").unwrap().as_deref(), Some("0"));
        assert_eq!(store.meta("scope").unwrap().as_deref(), Some("c:"));
        assert_eq!(store.load_entries().unwrap().len(), 1);

        // A batch that ends the last rename under way leaves none.
        let settled = Checkpoint {
            next_usn: 3_000,
            renames: Vec::new(),
            ..moved
        };
        store
            .apply_checkpointed(
                &[],
                &[],
                &[VolumeChange {
                    checkpoint: settled.clone(),
                    files: Vec::new(),
                }],
                &[],
            )
            .unwrap();
        assert_eq!(store.checkpoints().unwrap(), vec![settled]);
        assert_eq!(stored_renames(&store), 0);

        // A stopped visit reports that it did not finish.
        let mut seen = 0;
        assert!(!store
            .for_each_name("c:", |_, _| {
                seen += 1;
                false
            })
            .unwrap());
        assert_eq!(seen, 1);

        // Replacing the entries alone leaves nothing to resume from.
        store
            .save_entries(&[entry("C:\\other", "other", Some(1), false, 0)])
            .unwrap();
        assert!(store.checkpoints().unwrap().is_empty());
        assert!(saved_names(&store, "c:").is_empty());
        assert_eq!(store.meta("resumable").unwrap(), None);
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

    struct TempFile(std::path::PathBuf);

    impl TempFile {
        fn new(label: &str) -> Self {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            Self(std::env::temp_dir().join(format!(
                "compass-core-{label}-{}-{nonce}.db",
                std::process::id()
            )))
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            for suffix in ["", "-wal", "-shm", "-journal"] {
                let mut name = self.0.clone().into_os_string();
                name.push(suffix);
                let _ = std::fs::remove_file(name);
            }
        }
    }

    /// A volume exported to a file of its own and imported again comes back
    /// whole, and only it: the other volumes are neither exported nor
    /// touched by the import.
    #[test]
    fn an_exported_volume_stands_alone_and_comes_back_whole() {
        let main = TempFile::new("export-main");
        let parked = TempFile::new("export-parked");
        let index = SearchIndex::new(vec![
            entry("C:/a.txt", "a.txt", Some(1), false, 0),
            entry("D:/w", "w", None, true, 0),
            entry("D:/w/b.txt", "b.txt", Some(2), false, 0),
        ]);
        let names = names_of(&[(10, 5, "w"), (11, 10, "b.txt")]);
        let denied = Condition::warning(condition::code::SCAN_ACCESS_DENIED, "denied")
            .with_path("D:/w/locked");
        let mut store = Store::open(&main.0).unwrap();
        store
            .save_index_with_recovery(
                &index,
                &[
                    VolumeImage {
                        checkpoint: checkpoint("c:", 1),
                        names: &names,
                    },
                    VolumeImage {
                        checkpoint: checkpoint("d:", 7),
                        names: &names,
                    },
                ],
                &[],
                std::slice::from_ref(&denied),
            )
            .unwrap();

        store
            .export_volume("d:", &["D:\\".to_owned()], &[("left", "42")], &parked.0)
            .unwrap();
        // It stands alone: no write-ahead log, its own notes, one volume.
        for suffix in ["-wal", "-shm"] {
            let mut log = parked.0.clone().into_os_string();
            log.push(suffix);
            assert!(!std::path::Path::new(&log).exists());
        }
        let exported = Store::exported_volume(&parked.0).unwrap();
        assert_eq!(exported.checkpoint, checkpoint("d:", 7));
        assert_eq!(exported.meta, [("left".to_owned(), "42".to_owned())]);
        {
            let alone = Store::open(&parked.0).unwrap();
            let paths: Vec<String> = alone
                .load_entries()
                .unwrap()
                .into_iter()
                .map(|entry| entry.path)
                .collect();
            assert_eq!(paths, ["D:/w", "D:/w/b.txt"]);
            assert_eq!(alone.recovery().unwrap(), std::slice::from_ref(&denied));
            assert_eq!(saved_names(&alone, "d:").len(), 2);
        }
        // Exporting again over it is refused.
        assert!(store
            .export_volume("d:", &["D:\\".to_owned()], &[], &parked.0)
            .is_err());

        // Overlapping roots copy each row once.
        let overlapping = TempFile::new("export-overlap");
        store
            .export_volume(
                "d:",
                &["D:\\".to_owned(), "D:\\w".to_owned()],
                &[],
                &overlapping.0,
            )
            .unwrap();

        // Another volume took the letter meanwhile: what it left under the
        // paths goes with the import, so the two never mix.
        store
            .forget_volume("d:", &["D:\\".to_owned()], &[])
            .unwrap();
        assert_eq!(stored_renames(&store), 1);
        store
            .upsert_entries(&[entry("D:/other.txt", "other.txt", Some(3), false, 0)])
            .unwrap();
        assert!(store.recovery().unwrap().is_empty());
        store
            .import_volume(&parked.0, &["D:\\".to_owned()], &[("units", "back")])
            .unwrap();
        assert_eq!(store.meta("units").unwrap().as_deref(), Some("back"));
        let mut under = Vec::new();
        assert!(store
            .for_each_entry_under(&["D:\\".to_owned()], |entry| {
                under.push(entry.path);
                true
            })
            .unwrap());
        assert_eq!(under, ["D:/w", "D:/w/b.txt"]);
        assert_eq!(store.load_entries().unwrap().len(), 3);
        assert_eq!(
            store.checkpoints().unwrap(),
            [checkpoint("c:", 1), checkpoint("d:", 7)]
        );
        assert_eq!(saved_names(&store, "d:").len(), 2);
        assert_eq!(store.recovery().unwrap(), [denied]);
        // A volume of which nothing is saved cannot be exported.
        let other = TempFile::new("export-none");
        assert!(store
            .export_volume("e:", &["E:\\".to_owned()], &[], &other.0)
            .is_err());

        // A row of the wrong type is refused before anything moves.
        {
            let tampered = Connection::open(&overlapping.0).unwrap();
            tampered
                .execute(
                    "UPDATE entries SET size = 'big' WHERE path = 'D:/w/b.txt'",
                    [],
                )
                .unwrap();
        }
        let before = store.load_entries().unwrap();
        let error = store
            .import_volume(&overlapping.0, &["D:\\".to_owned()], &[])
            .unwrap_err();
        assert!(format!("{error:#}").contains("wrong types"), "{error:#}");
        assert_eq!(store.load_entries().unwrap(), before);
    }

    /// A volume exported from one drive letter and imported on another
    /// (issue #39) comes back under the new letter, whole: its paths, keys
    /// and root's name, its denied paths, checkpoint and names, in place of
    /// whatever the new letter held, names included. Another volume stays
    /// as it was.
    #[test]
    fn an_exported_volume_comes_back_on_another_letter() {
        let main = TempFile::new("reletter-main");
        let parked = TempFile::new("reletter-parked");
        let index = SearchIndex::new(vec![
            entry("C:/a.txt", "a.txt", Some(1), false, 0),
            entry("D:/", "D:", None, true, 0),
            entry("D:/w", "w", None, true, 0),
            entry("D:/w/b.txt", "b.txt", Some(2), false, 0),
        ]);
        let names = names_of(&[(10, 5, "w"), (11, 10, "b.txt")]);
        let denied = Condition::warning(condition::code::SCAN_ACCESS_DENIED, "denied")
            .with_path("D:/w/locked");
        let mut store = Store::open(&main.0).unwrap();
        let image = |volume: &str, journal| VolumeImage {
            checkpoint: checkpoint(volume, journal),
            names: &names,
        };
        store
            .save_index_with_recovery(
                &index,
                &[image("c:", 1), image("d:", 7)],
                &[],
                std::slice::from_ref(&denied),
            )
            .unwrap();
        store
            .export_volume("d:", &["D:\\".to_owned()], &[], &parked.0)
            .unwrap();
        // Meanwhile F: held another volume, with names of its own.
        let others = names_of(&[(20, 5, "old")]);
        store
            .save_index(
                &SearchIndex::new(vec![
                    entry("C:/a.txt", "a.txt", Some(1), false, 0),
                    entry("F:/old.txt", "old.txt", Some(3), false, 0),
                ]),
                &[
                    image("c:", 1),
                    VolumeImage {
                        checkpoint: checkpoint("f:", 9),
                        names: &others,
                    },
                ],
                &[],
            )
            .unwrap();
        // D:'s rename under way went with its checkpoint.
        assert_eq!(stored_renames(&store), 2);

        store
            .import_volume_as(&parked.0, &["F:\\".to_owned()], &[("units", "moved")], 'F')
            .unwrap();
        assert_eq!(stored_renames(&store), 2);
        let entries = store.load_entries().unwrap();
        let paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(paths, ["C:/a.txt", "F:/", "F:/w", "F:/w/b.txt"]);
        assert_eq!(entries[1].name, "F:");
        assert_eq!(entries[3].name, "b.txt");
        let mut under = 0;
        assert!(store
            .for_each_entry_under(&["f:".to_owned()], |_| {
                under += 1;
                true
            })
            .unwrap());
        assert_eq!(under, 3);
        assert_eq!(
            store.checkpoints().unwrap(),
            [checkpoint("c:", 1), checkpoint("f:", 7)]
        );
        assert_eq!(saved_names(&store, "f:"), saved_names(&store, "c:"));
        assert_eq!(saved_names(&store, "f:").len(), 2);
        assert!(saved_names(&store, "d:").is_empty());
        assert_eq!(
            store.recovery().unwrap(),
            [
                Condition::warning(condition::code::SCAN_ACCESS_DENIED, "denied")
                    .with_path("F:/w/locked")
            ]
        );
        assert_eq!(store.meta("units").unwrap().as_deref(), Some("moved"));
        assert!(store
            .import_volume_as(&parked.0, &["F:\\".to_owned()], &[], '1')
            .is_err());
    }

    #[test]
    fn a_file_store_uses_the_write_ahead_log_and_survives_reopening() {
        let file = TempFile::new("wal");
        let entries = vec![entry("/x/a", "a", Some(1), false, 0)];
        {
            let mut store = Store::open(&file.0).unwrap();
            let mode: String = store
                .connection
                .pragma_query_value(None, "journal_mode", |row| row.get(0))
                .unwrap();
            assert_eq!(mode, "wal");
            let synchronous: i64 = store
                .connection
                .pragma_query_value(None, "synchronous", |row| row.get(0))
                .unwrap();
            assert_eq!(synchronous, 1, "NORMAL");
            store.save_entries(&entries).unwrap();
        }
        let store = Store::open(&file.0).unwrap();
        assert_eq!(store.load_entries().unwrap(), entries);
        assert_eq!(store.load_index().unwrap().len(), 1);
    }

    #[test]
    fn a_corrupt_database_is_reported_as_a_store_fault() {
        // Not a database at all.
        let garbage = TempFile::new("garbage");
        std::fs::write(&garbage.0, vec![0x5a; 8192]).unwrap();
        let error = Store::open(&garbage.0)
            .err()
            .expect("garbage must not open");
        assert_eq!(store_fault(&error), Some(StoreFault::Corrupt), "{error:#}");

        // A real database whose pages were overwritten: the header still
        // opens, and reading the rows finds the damage.
        let damaged = TempFile::new("damaged");
        {
            let mut store = Store::open(&damaged.0).unwrap();
            let entries: Vec<Entry> = (0..2_000)
                .map(|i| {
                    entry(
                        &format!("/x/file-{i:05}.txt"),
                        "file.txt",
                        Some(i),
                        false,
                        0,
                    )
                })
                .collect();
            store.save_entries(&entries).unwrap();
            store
                .connection
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                .unwrap();
        }
        let mut bytes = std::fs::read(&damaged.0).unwrap();
        assert!(bytes.len() > 16_384, "{} bytes", bytes.len());
        for byte in &mut bytes[4096..] {
            *byte = 0xa5;
        }
        std::fs::write(&damaged.0, bytes).unwrap();
        let error = Store::open(&damaged.0)
            .and_then(|store| store.load_index())
            .err()
            .expect("damaged pages must not load");
        assert_eq!(store_fault(&error), Some(StoreFault::Corrupt), "{error:#}");
    }

    #[test]
    fn a_database_from_a_newer_version_is_reported_as_a_store_fault() {
        let file = TempFile::new("newer");
        {
            let connection = Connection::open(&file.0).unwrap();
            connection
                .execute_batch(&format!("PRAGMA user_version = {};", SCHEMA_VERSION + 1))
                .unwrap();
        }
        let error = Store::open(&file.0)
            .err()
            .expect("newer schema must not open");
        assert_eq!(
            store_fault(&error),
            Some(StoreFault::NewerSchema {
                found: SCHEMA_VERSION + 1
            })
        );
        assert!(format!("{error:#}").contains("newer than supported"));
    }

    #[test]
    fn an_environment_failure_is_not_a_store_fault() {
        // A directory where the database file should be cannot be opened,
        // but nothing is wrong with a database.
        let directory = TempFile::new("directory");
        std::fs::create_dir(&directory.0).unwrap();
        let error = Store::open(&directory.0)
            .err()
            .expect("a directory must not open");
        assert_eq!(store_fault(&error), None, "{error:#}");
        std::fs::remove_dir(&directory.0).unwrap();
        assert_eq!(store_fault(&anyhow!("disk full")), None);
    }

    #[test]
    fn a_cancelled_load_stops_early_and_returns_nothing() {
        let mut store = Store::in_memory().unwrap();
        let entries: Vec<Entry> = (0..LOAD_CHECK_INTERVAL * 3)
            .map(|i| entry(&format!("/x/{i}"), "f", Some(1), false, 0))
            .collect();
        store.save_entries(&entries).unwrap();
        let mut checks = 0;
        let loaded = store
            .load_index_while(|| {
                checks += 1;
                checks < 2
            })
            .unwrap();
        assert!(loaded.is_none());
        assert_eq!(checks, 2);
        let loaded = store.load_index_while(|| true).unwrap().unwrap();
        assert_eq!(loaded.len(), entries.len());
    }

    /// Only what is under the roots, and admitted, is loaded (issue #39),
    /// and the load stops when asked to.
    #[test]
    fn a_load_under_roots_reads_only_those_admitted_there() {
        let mut store = Store::in_memory().unwrap();
        let mut entries = vec![
            entry("C:/a", "a", Some(1), false, 0),
            entry("C:/mnt/vol/b", "b", Some(1), false, 0),
            entry("D:/c", "c", Some(1), false, 0),
            entry("E:/d", "d", Some(1), false, 0),
        ];
        entries.extend(
            (0..LOAD_CHECK_INTERVAL * 2).map(|i| entry(&format!("E:/x/{i}"), "f", None, false, 0)),
        );
        store.save_entries(&entries).unwrap();
        let roots = ["c:".to_owned(), "E:".to_owned()];
        let loaded = store
            .load_index_under_while(&roots, |entry| !entry.path.contains("/mnt/"), || true)
            .unwrap()
            .unwrap();
        let mut paths: Vec<String> = loaded
            .active_entries()
            .map(|entry| entry.path.clone())
            .filter(|path| !path.starts_with("E:/x/"))
            .collect();
        paths.sort();
        assert_eq!(paths, ["C:/a", "E:/d"]);
        assert_eq!(loaded.len(), 2 + LOAD_CHECK_INTERVAL * 2);
        assert!(store
            .load_index_under_while(&roots, |_| true, || false)
            .unwrap()
            .is_none());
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

        // Ranked fuzzy searches as a launcher sends them while one types:
        // the shortest queries match every record, and none stops early.
        for query in ["d", "doc", "docum", "document-0900"] {
            let request = SearchRequest {
                query: Some(query.into()),
                fuzzy: true,
                rank: true,
                limit: Some(50),
                ..Default::default()
            };
            let timings: Vec<_> = (0..20)
                .map(|_| {
                    let started = Instant::now();
                    let results = index.search(&request).unwrap();
                    assert_eq!(results.len(), 50);
                    started.elapsed()
                })
                .collect();
            eprintln!("ranked fuzzy {query:?}: p95={:.2?}", p95(&timings));
        }
        // For comparison, the cost of visiting every record: a query too
        // short for trigrams that matches none.
        for (query, rank) in [("q", false), ("q", true)] {
            let request = SearchRequest {
                query: Some(query.into()),
                rank,
                limit: Some(50),
                ..Default::default()
            };
            let timings: Vec<_> = (0..20)
                .map(|_| {
                    let started = Instant::now();
                    index.search(&request).unwrap();
                    started.elapsed()
                })
                .collect();
            eprintln!("scan {query:?} rank={rank}: p95={:.2?}", p95(&timings));
        }
        // The CLI's defaults before issue #34 (unranked, not fuzzy) and
        // after it (ranked, fuzzy where fuzzy applies). Without a limit both
        // return every match; with one, only an unranked search stops early.
        for (query, extension, limit) in [
            (Some("document-0900"), None, None),
            // One typo away from one name: found only with fuzzy.
            (Some("documnet-0900123"), None, None),
            (Some("doc"), None, None),
            (Some("doc"), None, Some(20)),
            (None, Some("txt"), None),
        ] {
            for rank in [false, true] {
                let mut request = SearchRequest {
                    query: query.map(str::to_owned),
                    extensions: extension.into_iter().map(str::to_owned).collect(),
                    limit,
                    rank,
                    ..Default::default()
                };
                request.fuzzy = input::fuzzy_by_default(&request);
                let mut hits = 0;
                let timings: Vec<_> = (0..10)
                    .map(|_| {
                        let started = Instant::now();
                        hits = index.search(&request).unwrap().len();
                        started.elapsed()
                    })
                    .collect();
                eprintln!(
                    "cli default {query:?} type={extension:?} limit={limit:?} rank={rank} fuzzy={}: hits={hits} p95={:.2?}",
                    request.fuzzy,
                    p95(&timings)
                );
            }
        }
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

    // Tests of the differential save, `Store::save_index`.

    fn rows_changed(store: &Store) -> u64 {
        store.connection.total_changes()
    }

    fn by_path(mut entries: Vec<Entry>) -> Vec<Entry> {
        entries.sort_by(|left, right| left.path.cmp(&right.path));
        entries
    }

    fn stored_entries(store: &Store) -> Vec<Entry> {
        by_path(store.load_entries().unwrap())
    }

    fn live_entries(index: &SearchIndex) -> Vec<Entry> {
        by_path(index.active_entries().collect())
    }

    fn file(number: usize, size: u64) -> Entry {
        let name = format!("file{number}.txt");
        entry(
            &format!("C:/dir{}/{name}", number % 7),
            &name,
            Some(size),
            false,
            0,
        )
    }

    /// A checkpoint with a rename under way whose name tells the position,
    /// so that a checkpoint saved at another position compares unequal.
    fn checkpoint(volume: &str, next_usn: i64) -> Checkpoint {
        Checkpoint {
            volume: volume.into(),
            root_id: 5,
            journal_id: 9,
            next_usn,
            renames: vec![(11, file_name(10, &format!("before-{next_usn}.txt")))],
        }
    }

    /// How many renames under way the store holds, of any volume.
    fn stored_renames(store: &Store) -> i64 {
        store
            .connection
            .query_row("SELECT COUNT(*) FROM renames", [], |row| row.get(0))
            .unwrap()
    }

    /// Names as `(file, parent, name)`, handed over in the order given.
    fn names_of(list: &[(u64, u64, &'static str)]) -> impl Fn(&mut NameVisitor<'_>) {
        let list = list.to_vec();
        move |visit| {
            for &(id, parent, name) in &list {
                visit(id, parent, name, true);
            }
        }
    }

    fn expected_names(list: &[(u64, u64, &'static str)]) -> Vec<(u64, FileName)> {
        list.iter()
            .map(|&(id, parent, name)| (id, file_name(parent, name)))
            .collect()
    }

    #[test]
    fn save_index_into_an_empty_store_round_trips() {
        let index = SearchIndex::new((0..40).map(|n| file(n, n as u64)).collect());
        let mut store = Store::in_memory().unwrap();
        store.save_index(&index, &[], &[("scope", "x")]).unwrap();
        assert_eq!(stored_entries(&store), live_entries(&index));
        assert_eq!(store.load_index().unwrap().len(), 40);
        assert_eq!(store.meta("scope").unwrap().as_deref(), Some("x"));
        assert_eq!(store.meta(ENTRY_COUNT).unwrap().as_deref(), Some("40"));
        assert_eq!(
            store.meta(NAME_BYTES).unwrap(),
            Some(index.name_bytes().to_string())
        );
    }

    #[test]
    fn save_index_writes_only_the_rows_that_changed() {
        let mut index = SearchIndex::new((0..200).map(|n| file(n, 10)).collect());
        let mut store = Store::in_memory().unwrap();
        store.save_index(&index, &[], &[]).unwrap();

        // A new record (a longer name than the one removed, so a note
        // changes too), a removal, a new size, and a change of letter case.
        index.insert(entry(
            "C:/dir1/a-much-longer-name.txt",
            "a-much-longer-name.txt",
            Some(1),
            false,
            0,
        ));
        index.delete_subtree("C:/dir2/file2.txt");
        index.insert(file(3, 99));
        index.insert(entry("C:/dir4/File4.TXT", "File4.TXT", Some(10), false, 0));
        let before = rows_changed(&store);
        store.save_index(&index, &[], &[]).unwrap();
        // Four entry rows and the name-bytes note; the count is unchanged.
        assert_eq!(rows_changed(&store) - before, 5);
        assert_eq!(stored_entries(&store), live_entries(&index));
        assert!(stored_entries(&store)
            .iter()
            .any(|stored| stored.path == "C:/dir4/File4.TXT"));
    }

    #[test]
    fn saving_an_unchanged_index_again_writes_no_entries_or_names() {
        let index = SearchIndex::new((0..50).map(|n| file(n, 1)).collect());
        let names = names_of(&[(10, 5, "a"), (11, 10, "b"), (11, 5, "b2")]);
        let mut store = Store::in_memory().unwrap();
        let save = |store: &mut Store| {
            store
                .save_index(
                    &index,
                    &[VolumeImage {
                        checkpoint: checkpoint("c:", 7),
                        names: &names,
                    }],
                    &[("scope", "x")],
                )
                .unwrap();
        };
        save(&mut store);
        let before = rows_changed(&store);
        save(&mut store);
        // Only the checkpoint is upserted unconditionally, and its rename
        // under way written again (deleted and inserted).
        assert_eq!(rows_changed(&store) - before, 1 + 2);
    }

    #[test]
    fn save_index_rewrites_only_files_whose_names_changed() {
        let mut store = Store::in_memory().unwrap();
        let index = SearchIndex::default();
        let first_c = names_of(&[(10, 5, "a"), (11, 10, "b"), (11, 5, "b2"), (12, 10, "c")]);
        let first_c = &first_c;
        let others = names_of(&[(13, 10, "d"), (20, 5, "x")]);
        let first_c_all = |visit: &mut NameVisitor<'_>| {
            first_c(visit);
            others(visit);
        };
        let d = names_of(&[(30, 5, "y")]);
        store
            .save_index(
                &index,
                &[
                    VolumeImage {
                        checkpoint: checkpoint("c:", 1),
                        names: &first_c_all,
                    },
                    VolumeImage {
                        checkpoint: checkpoint("d:", 1),
                        names: &d,
                    },
                ],
                &[],
            )
            .unwrap();
        assert_eq!(saved_names(&store, "d:"), expected_names(&[(30, 5, "y")]));

        // 11 loses a name, 12 gains one, 13 is gone, 14 is new; 10 and 20
        // stay. Volume d: is no longer given.
        let second = names_of(&[
            (10, 5, "a"),
            (11, 10, "b"),
            (12, 10, "c"),
            (12, 5, "c2"),
            (14, 10, "e"),
            (20, 5, "x"),
        ]);
        let before = rows_changed(&store);
        store
            .save_index(
                &index,
                &[VolumeImage {
                    checkpoint: checkpoint("c:", 2),
                    names: &second,
                }],
                &[],
            )
            .unwrap();
        // 11: delete 2, insert 1. 12: delete 1, insert 2. 13: delete 1.
        // 14: insert 1. Volume d: its name, its checkpoint and its rename
        // under way. The checkpoint of c: and its rename under way, deleted
        // and inserted.
        assert_eq!(rows_changed(&store) - before, 3 + 3 + 1 + 1 + 3 + 3);
        assert_eq!(
            saved_names(&store, "c:"),
            expected_names(&[
                (10, 5, "a"),
                (11, 10, "b"),
                (12, 10, "c"),
                (12, 5, "c2"),
                (14, 10, "e"),
                (20, 5, "x"),
            ])
        );
        assert!(saved_names(&store, "d:").is_empty());
        assert_eq!(store.checkpoints().unwrap(), vec![checkpoint("c:", 2)]);
    }

    #[test]
    fn names_out_of_id_order_are_an_error_and_change_nothing() {
        let index = SearchIndex::default();
        let mut store = Store::in_memory().unwrap();
        let good = names_of(&[(10, 5, "a"), (11, 10, "b")]);
        let save = |store: &mut Store, names: &dyn Fn(&mut NameVisitor<'_>), usn| {
            store.save_index(
                &index,
                &[VolumeImage {
                    checkpoint: checkpoint("c:", usn),
                    names,
                }],
                &[],
            )
        };

        // With nothing stored for the volume yet.
        let backwards = names_of(&[(12, 5, "c"), (11, 5, "b")]);
        let error = save(&mut store, &backwards, 1).unwrap_err();
        assert!(format!("{error:#}").contains("increasing"), "{error:#}");
        assert!(store.checkpoints().unwrap().is_empty());
        assert!(saved_names(&store, "c:").is_empty());

        // With names stored.
        save(&mut store, &good, 2).unwrap();
        let split = names_of(&[(10, 5, "a"), (11, 10, "b"), (10, 5, "a")]);
        for bad in [&backwards, &split] {
            let error = save(&mut store, bad, 3).unwrap_err();
            assert!(format!("{error:#}").contains("increasing"), "{error:#}");
            assert_eq!(store.checkpoints().unwrap(), vec![checkpoint("c:", 2)]);
            assert_eq!(
                saved_names(&store, "c:"),
                expected_names(&[(10, 5, "a"), (11, 10, "b")])
            );
        }
    }

    #[test]
    fn names_with_the_top_bit_set_are_ordered_as_signed_integers() {
        let index = SearchIndex::default();
        let high = 0xFFFE_0000_0000_0010u64;
        let image = |visit: &mut NameVisitor<'_>| {
            visit(high, 5, "h", true);
            visit(10, 5, "a", true);
        };
        let mut store = Store::in_memory().unwrap();
        for usn in [1, 2] {
            store
                .save_index(
                    &index,
                    &[VolumeImage {
                        checkpoint: checkpoint("c:", usn),
                        names: &image,
                    }],
                    &[],
                )
                .unwrap();
        }
        assert_eq!(saved_names(&store, "c:").len(), 2);
    }

    #[test]
    fn a_forgotten_volume_leaves_nothing_but_the_other_volumes() {
        let index = SearchIndex::new(vec![
            entry("C:/a.txt", "a.txt", Some(1), false, 0),
            entry("D:/w", "w", None, true, 0),
            entry("D:/w/b.txt", "b.txt", Some(1), false, 0),
        ]);
        let names = names_of(&[(10, 5, "a")]);
        let mut store = Store::in_memory().unwrap();
        store
            .save_index_with_recovery(
                &index,
                &[
                    VolumeImage {
                        checkpoint: checkpoint("c:", 1),
                        names: &names,
                    },
                    VolumeImage {
                        checkpoint: checkpoint("d:", 1),
                        names: &names,
                    },
                ],
                &[("units", "both")],
                &[
                    Condition::warning(condition::code::SCAN_ACCESS_DENIED, "denied")
                        .with_path("D:/w/locked"),
                ],
            )
            .unwrap();

        store
            .forget_volume("d:", &["D:\\".to_owned()], &[("units", "c only")])
            .unwrap();
        let paths: Vec<String> = store
            .load_entries()
            .unwrap()
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        assert_eq!(paths, ["C:/a.txt"]);
        assert!(store.recovery().unwrap().is_empty());
        assert_eq!(store.checkpoints().unwrap(), vec![checkpoint("c:", 1)]);
        assert!(saved_names(&store, "d:").is_empty());
        assert_eq!(saved_names(&store, "c:").len(), 1);
        assert_eq!(store.meta("units").unwrap().as_deref(), Some("c only"));
    }

    /// A save of the whole index that keeps a volume (issue #39) leaves its
    /// rows, recovery paths, checkpoint and names as stored, though the
    /// index holds none of them, and writes nothing the index holds there,
    /// but for what is under a subtree saved as usual. The rest is saved as
    /// usual, whether rows are compared or rewritten (the overflow path).
    #[test]
    fn a_kept_volume_is_left_as_stored_by_a_whole_save() {
        let denied = |path: &str| {
            Condition::warning(condition::code::SCAN_ACCESS_DENIED, "denied").with_path(path)
        };
        let names = names_of(&[(10, 5, "a")]);
        let paths = |store: &Store| -> Vec<String> {
            let mut paths: Vec<String> = store
                .load_entries()
                .unwrap()
                .into_iter()
                .map(|entry| entry.path)
                .collect();
            paths.sort();
            paths
        };
        for doomed_limit in [MAX_DOOMED_KEYS, 0] {
            let mut store = Store::in_memory().unwrap();
            store
                .save_index_with_recovery(
                    &SearchIndex::new(vec![
                        entry("C:/a.txt", "a.txt", Some(1), false, 0),
                        entry("C:/gone.txt", "gone.txt", Some(1), false, 0),
                        entry("E:/old.txt", "old.txt", Some(1), false, 0),
                        entry("E:/mnt/stale.txt", "stale.txt", Some(1), false, 0),
                    ]),
                    &[
                        VolumeImage {
                            checkpoint: checkpoint("c:", 1),
                            names: &names,
                        },
                        VolumeImage {
                            checkpoint: checkpoint("e:", 7),
                            names: &names,
                        },
                    ],
                    &[],
                    &[denied("C:/locked"), denied("E:/locked")],
                )
                .unwrap();

            let index = SearchIndex::new(vec![
                entry("C:/a.txt", "a.txt", Some(2), false, 0),
                entry("C:/b.txt", "b.txt", Some(1), false, 0),
                // Not written: E: is kept as stored.
                entry("E:/new.txt", "new.txt", Some(1), false, 0),
                // Saved as usual: another volume, mounted in a folder of E:.
                entry("E:/mnt/fresh.txt", "fresh.txt", Some(1), false, 0),
            ]);
            store
                .save_index_limited(
                    &index,
                    &[
                        VolumeImage {
                            checkpoint: checkpoint("c:", 2),
                            names: &names,
                        },
                        // Not written either.
                        VolumeImage {
                            checkpoint: checkpoint("e:", 8),
                            names: &names_of(&[]),
                        },
                    ],
                    &[],
                    &[denied("C:/other"), denied("E:/other")],
                    &Kept {
                        roots: &["E:\\".to_owned()],
                        inside: &["E:\\mnt".to_owned()],
                        volumes: &["e:".to_owned()],
                    },
                    doomed_limit,
                )
                .unwrap();

            assert_eq!(
                paths(&store),
                ["C:/a.txt", "C:/b.txt", "E:/mnt/fresh.txt", "E:/old.txt"],
                "limit {doomed_limit}"
            );
            let size = |path: &str| {
                store
                    .load_entries()
                    .unwrap()
                    .into_iter()
                    .find(|entry| entry.path == path)
                    .and_then(|entry| entry.size)
            };
            assert_eq!(size("C:/a.txt"), Some(2));
            let recovery: Vec<String> = store
                .recovery()
                .unwrap()
                .into_iter()
                .map(|condition| condition.path.unwrap())
                .collect();
            assert_eq!(recovery, ["C:/other", "E:/locked"]);
            assert_eq!(
                store.checkpoints().unwrap(),
                vec![checkpoint("c:", 2), checkpoint("e:", 7)]
            );
            assert_eq!(saved_names(&store, "e:").len(), 1);
        }
    }

    #[test]
    fn recovery_paths_are_saved_with_the_index_and_follow_its_changes() {
        let denied = |path: &str| {
            Condition::warning(
                condition::code::SCAN_ACCESS_DENIED,
                format!("cannot scan {path}: Access is denied"),
            )
            .with_path(path)
        };
        let mut store = Store::in_memory().unwrap();
        let index = SearchIndex::new(vec![entry("C:/w", "w", None, true, 0)]);
        store
            .save_index_with_recovery(
                &index,
                &[],
                &[],
                &[
                    denied("C:/w/private"),
                    denied("C:/w/b/locked"),
                    denied("C:/w/c"),
                    // Not recovery state: no path.
                    Condition::warning(condition::code::SCAN_FAILED, "scan failed"),
                ],
            )
            .unwrap();
        let paths = |store: &Store| -> Vec<String> {
            store
                .recovery()
                .unwrap()
                .into_iter()
                .map(|condition| condition.path.unwrap())
                .collect()
        };
        assert_eq!(paths(&store), ["C:/w/b/locked", "C:/w/c", "C:/w/private"]);
        assert_eq!(store.recovery().unwrap()[2], denied("C:/w/private"));

        // A removal takes the recovery paths under it; new ones are added,
        // by path identity. A folder's own entry says nothing about what is
        // in it, so its recovery path stays.
        store
            .apply_checkpointed_with_recovery(
                &[entry("C:/W/Private", "Private", None, true, 0)],
                &["C:/w/b".to_owned()],
                &[],
                &[],
                &Recovery {
                    add: &[denied("C:/w/d"), denied("C:/W/C"), denied("C:/w/e.txt")],
                    rescanned: &[],
                },
            )
            .unwrap();
        assert_eq!(
            paths(&store),
            ["C:/W/C", "C:/w/d", "C:/w/e.txt", "C:/w/private"]
        );

        // A rescan settles everything under it, a file's entry its own.
        store
            .apply_checkpointed_with_recovery(
                &[entry("C:/w/E.txt", "E.txt", Some(1), false, 0)],
                &[],
                &[],
                &[],
                &Recovery {
                    add: &[],
                    rescanned: &["C:/W/private".to_owned(), "C:/w/c".to_owned()],
                },
            )
            .unwrap();
        assert_eq!(paths(&store), ["C:/w/d"]);

        // A plain save holds no recovery state.
        store.save_index(&index, &[], &[]).unwrap();
        assert!(store.recovery().unwrap().is_empty());
    }

    #[test]
    fn save_index_removes_notes_that_are_no_longer_given() {
        let index = SearchIndex::default();
        let mut store = Store::in_memory().unwrap();
        store
            .save_index(&index, &[], &[("a", "1"), ("b", "2")])
            .unwrap();
        let before = rows_changed(&store);
        store
            .save_index(&index, &[], &[("a", "1"), ("c", "3")])
            .unwrap();
        // b deleted, c written; a and the store's own notes untouched.
        assert_eq!(rows_changed(&store) - before, 2);
        assert_eq!(store.meta("a").unwrap().as_deref(), Some("1"));
        assert_eq!(store.meta("b").unwrap(), None);
        assert_eq!(store.meta("c").unwrap().as_deref(), Some("3"));
    }

    struct XorShift(u64);

    impl XorShift {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    /// A few hundred records drawn from a pool of 600 paths; some get a
    /// different size or letter case from one draw to the next.
    fn random_index(rng: &mut XorShift) -> SearchIndex {
        let mut index = SearchIndex::default();
        for number in 0..600usize {
            if rng.next().is_multiple_of(2) {
                continue;
            }
            let mut record = file(number, rng.next() % 3);
            if rng.next().is_multiple_of(6) {
                record.path = record.path.to_uppercase();
                record.name = record.name.to_uppercase();
            }
            index.insert(record);
        }
        index
    }

    #[test]
    fn save_index_equals_the_index_after_random_changes() {
        for seed in 1..=5u64 {
            let mut rng = XorShift(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
            let mut store = Store::in_memory().unwrap();
            for _ in 0..4 {
                let index = random_index(&mut rng);
                store.save_index(&index, &[], &[]).unwrap();
                assert_eq!(stored_entries(&store), live_entries(&index), "seed {seed}");
                assert_eq!(store.load_index().unwrap().len(), index.len());
            }
        }
    }

    #[test]
    fn too_many_stale_keys_fall_back_to_rewriting_the_table() {
        let first = SearchIndex::new((0..20).map(|n| file(n, 1)).collect());
        let mut second = SearchIndex::new((0..20).map(|n| file(n, 1)).collect());
        for number in 0..3 {
            second.delete_subtree(&file(number, 1).path);
        }
        second.insert(file(5, 2));

        let mut store = Store::in_memory().unwrap();
        store.save_index(&first, &[], &[]).unwrap();
        let before = rows_changed(&store);
        store
            .save_index_limited(&second, &[], &[], &[], &Kept::default(), 2)
            .unwrap();
        // Everything was deleted and 17 records inserted again.
        assert!(rows_changed(&store) - before >= 20 + 17);
        assert_eq!(stored_entries(&store), live_entries(&second));

        // The same change within the limit writes the few rows that differ.
        let mut store = Store::in_memory().unwrap();
        store.save_index(&first, &[], &[]).unwrap();
        let before = rows_changed(&store);
        store
            .save_index_limited(&second, &[], &[], &[], &Kept::default(), 3)
            .unwrap();
        assert!(rows_changed(&store) - before <= 3 + 1 + 2);
        assert_eq!(stored_entries(&store), live_entries(&second));
    }
}
