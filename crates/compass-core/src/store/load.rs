use anyhow::Result;
use rusqlite::{params, Rows};

use crate::index::SearchIndex;
use crate::model::Entry;
use crate::path::descendant_key_range;

use super::rows::{ENTRY_COUNT, NAME_BYTES};
use super::Store;

const LOAD_CHECK_INTERVAL: usize = 4096;

impl Store {
    pub fn load_entries(&self) -> Result<Vec<Entry>> {
        let mut entries = Vec::new();
        self.for_each_entry(|entry| {
            entries.push(entry);
            true
        })?;
        Ok(entries)
    }

    pub fn load_index(&self) -> Result<SearchIndex> {
        Ok(self
            .load_index_while(|| true)?
            .expect("an unconditional load is never cancelled"))
    }

    pub fn load_index_while(
        &self,
        mut keep_going: impl FnMut() -> bool,
    ) -> Result<Option<SearchIndex>> {
        let mut index = SearchIndex::with_rule(self.rule);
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

    pub fn load_index_under_while(
        &self,
        roots: &[String],
        mut admit: impl FnMut(&Entry) -> bool,
        mut keep_going: impl FnMut() -> bool,
    ) -> Result<Option<SearchIndex>> {
        let mut index = SearchIndex::with_rule(self.rule);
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

    fn for_each_entry(&self, mut visit: impl FnMut(Entry) -> bool) -> Result<bool> {
        let mut statement = self.connection.prepare(
            "SELECT path, name, size, created, modified, is_dir, attributes FROM entries ORDER BY key",
        )?;
        let rows = statement.query([])?;
        visit_entries(rows, &mut visit)
    }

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
            let key = self.rule.key(root);
            let (lower, upper) = descendant_key_range(&key);
            let rows = statement.query(params![key, lower, upper])?;
            if !visit_entries(rows, &mut visit)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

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
            access: crate::Access::Unknown,
            inode: 0,
            linked: false,
        });
        if !wanted {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests;
