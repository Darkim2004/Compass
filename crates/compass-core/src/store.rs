use std::path::Path as FsPath;

use anyhow::{Context, Result};
use rusqlite::Connection;

use crate::condition::{Condition, Severity};
use crate::model::Entry;
use crate::path::{descendant_key_range, PathRule};

mod load;
mod rows;
mod save;
mod spans;
mod sync;
mod volume;

use rows::{delete_subtree_in, read_checkpoints, write_meta};

pub const SCHEMA_VERSION: i32 = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    pub volume: String,
    pub root_id: u64,
    pub journal_id: u64,
    pub next_usn: i64,
    pub renames: Vec<(u64, FileName)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileName {
    pub parent: u64,
    pub name: String,
    pub unicode: bool,
}

pub type NameVisitor<'a> = dyn FnMut(u64, u64, &str, bool) + 'a;

pub struct VolumeImage<'a> {
    pub checkpoint: Checkpoint,
    pub names: &'a dyn Fn(&mut NameVisitor<'_>),
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Recovery<'a> {
    pub add: &'a [Condition],
    pub rescanned: &'a [String],
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Kept<'a> {
    pub roots: &'a [String],
    pub inside: &'a [String],
    pub volumes: &'a [String],
    pub checkpoints: &'a [Checkpoint],
    pub absent: &'a [String],
}

#[derive(Debug)]
pub struct NotAsKept(String);

impl std::fmt::Display for NotAsKept {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "the store does not hold what it was to keep: {}",
            self.0
        )
    }
}

impl std::error::Error for NotAsKept {}

pub fn not_as_kept(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| cause.is::<NotAsKept>())
}

#[derive(Clone, Copy, Debug, Default)]
pub struct LeftOut<'a> {
    pub roots: &'a [String],
}

struct KeyRanges(Vec<(String, String, String)>);

impl KeyRanges {
    fn of(rule: PathRule, paths: &[String]) -> Self {
        Self(
            paths
                .iter()
                .map(|path| {
                    let key = rule.key(path);
                    let (lower, upper) = descendant_key_range(&key);
                    (key, lower, upper)
                })
                .collect(),
        )
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn holds(&self, key: &str) -> bool {
        self.0.iter().any(|(root, lower, upper)| {
            key == root || (key >= lower.as_str() && key < upper.as_str())
        })
    }

    fn hold_any(&self, other: &KeyRanges) -> bool {
        other.0.iter().any(|(key, _, _)| self.holds(key))
    }
}

struct KeptKeys {
    roots: KeyRanges,
    inside: KeyRanges,
    volumes: Vec<String>,
}

impl KeptKeys {
    fn of(rule: PathRule, kept: &Kept<'_>) -> Self {
        Self {
            roots: KeyRanges::of(rule, kept.roots),
            inside: KeyRanges::of(rule, kept.inside),
            volumes: kept.volumes.to_vec(),
        }
    }

    fn is_empty(&self) -> bool {
        self.roots.is_empty() && self.volumes.is_empty()
    }

    fn holds(&self, key: &str) -> bool {
        self.roots.holds(key) && !self.inside.holds(key)
    }

    fn clash_with(&self, left_out: &KeyRanges) -> bool {
        left_out.hold_any(&self.roots) || left_out.0.iter().any(|(key, _, _)| self.holds(key))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportedVolume {
    pub checkpoint: Checkpoint,
    pub meta: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeChange {
    pub checkpoint: Checkpoint,
    pub files: Vec<(u64, Vec<FileName>)>,
}

pub struct Store {
    connection: Connection,
    rule: PathRule,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreFault {
    Corrupt,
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

const WAL_SIZE_LIMIT: i64 = 16 * 1024 * 1024;

impl Store {
    pub fn open(path: impl AsRef<FsPath>) -> Result<Self> {
        let connection = Connection::open(path).context("opening Compass SQLite database")?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        // The reply is ignored: a file system without shared memory keeps the rollback journal, which also works.
        let _mode: String =
            connection.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
        connection.pragma_update(None, "synchronous", "NORMAL")?;
        connection.pragma_update(None, "journal_size_limit", WAL_SIZE_LIMIT)?;
        Self::from_connection(connection)
    }

    pub fn in_memory() -> Result<Self> {
        Self::from_connection(Connection::open_in_memory()?)
    }

    #[cfg(test)]
    pub(crate) fn with_rule(self, rule: PathRule) -> Self {
        Self { rule, ..self }
    }

    fn from_connection(connection: Connection) -> Result<Self> {
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        let version: i32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(NewerSchema(version).into());
        }
        if version < SCHEMA_VERSION {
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
        Ok(Self {
            connection,
            rule: PathRule::NATIVE,
        })
    }

    pub fn forget_volume(
        &mut self,
        volume: &str,
        roots: &[String],
        meta: &[(&str, &str)],
    ) -> Result<()> {
        let transaction = self.connection.transaction()?;
        for root in roots {
            delete_subtree_in(&transaction, self.rule, root)?;
        }
        transaction.execute("DELETE FROM volumes WHERE volume = ?1", [volume])?;
        transaction.execute("DELETE FROM names WHERE volume = ?1", [volume])?;
        transaction.execute("DELETE FROM renames WHERE volume = ?1", [volume])?;
        write_meta(&transaction, meta)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn checkpoints(&self) -> Result<Vec<Checkpoint>> {
        read_checkpoints(&self.connection)
    }

    pub fn volume_keys(&self) -> Result<Vec<String>> {
        let mut statement = self
            .connection
            .prepare("SELECT volume FROM volumes ORDER BY volume")?;
        let rows = statement.query_map([], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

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

    pub fn set_meta(&mut self, key: &str, value: &str) -> Result<()> {
        let transaction = self.connection.transaction()?;
        write_meta(&transaction, &[(key, value)])?;
        transaction.commit()?;
        Ok(())
    }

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
        delete_subtree_in(&transaction, self.rule, path)?;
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

#[cfg(test)]
mod tests;
