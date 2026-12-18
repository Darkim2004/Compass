use super::{node_name, table_bytes, Node, SearchIndex, Slot, Wide, DEAD, NONE};
use crate::fold;
use crate::postings::{Layout, Postings};
use crate::query::name_keys;
use std::collections::HashSet;
use std::fmt;
use std::mem::size_of;

const LENGTH_BUCKETS: usize = 10;

#[derive(Clone, Copy, Debug, Default)]
struct Usage {
    live: Option<usize>,
    occupied: usize,
    allocated: usize,
}

impl Usage {
    fn whole(bytes: usize, allocated: usize) -> Self {
        Self {
            live: Some(bytes),
            occupied: bytes,
            allocated,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Names {
    count: usize,
    bytes: usize,
    distinct: usize,
    distinct_bytes: usize,
}

impl Names {
    fn count<'a>(names: impl Iterator<Item = &'a str>) -> (Self, HashSet<&'a str>) {
        let mut counted = Self::default();
        let mut spellings = HashSet::new();
        for name in names {
            counted.count += 1;
            counted.bytes += name.len();
            if spellings.insert(name) {
                counted.distinct_bytes += name.len();
            }
        }
        counted.distinct = spellings.len();
        (counted, spellings)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Lists {
    lists: usize,
    postings: usize,
    bytes: usize,
}

#[derive(Debug, Default)]
pub struct Census {
    nodes: Usage,
    slots: Usage,
    arena: Usage,
    odd_names: Usage,
    children: Usage,
    file_ids: Usage,
    postings: Usage,
    pruned_nodes: usize,
    dead_slots: usize,
    arena_names: Names,
    spelling_table: usize,
    record_names: Names,
    folded_names: usize,
    folded_bytes: usize,
    live_postings: usize,
    dead_postings: usize,
    name_level_postings: usize,
    lengths: [Lists; LENGTH_BUCKETS],
    layout: Layout,
}

impl SearchIndex {
    pub fn census(&self) -> Census {
        let report = self.memory_report();
        let node = size_of::<Node>();
        let record = size_of::<Slot>() + size_of::<u32>();
        let wide = self.wide.len() * size_of::<(u32, Wide)>();
        let pruned_nodes = self
            .nodes
            .iter()
            .filter(|node| node.flags & DEAD != 0)
            .count();
        let (arena_names, _) = Names::count(
            self.nodes
                .iter()
                .filter(|node| node.flags & DEAD == 0)
                .map(|node| node_name(&self.names, node)),
        );
        let odd_names = self.odd_names.len() * size_of::<(u32, Box<str>)>()
            + self
                .odd_names
                .values()
                .map(|name| name.len())
                .sum::<usize>();
        let file_ids = self
            .volumes
            .iter()
            .map(|volume| volume.ids.len())
            .sum::<usize>();
        let mut census = Census {
            nodes: Usage {
                live: Some((self.nodes.len() - pruned_nodes) * node),
                occupied: self.nodes.len() * node,
                allocated: report.node_structs,
            },
            slots: Usage {
                live: Some(self.live * record + wide),
                occupied: self.slots.len() * record + wide,
                allocated: report.slot_structs,
            },
            arena: Usage {
                live: Some(arena_names.bytes),
                occupied: self.names.len(),
                allocated: self.names.capacity(),
            },
            odd_names: Usage::whole(odd_names, report.names - self.names.capacity()),
            children: Usage::whole(self.children.len() * size_of::<u32>(), report.children),
            file_ids: Usage::whole(file_ids * size_of::<u32>(), report.file_ids),
            pruned_nodes,
            dead_slots: self.slots.len() - self.live,
            arena_names,
            spelling_table: table_bytes(arena_names.distinct, size_of::<u32>()),
            ..Census::default()
        };
        self.count_record_names(&mut census);
        self.count_postings(&mut census, report.trigrams);
        census
    }

    fn count_record_names(&self, census: &mut Census) {
        let (record_names, spellings) = Names::count(
            (0..self.slots.len() as u32)
                .filter(|&slot| self.slots[slot as usize].node != NONE)
                .map(|slot| self.entry_name(slot)),
        );
        let folded: HashSet<String> = spellings.into_iter().map(fold).collect();
        census.record_names = record_names;
        census.folded_names = folded.len();
        census.folded_bytes = folded.iter().map(String::len).sum();
        census.name_level_postings = folded.iter().map(|name| name_keys(name).len()).sum();
    }

    fn count_postings(&self, census: &mut Census, allocated: usize) {
        let mut occupied = self.trigrams.len() * size_of::<(u64, Postings)>();
        for postings in self.trigrams.values() {
            let bytes = postings.used_bytes();
            occupied += bytes;
            let lists = &mut census.lengths[length_bucket(postings.len())];
            lists.lists += 1;
            lists.postings += postings.len();
            lists.bytes += bytes;
            census.layout.add(&postings.layout());
            let live = postings
                .iter()
                .filter(|&slot| self.slots[slot as usize].node != NONE)
                .count();
            census.live_postings += live;
            census.dead_postings += postings.len() - live;
        }
        census.postings = Usage {
            live: None,
            occupied,
            allocated,
        };
    }
}

fn length_bucket(length: usize) -> usize {
    let bits = (usize::BITS - length.leading_zeros()) as usize;
    (bits.saturating_sub(1) / 2).min(LENGTH_BUCKETS - 1)
}

fn mib(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn percent(part: usize, whole: usize) -> f64 {
    if whole == 0 {
        0.0
    } else {
        100.0 * part as f64 / whole as f64
    }
}

impl fmt::Display for Census {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            out,
            "{:<16} {:>9} {:>9} {:>9}",
            "MiB", "live", "occupied", "allocated"
        )?;
        for (label, usage) in [
            ("nodes", self.nodes),
            ("record slots", self.slots),
            ("name arena", self.arena),
            ("odd names", self.odd_names),
            ("child lookup", self.children),
            ("file ID lookup", self.file_ids),
            ("postings", self.postings),
        ] {
            let live = usage
                .live
                .map_or_else(|| "-".to_owned(), |live| format!("{:.2}", mib(live)));
            writeln!(
                out,
                "{label:<16} {live:>9} {:>9.2} {:>9.2}",
                mib(usage.occupied),
                mib(usage.allocated)
            )?;
        }
        writeln!(
            out,
            "dead: {} pruned nodes, {} freed slots, {} unreferenced arena bytes",
            self.pruned_nodes,
            self.dead_slots,
            self.arena.occupied - self.arena_names.bytes
        )?;
        let arena = &self.arena_names;
        let repeated = arena.bytes - arena.distinct_bytes;
        writeln!(
            out,
            "arena names (live nodes): {} using {} bytes; {} distinct spellings using {} bytes; \
             repeated {} bytes ({:.1}%), the payload sharing could save; a table of the distinct \
             spellings {:.2} MiB (final-snapshot estimate)",
            arena.count,
            arena.bytes,
            arena.distinct,
            arena.distinct_bytes,
            repeated,
            percent(repeated, arena.bytes),
            mib(self.spelling_table)
        )?;
        let records = &self.record_names;
        writeln!(
            out,
            "searchable names (live slots): {} using {} bytes; {} distinct spellings using {} \
             bytes; {} distinct folded using {} bytes",
            records.count,
            records.bytes,
            records.distinct,
            records.distinct_bytes,
            self.folded_names,
            self.folded_bytes
        )?;
        writeln!(
            out,
            "postings: {} to live slots, {} to freed slots; one ID per distinct folded name would \
             need {} ({:.1}% of the live ones; a count only, encoded size not measured)",
            self.live_postings,
            self.dead_postings,
            self.name_level_postings,
            percent(self.name_level_postings, self.live_postings)
        )?;
        writeln!(
            out,
            "{:<16} {:>9} {:>11} {:>9}",
            "list length", "lists", "postings", "MiB"
        )?;
        for (bucket, lists) in self.lengths.iter().enumerate() {
            let low = 1usize << (2 * bucket);
            let label = match bucket + 1 == LENGTH_BUCKETS {
                true => format!("{low}+"),
                false => format!("{low}-{}", (low << 2) - 1),
            };
            writeln!(
                out,
                "{label:<16} {:>9} {:>11} {:>9.2}",
                lists.lists,
                lists.postings,
                mib(lists.bytes)
            )?;
        }
        let layout = &self.layout;
        let blocks: usize = layout.widths.iter().sum();
        writeln!(
            out,
            "posting bytes {:.2} MiB: headers {:.2} MiB, packed gaps {:.2} MiB, exceptions \
             {:.2} MiB, unpacked tails {:.2} MiB, skip points {:.2} MiB",
            mib(layout.bytes()),
            mib(layout.header_bytes),
            mib(layout.packed_bytes),
            mib(layout.exception_bytes),
            mib(layout.tail_bytes),
            mib(layout.skip_bytes)
        )?;
        write!(
            out,
            "packed blocks: {blocks}, {} exceptions; by width:",
            layout.exceptions
        )?;
        for (width, &count) in layout.widths.iter().enumerate() {
            if count > 0 {
                write!(out, " {width}:{:.1}%", percent(count, blocks))?;
            }
        }
        writeln!(out)
    }
}

#[cfg(test)]
mod tests;
