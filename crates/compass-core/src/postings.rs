//! Compressed posting lists: sorted entry slot IDs stored as deltas.

/// Postings per block; each block after the first starts at a skip point.
const BLOCK: u32 = 64;

/// Increasing slot IDs, each stored as the variable-length (7 bits per
/// byte) difference from the previous one. Trigram lists of common
/// trigrams have small gaps, so a list costs about 1.5 bytes per ID instead
/// of 4. IDs are only ever appended in increasing order: removed slots stay
/// listed until compaction rebuilds every list, and readers skip them.
///
/// Every `BLOCK` postings a skip point records where the next block starts
/// and the ID before it, so an intersection can jump over most of a long
/// list instead of decoding it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Postings {
    bytes: Vec<u8>,
    /// `(byte offset of a block, ID preceding it)`.
    skips: Vec<(u32, u32)>,
    last: u32,
    len: u32,
}

impl Postings {
    /// Append `id`, which must be greater than every ID already listed.
    pub(crate) fn push(&mut self, id: u32) {
        debug_assert!(self.len == 0 || id > self.last, "posting IDs must increase");
        // `BLOCK` is a power of two.
        if self.len > 0 && self.len & (BLOCK - 1) == 0 {
            let offset = u32::try_from(self.bytes.len()).expect("posting list exceeds 4 GiB");
            self.skips.push((offset, self.last));
        }
        let mut delta = id - if self.len == 0 { 0 } else { self.last };
        while delta >= 0x80 {
            self.bytes.push((delta as u8) | 0x80);
            delta >>= 7;
        }
        self.bytes.push(delta as u8);
        self.last = id;
        self.len += 1;
    }

    pub(crate) fn len(&self) -> usize {
        self.len as usize
    }

    pub(crate) fn iter(&self) -> Cursor<'_> {
        Cursor {
            list: self,
            position: 0,
            last: 0,
            current: None,
            skip: 0,
        }
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.bytes.capacity() + self.skips.capacity() * std::mem::size_of::<(u32, u32)>()
    }

    pub(crate) fn shrink_to_fit(&mut self) {
        self.bytes.shrink_to_fit();
        self.skips.shrink_to_fit();
    }

    /// IDs present in every list, in increasing order, starting from the
    /// shortest list. Once no more than `enough` candidates are left the
    /// remaining lists are not consulted, so the result is then a superset:
    /// callers that verify each candidate anyway save the work.
    pub(crate) fn intersect(lists: &mut [&Postings], enough: usize) -> Vec<u32> {
        lists.sort_by_key(|list| list.len());
        let Some((first, rest)) = lists.split_first() else {
            return Vec::new();
        };
        let mut candidates: Vec<u32> = first.iter().collect();
        for list in rest {
            if candidates.len() <= enough {
                break;
            }
            let mut cursor = list.iter();
            candidates.retain(|&candidate| cursor.seek(candidate) == Some(candidate));
        }
        candidates
    }
}

/// Reads a posting list in order, either one ID at a time or by seeking.
pub(crate) struct Cursor<'a> {
    list: &'a Postings,
    position: usize,
    /// The last decoded ID: the base of the next delta.
    last: u32,
    /// The ID `seek` stopped at, which it returns again for lower targets.
    current: Option<u32>,
    /// The first skip point not yet passed.
    skip: usize,
}

impl Cursor<'_> {
    fn decode(&mut self) -> Option<u32> {
        let bytes = &self.list.bytes;
        if self.position >= bytes.len() {
            return None;
        }
        let mut delta = 0u32;
        let mut shift = 0;
        loop {
            let byte = bytes[self.position];
            self.position += 1;
            delta |= u32::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                break;
            }
            shift += 7;
        }
        // The first delta is the ID itself, and `last` starts at zero.
        self.last += delta;
        Some(self.last)
    }

    /// The smallest listed ID at least `target`. Targets must not decrease
    /// between calls.
    pub(crate) fn seek(&mut self, target: u32) -> Option<u32> {
        if let Some(current) = self.current {
            if current >= target {
                return Some(current);
            }
        }
        let skips = &self.list.skips[self.skip..];
        let passed = skips.partition_point(|&(_, before)| before < target);
        if passed > 0 {
            let (offset, before) = skips[passed - 1];
            if offset as usize > self.position {
                self.position = offset as usize;
                self.last = before;
            }
            self.skip += passed;
        }
        loop {
            let id = self.decode()?;
            if id >= target {
                self.current = Some(id);
                return Some(id);
            }
        }
    }
}

impl Iterator for Cursor<'_> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        self.current = None;
        self.decode()
    }
}

#[cfg(test)]
mod tests;
