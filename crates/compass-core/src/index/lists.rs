use super::{make_room, table_bytes};
use crate::postings::Postings;
use hashbrown::hash_map::DefaultHashBuilder;
use hashbrown::HashTable;
use std::hash::BuildHasher;
use std::mem::size_of;

#[derive(Default)]
pub(super) struct PostingLists {
    lists: Vec<(u64, Postings)>,
    places: HashTable<u32>,
    hasher: DefaultHashBuilder,
}

impl PostingLists {
    pub(super) fn len(&self) -> usize {
        self.lists.len()
    }

    pub(super) fn get(&self, key: u64) -> Option<&Postings> {
        let place = self.place(key)?;
        Some(&self.lists[place].1)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (u64, &Postings)> {
        self.lists.iter().map(|(key, postings)| (*key, postings))
    }

    pub(super) fn push(&mut self, key: u64, id: u32) {
        let place = self.place(key).unwrap_or_else(|| self.add(key));
        self.lists[place].1.push(id);
    }

    pub(super) fn renumber(&mut self, renumbered: impl Fn(u32) -> Option<u32>) {
        let before = self.lists.len();
        self.lists.retain_mut(|(_, postings)| {
            postings.renumber(&renumbered);
            postings.len() > 0
        });
        if self.lists.len() < before {
            self.places.clear();
            for place in 0..self.lists.len() {
                self.index(place);
            }
        }
    }

    pub(super) fn shrink_to_fit(&mut self) {
        self.lists.shrink_to_fit();
        for (_, postings) in &mut self.lists {
            postings.shrink_to_fit();
        }
        let (lists, hasher) = (&self.lists, &self.hasher);
        self.places
            .shrink_to_fit(|&place| hasher.hash_one(lists[place as usize].0));
    }

    pub(super) fn used_bytes(&self) -> usize {
        self.lists.len() * (size_of::<(u64, Postings)>() + size_of::<u32>())
    }

    pub(super) fn allocated_bytes(&self) -> usize {
        self.lists.capacity() * size_of::<(u64, Postings)>()
            + table_bytes(self.places.capacity(), size_of::<u32>())
    }

    fn place(&self, key: u64) -> Option<usize> {
        self.places
            .find(self.hasher.hash_one(key), |&place| {
                self.lists[place as usize].0 == key
            })
            .map(|&place| place as usize)
    }

    fn add(&mut self, key: u64) -> usize {
        let place = self.lists.len();
        make_room(&mut self.lists, 1);
        self.lists.push((key, Postings::default()));
        self.index(place);
        place
    }

    fn index(&mut self, place: usize) {
        let (lists, hasher) = (&self.lists, &self.hasher);
        let id = u32::try_from(place).expect("Compass index supports fewer than 2^32 trigrams");
        self.places
            .insert_unique(hasher.hash_one(lists[place].0), id, |&place| {
                hasher.hash_one(lists[place as usize].0)
            });
    }
}

#[cfg(test)]
mod tests;
