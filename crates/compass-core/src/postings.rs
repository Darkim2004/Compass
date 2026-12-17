const BLOCK: u32 = 64;

#[derive(Clone, Debug, Default)]
pub(crate) struct Postings {
    bytes: Vec<u8>,
    skips: Vec<(u32, u32)>,
    last: u32,
    len: u32,
}

impl Postings {
    pub(crate) fn push(&mut self, id: u32) {
        debug_assert!(self.len == 0 || id > self.last, "posting IDs must increase");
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

    pub(crate) fn used_bytes(&self) -> usize {
        self.bytes.len() + self.skips.len() * std::mem::size_of::<(u32, u32)>()
    }

    pub(crate) fn delta_widths(&self) -> [usize; 5] {
        let mut widths = [0; 5];
        let mut width = 0;
        for &byte in &self.bytes {
            width += 1;
            if byte & 0x80 == 0 {
                widths[width - 1] += 1;
                width = 0;
            }
        }
        widths
    }

    pub(crate) fn renumber(&mut self, mut renumbered: impl FnMut(u32) -> Option<u32>) {
        let mut kept = Self {
            bytes: Vec::with_capacity(self.bytes.len()),
            skips: Vec::with_capacity(self.skips.len()),
            ..Self::default()
        };
        for id in self.iter().filter_map(&mut renumbered) {
            kept.push(id);
        }
        *self = kept;
    }

    pub(crate) fn shrink_to_fit(&mut self) {
        self.bytes.shrink_to_fit();
        self.skips.shrink_to_fit();
    }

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

pub(crate) struct Cursor<'a> {
    list: &'a Postings,
    position: usize,
    last: u32,
    current: Option<u32>,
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
        self.last += delta;
        Some(self.last)
    }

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
