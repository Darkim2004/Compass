const BLOCK: u32 = 64;
const BLOCK_LEN: usize = BLOCK as usize;
const HEADER: usize = 2;
const WIDTHS: usize = 33;

#[derive(Clone, Debug, Default)]
pub(crate) struct Postings {
    bytes: Vec<u8>,
    skips: Vec<(u32, u32)>,
    last: u32,
    len: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    pub(crate) widths: [usize; WIDTHS],
    pub(crate) exceptions: usize,
    pub(crate) header_bytes: usize,
    pub(crate) packed_bytes: usize,
    pub(crate) exception_bytes: usize,
    pub(crate) tail_bytes: usize,
    pub(crate) skip_bytes: usize,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            widths: [0; WIDTHS],
            exceptions: 0,
            header_bytes: 0,
            packed_bytes: 0,
            exception_bytes: 0,
            tail_bytes: 0,
            skip_bytes: 0,
        }
    }
}

impl Layout {
    pub(crate) fn add(&mut self, other: &Layout) {
        for (total, count) in self.widths.iter_mut().zip(other.widths) {
            *total += count;
        }
        self.exceptions += other.exceptions;
        self.header_bytes += other.header_bytes;
        self.packed_bytes += other.packed_bytes;
        self.exception_bytes += other.exception_bytes;
        self.tail_bytes += other.tail_bytes;
        self.skip_bytes += other.skip_bytes;
    }

    pub(crate) fn bytes(&self) -> usize {
        self.header_bytes
            + self.packed_bytes
            + self.exception_bytes
            + self.tail_bytes
            + self.skip_bytes
    }
}

impl Postings {
    pub(crate) fn push(&mut self, id: u32) {
        debug_assert!(self.len == 0 || id > self.last, "posting IDs must increase");
        let gap = self.gap(id);
        write_varint(&mut self.bytes, gap);
        if self.len.is_multiple_of(BLOCK) {
            self.seal();
        }
    }

    fn gap(&mut self, id: u32) -> u32 {
        if self.len > 0 && self.len.is_multiple_of(BLOCK) {
            let offset = u32::try_from(self.bytes.len()).expect("posting list exceeds 4 GiB");
            self.skips.push((offset, self.last));
        }
        let gap = match self.len {
            0 => id,
            _ => id - self.last - 1,
        };
        self.last = id;
        self.len += 1;
        gap
    }

    fn seal(&mut self) {
        let start = self.block_offset(self.skips.len());
        let mut gaps = [0u32; BLOCK_LEN];
        let mut position = start;
        for gap in &mut gaps {
            *gap = read_varint(&self.bytes, &mut position);
        }
        self.bytes.truncate(start);
        pack_block(&gaps, &mut self.bytes);
    }

