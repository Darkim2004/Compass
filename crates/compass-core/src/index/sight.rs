use super::{SearchIndex, DIRECTORY, NONE};
use crate::{Account, Reach};

const CLOSED: u8 = 1 << 0;
const UNLISTED: u8 = 1 << 1;
const ROOT: u8 = 1 << 2;
const NAMED: u8 = 1 << 3;

// What leads to a root from outside the index: whether every folder above it can be passed, and the last one listed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Way {
    pub root: String,
    pub reach: Reach,
}

// What one account may see of one state of the index.
pub struct Sight(Vec<u8>);

impl SearchIndex {
    pub fn sight(&self, account: &Account, ways: &[Way]) -> Sight {
        let mut marks = vec![0; self.nodes.len()];
        for (&slot, access) in &self.limited {
            let reach = access.reach(account);
            let mark = &mut marks[self.slots[slot as usize].node as usize];
            if !reach.pass {
                *mark |= CLOSED;
            } else if !reach.list {
                *mark |= UNLISTED;
            }
        }
        for way in ways {
            let Some(node) = self.find_node(&way.root).filter(|&node| node != NONE) else {
                continue;
            };
            let mark = &mut marks[node as usize];
            *mark |= ROOT;
            if way.reach.list {
                *mark |= NAMED;
            }
            if !way.reach.pass {
                *mark |= CLOSED;
            }
        }
        Sight(marks)
    }

    pub fn shows_path(&self, path: &str, sight: &Sight) -> bool {
        let node = self.find_node(path).filter(|&node| node != NONE);
        match node.filter(|&node| self.nodes[node as usize].slot != NONE) {
            Some(node) => self.shows(node, sight) || self.lists(node, sight),
            None => self
                .parent_of(path)
                .is_some_and(|folder| self.lists(folder, sight)),
        }
    }

    fn parent_of(&self, path: &str) -> Option<u32> {
        let path = path.trim_end_matches(self.rule.separators());
        let (parent, _) = path.rsplit_once(self.rule.separators())?;
        self.find_node(parent).filter(|&node| node != NONE)
    }

    #[inline(never)]
    pub(super) fn shows(&self, node: u32, sight: &Sight) -> bool {
        let mark = sight.0[node as usize];
        if mark & ROOT != 0 {
            return mark & NAMED != 0;
        }
        let parent = self.nodes[node as usize].parent;
        parent != NONE && self.lists(parent, sight)
    }

    // Whether the names in the folder are shown: up to the innermost root, whose way says the rest.
    fn lists(&self, folder: u32, sight: &Sight) -> bool {
        let mut barring = CLOSED | UNLISTED;
        let mut node = folder;
        while node != NONE {
            let record = &self.nodes[node as usize];
            let mark = sight.0[node as usize];
            let is_folder = record.slot != NONE && record.flags & DIRECTORY != 0;
            if !is_folder || mark & barring != 0 {
                return false;
            }
            if mark & ROOT != 0 {
                return true;
            }
            barring = CLOSED;
            node = record.parent;
        }
        false
    }
}

#[cfg(test)]
mod tests;
