use std::cell::Cell;

use anyhow::{anyhow, Result};
use rusqlite::{params, params_from_iter, OptionalExtension, Transaction};

use crate::index::SearchIndex;
use crate::model::Entry;

use super::rows::{insert_entries, write_checkpoint, write_meta, INSERT_NAME};
use super::spans::Span;
use super::{FileName, KeptKeys, KeyRanges, VolumeImage};

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Unstored {
    pub(super) entries: usize,
    pub(super) name_bytes: usize,
}

pub(super) fn sync_entries(
    transaction: &Transaction<'_>,
    index: &SearchIndex,
    kept: &KeptKeys,
    left_out: &KeyRanges,
    doomed_limit: usize,
) -> Result<Unstored> {
    let mut seen = vec![false; index.slot_count()];
    let mut doomed: Vec<String> = Vec::new();
    let mut rewrite: Vec<u32> = Vec::new();
    let mut overflow = false;
    let spans = kept.unkept_spans();
    'spans: for span in &spans {
        let (condition, values) = span.condition();
        let mut statement = transaction.prepare(&format!(
            "SELECT key, path, name, size, created, modified, is_dir, attributes
             FROM entries WHERE {condition}"
        ))?;
        let mut rows = statement.query(params_from_iter(values))?;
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
                    break 'spans;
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
            let key_differs = key != index.rule().key(&current.path);
            if key_differs || stored != current {
                if key_differs {
                    doomed.push(key);
                    if doomed.len() > doomed_limit {
                        overflow = true;
                        break 'spans;
                    }
                }
                rewrite.push(slot);
            }
        }
    }
    let unstored = Cell::new(Unstored::default());
    let live = |slot: u32| {
        let entry = index.entry_at(slot)?;
        if kept.roots.is_empty() && left_out.is_empty() {
            return Some(entry);
        }
        let key = index.rule().key(&entry.path);
        if left_out.holds(&key) {
            let mut counted = unstored.get();
            counted.entries += 1;
            counted.name_bytes += entry.name.len();
            unstored.set(counted);
            return None;
        }
        (!kept.holds(&key)).then_some(entry)
    };
    if overflow {
        for span in &spans {
            let (condition, values) = span.condition();
            transaction.execute(
                &format!("DELETE FROM entries WHERE {condition}"),
                params_from_iter(values),
            )?;
        }
        insert_entries(
            transaction,
            index.rule(),
            (0..seen.len() as u32).filter_map(live),
        )?;
        return Ok(unstored.get());
    }
    {
        let mut delete = transaction.prepare_cached("DELETE FROM entries WHERE key = ?1")?;
        for key in &doomed {
            delete.execute([key])?;
        }
    }
    for &slot in &rewrite {
        seen[slot as usize] = false;
    }
    let missing = (0..seen.len() as u32).filter(|&slot| !seen[slot as usize]);
    insert_entries(transaction, index.rule(), missing.filter_map(live))?;
    Ok(unstored.get())
}

pub(super) fn tally(transaction: &Transaction<'_>, spans: &[Span]) -> Result<Unstored> {
    let mut total = Unstored::default();
    for span in spans {
        let (condition, values) = span.condition();
        let (entries, name_bytes): (i64, i64) = transaction.query_row(
            &format!(
                "SELECT count(*), coalesce(sum(length(CAST(name AS BLOB))), 0)
                 FROM entries WHERE {condition}"
            ),
            params_from_iter(values),
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        total.entries += usize::try_from(entries).unwrap_or(0);
        total.name_bytes += usize::try_from(name_bytes).unwrap_or(0);
    }
    Ok(total)
}

pub(super) fn sync_volumes(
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
    let named = named_volumes(transaction)?;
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
    transaction.execute(
        "DELETE FROM renames WHERE volume NOT IN (SELECT volume FROM volumes)",
        [],
    )?;
    Ok(())
}

fn named_volumes(transaction: &Transaction<'_>) -> Result<Vec<String>> {
    let mut next = transaction
        .prepare("SELECT volume FROM names WHERE volume > ?1 ORDER BY volume LIMIT 1")?;
    let mut named: Vec<String> = Vec::new();
    let first: Option<String> = transaction
        .query_row(
            "SELECT volume FROM names ORDER BY volume LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let mut current = first;
    while let Some(volume) = current {
        current = next.query_row([&volume], |row| row.get(0)).optional()?;
        named.push(volume);
    }
    Ok(named)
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

struct StoredFiles<'a> {
    rows: rusqlite::Rows<'a>,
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

struct NameMerge<'a, 'b> {
    stored: StoredFiles<'a>,
    stored_file: Option<(i64, Vec<FileName>)>,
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

    fn complete(&mut self) -> Result<()> {
        let Some((id, names)) = self.current.take() else {
            return Ok(());
        };
        if self.stored_file.is_none() {
            self.stored_file = self.stored.next_file()?;
        }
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

pub(super) fn sync_meta(transaction: &Transaction<'_>, wanted: &[(&str, String)]) -> Result<()> {
    let mut stored: std::collections::HashMap<String, String> = {
        let mut statement = transaction.prepare("SELECT key, value FROM meta")?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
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
