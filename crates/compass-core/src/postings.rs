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
mod tests {
    use super::*;

    fn list(ids: &[u32]) -> Postings {
        let mut postings = Postings::default();
        for &id in ids {
            postings.push(id);
        }
        postings
    }

    #[test]
    fn ids_round_trip_across_every_delta_width() {
        let ids = [0, 1, 2, 130, 20_000, 3_000_000, u32::MAX - 1];
        let postings = list(&ids);
        assert_eq!(postings.iter().collect::<Vec<_>>(), ids);
        assert_eq!(postings.len(), ids.len());
        // Small gaps take one byte each.
        assert_eq!(list(&[5, 6, 7, 8]).bytes.len(), 4);
    }

    #[test]
    fn seeking_jumps_blocks_and_finds_the_next_id() {
        let ids: Vec<u32> = (0..1_000).map(|i| i * 3 + 7).collect();
        let postings = list(&ids);
        assert_eq!(postings.skips.len(), (1_000 - 1) / BLOCK as usize);
        let mut cursor = postings.iter();
        assert_eq!(cursor.seek(0), Some(7));
        assert_eq!(cursor.seek(7), Some(7));
        assert_eq!(cursor.seek(8), Some(10));
        assert_eq!(cursor.seek(1_500), Some(1_501));
        assert_eq!(cursor.seek(1_501), Some(1_501));
        assert_eq!(cursor.seek(2_000), Some(2_002));
        assert_eq!(cursor.seek(3_004), Some(3_004));
        assert_eq!(cursor.seek(3_005), None);
        for target in [0, 64 * 3 + 7, 64 * 3 + 8, 2_998] {
            let expected = ids.iter().copied().find(|&id| id >= target);
            assert_eq!(postings.iter().seek(target), expected, "seek({target})");
        }
    }

    #[test]
    fn intersection_keeps_ids_present_in_every_list() {
        let a = list(&[1, 3, 5, 7, 9, 200]);
        let b = list(&[3, 4, 5, 200, 300]);
        let c = list(&[0, 3, 5, 6, 200]);
        assert_eq!(Postings::intersect(&mut [&a, &b, &c], 0), vec![3, 5, 200]);
        assert!(Postings::intersect(&mut [&a, &list(&[2])], 0).is_empty());
        assert!(Postings::intersect(&mut [], 0).is_empty());
        // Long lists are intersected by seeking.
        let evens = list(&(0..10_000).map(|i| i * 2).collect::<Vec<_>>());
        let threes = list(&(0..7_000).map(|i| i * 3).collect::<Vec<_>>());
        let expected: Vec<u32> = (0..3_334).map(|i| i * 6).collect();
        assert_eq!(Postings::intersect(&mut [&evens, &threes], 0), expected);
        // With enough candidates already, later lists are skipped.
        assert_eq!(
            Postings::intersect(&mut [&a, &b], 10),
            vec![3, 4, 5, 200, 300]
        );
    }
}
