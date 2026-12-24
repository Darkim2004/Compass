use std::borrow::Borrow;

use anyhow::{Context, Result};
use rusqlite::{params, Connection, Transaction};

use crate::condition::Condition;
use crate::model::Entry;
use crate::path::{descendant_key_range, PathRule};

use super::{Checkpoint, FileName};

pub(super) const INSERT_NAME: &str =
    "INSERT INTO names (volume, id, position, parent, name, is_unicode)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6)";
pub(super) const ENTRY_COUNT: &str = "store.entries";
pub(super) const NAME_BYTES: &str = "store.name_bytes";

pub(super) fn write_checkpoint(
    transaction: &Transaction<'_>,
    checkpoint: &Checkpoint,
) -> Result<()> {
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

pub(super) fn read_checkpoints(connection: &Connection) -> Result<Vec<Checkpoint>> {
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
    for checkpoint in &mut checkpoints {
        checkpoint.renames.sort_by_key(|(id, _)| *id);
    }
    Ok(checkpoints)
}

pub(super) fn write_meta(transaction: &Transaction<'_>, meta: &[(&str, &str)]) -> Result<()> {
    let mut statement = transaction.prepare_cached(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
    )?;
    for (key, value) in meta {
        statement.execute(params![key, value])?;
    }
    Ok(())
}

pub(super) fn insert_entries<E: Borrow<Entry>>(
    transaction: &Transaction<'_>,
    rule: PathRule,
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
            rule.key(&entry.path),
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

pub(super) fn delete_subtree_in(
    transaction: &Transaction<'_>,
    rule: PathRule,
    path: &str,
) -> Result<()> {
    let key = rule.key(path);
    let (lower, upper) = descendant_key_range(&key);
    transaction
        .prepare_cached("DELETE FROM entries WHERE key = ?1")?
        .execute([&key])?;
    transaction
        .prepare_cached("DELETE FROM entries WHERE key >= ?1 AND key < ?2")?
        .execute([&lower, &upper])?;
    delete_recovery_subtree(transaction, &key)
}

pub(super) fn delete_recovery_subtree(transaction: &Transaction<'_>, key: &str) -> Result<()> {
    let (lower, upper) = descendant_key_range(key);
    transaction
        .prepare_cached("DELETE FROM recovery WHERE key = ?1 OR (key >= ?2 AND key < ?3)")?
        .execute([key, &lower, &upper])?;
    Ok(())
}

pub(super) fn insert_recovery(
    transaction: &Transaction<'_>,
    rule: PathRule,
    recovery: &[Condition],
) -> Result<()> {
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
            rule.key(path),
            path,
            condition.severity.name(),
            condition.code,
            condition.message
        ])?;
    }
    Ok(())
}