    fn block_offset(&self, block: usize) -> usize {
        match block {
            0 => 0,
            _ => self.skips[block - 1].0 as usize,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.len as usize
    }

    pub(crate) fn iter(&self) -> Cursor<'_> {
        Cursor {
            list: self,
            next_block: 0,
            next_offset: 0,
            base: u32::MAX,
            buffer: [0; BLOCK_LEN],
            filled: 0,
            index: 0,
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

    pub(crate) fn layout(&self) -> Layout {
        let packed = self.len() / BLOCK_LEN;
        let mut layout = Layout {
            skip_bytes: self.skips.len() * std::mem::size_of::<(u32, u32)>(),
            ..Layout::default()
        };
        for block in 0..packed {
            let start = self.block_offset(block);
            let end = match block + 1 == packed && self.len().is_multiple_of(BLOCK_LEN) {
                true => self.bytes.len(),
                false => self.block_offset(block + 1),
            };
            let width = usize::from(self.bytes[start]);
            let packed_bytes = BLOCK_LEN / 8 * width;
            layout.widths[width] += 1;
            layout.exceptions += usize::from(self.bytes[start + 1]);
            layout.header_bytes += HEADER;
            layout.packed_bytes += packed_bytes;
            layout.exception_bytes += end - start - HEADER - packed_bytes;
        }
        if !self.len().is_multiple_of(BLOCK_LEN) {
            layout.tail_bytes = self.bytes.len() - self.block_offset(packed);
        }
        layout
    }

    pub(crate) fn renumber(&mut self, mut renumbered: impl FnMut(u32) -> Option<u32>) {
        let mut kept = Self {
            bytes: Vec::with_capacity(self.bytes.len()),
            skips: Vec::with_capacity(self.skips.len()),
            ..Self::default()
        };
        let mut gaps = [0u32; BLOCK_LEN];
        self.iter().filter_map(&mut renumbered).for_each(|id| {
            let at = kept.len() % BLOCK_LEN;
            gaps[at] = kept.gap(id);
            if at == BLOCK_LEN - 1 {
                pack_block(&gaps, &mut kept.bytes);
            }
        });
        for &gap in &gaps[..kept.len() % BLOCK_LEN] {
            write_varint(&mut kept.bytes, gap);
        }
        *self = kept;
    }

    pub(crate) fn ids(&self) -> Vec<u32> {
        let mut ids = Vec::with_capacity(self.len());
        self.iter().for_each(|id| ids.push(id));
        ids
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
        let mut candidates = first.ids();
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

fn bits(value: u32) -> usize {
    (u32::BITS - value.leading_zeros()) as usize
}

fn write_varint(bytes: &mut Vec<u8>, mut value: u32) {
    while value >= 0x80 {
        bytes.push((value as u8) | 0x80);
        value >>= 7;
    }
    bytes.push(value as u8);
}

fn read_varint(bytes: &[u8], position: &mut usize) -> u32 {
    let mut value = 0u32;
    let mut shift = 0;
    loop {
        let byte = bytes[*position];
        *position += 1;
        value |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return value;
        }
        shift += 7;
    }
}

fn best_width(histogram: &[usize; WIDTHS]) -> (usize, usize) {
    let widest = histogram.iter().rposition(|&count| count > 0).unwrap_or(0);
    let mut longer = [0usize; WIDTHS + 28];
    for width in (0..widest).rev() {
        longer[width] = longer[width + 1] + histogram[width + 1];
    }
    let cost = |width: usize| {
        let high_bytes: usize = (7..32).step_by(7).map(|extra| longer[width + extra]).sum();
        BLOCK_LEN / 8 * width + 2 * longer[width] + high_bytes
    };
    let width = (0..=widest).min_by_key(|&width| cost(width)).unwrap_or(0);
    (width, longer[width])
}

fn pack_block(gaps: &[u32; BLOCK_LEN], bytes: &mut Vec<u8>) {
    if gaps.iter().fold(0, |any, &gap| any | gap) == 0 {
        bytes.extend_from_slice(&[0; HEADER]);
        return;
    }
    let mut histogram = [0usize; WIDTHS];
    for &gap in gaps {
        histogram[bits(gap)] += 1;
    }
    let (width, exceptions) = best_width(&histogram);
    bytes.push(width as u8);
    bytes.push(exceptions as u8);
    pack(gaps, width, bytes);
    if exceptions == 0 {
        return;
    }
    for (chunk, gaps) in gaps.as_chunks::<64>().0.iter().enumerate() {
        let mut wide = 0u64;
        for (position, &gap) in gaps.iter().enumerate() {
            wide |= u64::from(u64::from(gap) >= 1 << width) << position;
        }
        while wide != 0 {
            let position = wide.trailing_zeros() as usize;
            wide &= wide - 1;
            bytes.push((chunk * 64 + position) as u8);
            write_varint(bytes, gaps[position] >> width);
        }
    }
}

macro_rules! by_width {
    ($width:expr, $function:ident $arguments:tt) => {
        by_width!($width, $function $arguments;
            0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32)
    };
    ($width:expr, $function:ident $arguments:tt; $($each:literal)*) => {
        match $width {
            $($each => $function::<$each> $arguments,)*
            _ => unreachable!("a posting block is at most 32 bits wide"),
        }
    };
}

fn pack(values: &[u32; BLOCK_LEN], width: usize, bytes: &mut Vec<u8>) {
    by_width!(width, pack_width(values, bytes))
}

fn pack_width<const WIDTH: usize>(values: &[u32; BLOCK_LEN], bytes: &mut Vec<u8>) {
    let mut words = [0u64; BLOCK_LEN / 2];
    let mask = (1u64 << WIDTH) - 1;
    for (index, &value) in values.iter().enumerate() {
        let bit = index * WIDTH;
        let (word, shift) = (bit / 64, bit % 64);
        let value = u64::from(value) & mask;
        words[word] |= value << shift;
        if shift + WIDTH > 64 {
            words[word + 1] |= value >> (64 - shift);
        }
    }
    for word in &words[..BLOCK_LEN * WIDTH / 64] {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
}

fn unpack(bytes: &[u8], width: usize, values: &mut [u32; BLOCK_LEN]) {
    by_width!(width, unpack_width(bytes, values))
}

fn unpack_width<const WIDTH: usize>(bytes: &[u8], values: &mut [u32; BLOCK_LEN]) {
    let mut words = [0u64; BLOCK_LEN / 2];
    let used = BLOCK_LEN * WIDTH / 64;
    for (word, chunk) in words[..used].iter_mut().zip(bytes.as_chunks::<8>().0) {
        *word = u64::from_le_bytes(*chunk);
    }
    let mask = (1u64 << WIDTH) - 1;
    for (index, value) in values.iter_mut().enumerate() {
        let bit = index * WIDTH;
        let (word, shift) = (bit / 64, bit % 64);
        let mut bits = words[word] >> shift;
        if shift + WIDTH > 64 {
            bits |= words[word + 1] << (64 - shift);
        }
        *value = (bits & mask) as u32;
    }
}

pub(crate) struct Cursor<'a> {
    list: &'a Postings,
    next_block: usize,
    next_offset: usize,
    base: u32,
    buffer: [u32; BLOCK_LEN],
    filled: usize,
    index: usize,
    current: Option<u32>,
    skip: usize,
}

impl Cursor<'_> {
    #[inline(never)]
    fn load(&mut self) -> bool {
        let first = self.next_block * BLOCK_LEN;
        let len = self.list.len();
        if first >= len {
            return false;
        }
        let count = BLOCK_LEN.min(len - first);
        self.next_offset = match count {
            BLOCK_LEN => self.unpack_block(),
            _ => self.read_tail(count),
        };
        self.next_block += 1;
        self.filled = count;
        self.index = 0;
        true
    }

    fn unpack_block(&mut self) -> usize {
        let bytes = &self.list.bytes;
        let mut position = self.next_offset;
        let width = usize::from(bytes[position]);
        let exceptions = usize::from(bytes[position + 1]);
        position += HEADER;
        if width == 0 && exceptions == 0 {
            for (id, step) in self.buffer.iter_mut().zip(1..) {
                *id = self.base.wrapping_add(step);
            }
            self.base = self.buffer[BLOCK_LEN - 1];
            return position;
        }
        unpack(&bytes[position..], width, &mut self.buffer);
        position += BLOCK_LEN / 8 * width;
        for _ in 0..exceptions {
            let at = usize::from(bytes[position]);
            position += 1;
            let high = u64::from(read_varint(bytes, &mut position));
            self.buffer[at] |= (high << width) as u32;
        }
        self.accumulate(BLOCK_LEN);
        position
    }

    fn read_tail(&mut self, count: usize) -> usize {
        let bytes = &self.list.bytes;
        let mut position = self.next_offset;
        for gap in &mut self.buffer[..count] {
            *gap = read_varint(bytes, &mut position);
        }
        self.accumulate(count);
        position
    }

    fn accumulate(&mut self, count: usize) {
        let mut previous = self.base;
        for value in &mut self.buffer[..count] {
            previous = previous.wrapping_add(1).wrapping_add(*value);
            *value = previous;
        }
        self.base = previous;
    }

    #[inline]
    fn advance(&mut self) -> Option<u32> {
        if self.index == self.filled && !self.load() {
            return None;
        }
        let id = self.buffer[self.index];
        self.index += 1;
        Some(id)
    }

    pub(crate) fn seek(&mut self, target: u32) -> Option<u32> {
        if let Some(current) = self.current {
            if current >= target {
                return Some(current);
            }
        }
        if self.index == self.filled || self.buffer[self.filled - 1] < target {
            self.skip_blocks_before(target);
        }
        loop {
            let id = self.advance()?;
            if id >= target {
                self.current = Some(id);
                return Some(id);
            }
        }
    }

    fn skip_blocks_before(&mut self, target: u32) {
        let skips = &self.list.skips[self.skip..];
        let passed = skips.partition_point(|&(_, before)| before < target);
        if passed == 0 {
            return;
        }
        let block = self.skip + passed;
        if block >= self.next_block {
            let (offset, before) = self.list.skips[block - 1];
            self.next_block = block;
            self.next_offset = offset as usize;
            self.base = before;
            self.filled = 0;
            self.index = 0;
        }
        self.skip += passed;
    }
}

impl Iterator for Cursor<'_> {
    type Item = u32;

    #[inline]
    fn next(&mut self) -> Option<u32> {
        self.current = None;
        self.advance()
    }

    fn fold<B, F: FnMut(B, u32) -> B>(mut self, init: B, mut f: F) -> B {
        let mut accumulated = init;
        loop {
            for &id in &self.buffer[self.index..self.filled] {
                accumulated = f(accumulated, id);
            }
            if !self.load() {
                return accumulated;
            }
        }
    }
}

#[cfg(test)]
mod tests;
