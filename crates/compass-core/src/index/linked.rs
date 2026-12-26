use super::{SearchIndex, NONE, NO_FILE};
use crate::{attribute, Entry};
use hashbrown::HashMap;

impl SearchIndex {
    pub fn outdated_names<'e>(&self, read: impl Iterator<Item = &'e Entry>) -> Vec<String> {
        let linked = read.filter(|entry| entry.linked && entry.inode != NO_FILE);
        let read: HashMap<u64, &Entry> = linked.map(|entry| (entry.inode, entry)).collect();
        if read.is_empty() || !self.keeps_inodes() {
            return Vec::new();
        }
        let mut chain = Vec::new();
        (0..)
            .zip(&self.nodes)
            .filter(|(_, node)| node.file != NO_FILE && node.slot != NONE)
            .filter(|(_, node)| {
                read.get(&node.file)
                    .is_some_and(|entry| !self.says(node.slot, entry))
            })
            .map(|(id, _)| {
                let mut path = String::new();
                self.write_path(id, &mut path, &mut chain);
                path
            })
            .collect()
    }

    // Only what every name of a file has in common: whether it is hidden depends on the name.
    fn says(&self, slot: u32, read: &Entry) -> bool {
        let row = &self.slots[slot as usize];
        self.decode(slot, row.size, |wide| wide.size) == read.size
            && self.decode(slot, row.modified, |wide| wide.modified) == read.modified
            && (row.attributes ^ read.attributes) & attribute::READONLY == 0
    }
}

#[cfg(test)]
mod tests;
