use std::borrow::Borrow;

use anyhow::{ensure, Result};
use rusqlite::{params, OptionalExtension, Transaction};

use crate::condition::Condition;
use crate::index::SearchIndex;
use crate::model::Entry;

use super::rows::{
    delete_recovery_subtree, delete_subtree_in, insert_entries, insert_recovery, read_checkpoints,
    write_checkpoint, write_meta, ENTRY_COUNT, INSERT_NAME, NAME_BYTES,
};
use super::sync::{sync_entries, sync_meta, sync_volumes, tally, Unstored};
use super::{
    Kept, KeptKeys, KeyRanges, LeftOut, NotAsKept, Recovery, Store, VolumeChange, VolumeImage,
};

const MAX_DOOMED_KEYS: usize = 100_000;

impl Store {
    pub fn save_entries<E: Borrow<Entry>>(
        &mut self,
        entries: impl IntoIterator<Item = E>,
    ) -> Result<()> {
        self.save_snapshot(entries, &[], &[])
    }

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
        let (count, name_bytes) = insert_entries(&transaction, self.rule, entries)?;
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

    pub fn save_index(
        &mut self,
        index: &SearchIndex,
        volumes: &[VolumeImage<'_>],
        meta: &[(&str, &str)],
    ) -> Result<()> {
        self.save_index_limited(
            index,
            volumes,
            meta,
            &[],
            &Kept::default(),
            &LeftOut::default(),
            MAX_DOOMED_KEYS,
        )
    }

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
            &LeftOut::default(),
            MAX_DOOMED_KEYS,
        )
    }

    pub fn save_index_keeping(
        &mut self,
        index: &SearchIndex,
        volumes: &[VolumeImage<'_>],
        meta: &[(&str, &str)],
        recovery: &[Condition],
        kept: &Kept<'_>,
        left_out: &LeftOut<'_>,
    ) -> Result<()> {
        self.save_index_limited(
            index,
            volumes,
            meta,
            recovery,
            kept,
            left_out,
            MAX_DOOMED_KEYS,
        )
    }

    #[allow(clippy::too_many_arguments)] // The whole save and what it leaves alone.
    fn save_index_limited(
        &mut self,
        index: &SearchIndex,
        volumes: &[VolumeImage<'_>],
        meta: &[(&str, &str)],
        recovery: &[Condition],
        kept: &Kept<'_>,
        left_out: &LeftOut<'_>,
        doomed_limit: usize,
    ) -> Result<()> {
        ensure!(
            index.rule() == self.rule,
            "the index and the store compare paths by different rules"
        );
        let expected = *kept;
        let kept = KeptKeys::of(self.rule, kept);
        let left_out = KeyRanges::of(self.rule, left_out.roots);
        ensure!(
            !kept.clash_with(&left_out),
            "a path cannot be both kept as stored and left out of the store"
        );
        let transaction = self.connection.transaction()?;
        check_kept(&transaction, &expected)?;
        let previous = match kept.roots.is_empty() {
            true => None,
            false => stored_hints(&transaction)?
                .map(|hints| {
                    Ok::<_, anyhow::Error>((hints, tally(&transaction, &kept.unkept_spans())?))
                })
                .transpose()?,
        };
        for (root, _, _) in &left_out.0 {
            delete_subtree_in(&transaction, self.rule, root)?;
        }
        let unstored = sync_entries(&transaction, index, &kept, &left_out, doomed_limit)?;
        sync_volumes(&transaction, volumes, &kept)?;
        let stored_recovery: Vec<Condition>;
        let recovery = if left_out.is_empty() {
            recovery
        } else {
            stored_recovery = recovery
                .iter()
                .filter(|condition| {
                    !condition
                        .path
                        .as_deref()
                        .is_some_and(|path| left_out.holds(&self.rule.key(path)))
                })
                .cloned()
                .collect();
            &stored_recovery
        };
        if kept.is_empty() {
            transaction.execute("DELETE FROM recovery", [])?;
            insert_recovery(&transaction, self.rule, recovery)?;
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
                        .is_some_and(|path| kept.holds(&self.rule.key(path)))
                })
                .cloned()
                .collect();
            insert_recovery(&transaction, self.rule, &recovery)?;
        }
        let hints = match previous {
            Some((hints, before)) => {
                let after = tally(&transaction, &kept.unkept_spans())?;
                let moved = |hint: usize, before: usize, after: usize| {
                    hint.checked_sub(before)
                        .and_then(|rest| rest.checked_add(after))
                        .unwrap_or(after)
                };
                Unstored {
                    entries: moved(hints.entries, before.entries, after.entries),
                    name_bytes: moved(hints.name_bytes, before.name_bytes, after.name_bytes),
                }
            }
            None => Unstored {
                entries: index.len().saturating_sub(unstored.entries),
                name_bytes: index.name_bytes().saturating_sub(unstored.name_bytes),
            },
        };
        let mut wanted: Vec<(&str, String)> = vec![
            (ENTRY_COUNT, hints.entries.to_string()),
            (NAME_BYTES, hints.name_bytes.to_string()),
        ];
        wanted.extend(meta.iter().map(|&(key, value)| (key, value.to_owned())));
        sync_meta(&transaction, &wanted)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn upsert_entries(&mut self, entries: &[Entry]) -> Result<()> {
        let transaction = self.connection.transaction()?;
        insert_entries(&transaction, self.rule, entries)?;
        transaction.commit()?;
        Ok(())
    }

    pub fn apply_changes(&mut self, upserts: &[Entry], removed_paths: &[String]) -> Result<()> {
        self.apply_checkpointed(upserts, removed_paths, &[], &[])
    }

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
            delete_subtree_in(&transaction, self.rule, path)?;
        }
        for path in recovery.rescanned {
            delete_recovery_subtree(&transaction, &self.rule.key(path))?;
        }
        insert_entries(&transaction, self.rule, upserts)?;
        {
            let mut forget = transaction.prepare_cached("DELETE FROM recovery WHERE key = ?1")?;
            for entry in upserts.iter().filter(|entry| !entry.is_dir) {
                forget.execute([self.rule.key(&entry.path)])?;
            }
        }
        insert_recovery(&transaction, self.rule, recovery.add)?;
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
}

fn check_kept(transaction: &Transaction<'_>, kept: &Kept<'_>) -> Result<()> {
    if kept.checkpoints.is_empty() && kept.absent.is_empty() {
        return Ok(());
    }
    let stored = read_checkpoints(transaction)?;
    for checkpoint in kept.checkpoints {
        if !stored.contains(checkpoint) {
            return Err(NotAsKept(format!(
                "{} is not saved at the journal position it was kept at",
                checkpoint.volume
            ))
            .into());
        }
    }
    if let Some(saved) = stored
        .iter()
        .find(|checkpoint| kept.absent.contains(&checkpoint.volume))
    {
        return Err(NotAsKept(format!("{} has a saved journal position", saved.volume)).into());
    }
    Ok(())
}

fn stored_hints(transaction: &Transaction<'_>) -> Result<Option<Unstored>> {
    let read = |key: &str| -> Result<Option<usize>> {
        let value: Option<String> = transaction
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?;
        Ok(value.and_then(|value| value.parse().ok()))
    };
    Ok(match (read(ENTRY_COUNT)?, read(NAME_BYTES)?) {
        (Some(entries), Some(name_bytes)) => Some(Unstored {
            entries,
            name_bytes,
        }),
        _ => None,
    })
}

#[cfg(test)]
mod tests;
