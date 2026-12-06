use std::path::Path as FsPath;

use anyhow::{anyhow, ensure, Context, Result};
use rusqlite::{params, Connection, OpenFlags};

use crate::path::{descendant_key_range, path_identity_key};

use super::rows::{delete_subtree_in, read_checkpoints, write_meta};
use super::{ExportedVolume, Store, SCHEMA_VERSION};

impl Store {
    pub fn export_volume(
        &mut self,
        volume: &str,
        roots: &[String],
        meta: &[(&str, &str)],
        path: &FsPath,
    ) -> Result<()> {
        ensure!(!path.exists(), "{} exists already", path.to_string_lossy());
        {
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

    pub fn import_volume(
        &mut self,
        path: &FsPath,
        roots: &[String],
        meta: &[(&str, &str)],
    ) -> Result<()> {
        self.import_volume_on(path, roots, meta, None)
    }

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
}

fn is_drive_letter_key(volume: &str) -> bool {
    let bytes = volume.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

#[cfg(test)]
mod tests;
