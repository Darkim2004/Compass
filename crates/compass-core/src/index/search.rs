use super::{SearchIndex, DIRECTORY, NONE, UNKNOWN_SIZE, UNKNOWN_TIME};
use crate::matcher::{extension_of, NameMatcher, Required};
use crate::postings::Postings;
use crate::rank::{unix_now, Match, Ranking};
use crate::{
    build_glob, compare_names, contains_glob_meta, fold, fold_eq, is_under, normalize_extensions,
    normalize_path, parse_attribute_filter, parse_date_filter, parse_kind, parse_size_filter,
    trigram_keys, validate_query, Entry, EntryKind, PathFilter, SearchRequest,
};
use anyhow::Result;

const ENOUGH_CANDIDATES: usize = 32;

impl SearchIndex {
    pub fn search(&self, request: &SearchRequest) -> Result<Vec<Entry>> {
        validate_query(request)?;
        let kind = parse_kind(&request.kind)?;
        let size = request.size.as_deref().map(parse_size_filter).transpose()?;
        let created = request
            .created
            .as_deref()
            .map(parse_date_filter)
            .transpose()?;
        let modified = request
            .modified
            .as_deref()
            .map(parse_date_filter)
            .transpose()?;
        let attribute_filters = request
            .attributes
            .iter()
            .map(|value| parse_attribute_filter(value))
            .collect::<Result<Vec<_>>>()?;
        let extensions = normalize_extensions(&request.extensions, request.case_sensitive);
        let path_filter = request
            .path
            .as_deref()
            .map(|pattern| -> Result<PathFilter> {
                let pattern = normalize_path(pattern);
                if contains_glob_meta(&pattern) {
                    Ok(PathFilter::Glob(build_glob(
                        &pattern,
                        request.case_sensitive,
                    )?))
                } else {
                    let pattern = if request.case_sensitive {
                        pattern
                    } else {
                        fold(&pattern)
                    };
                    Ok(PathFilter::Substring(pattern))
                }
            })
            .transpose()?;
        let under = request.under.as_deref();
        let hidden: Vec<u32> = self
            .hidden
            .iter()
            .filter_map(|path| self.find_node(path))
            .collect();
        let under_node = match under {
            Some(root) if !request.case_sensitive => match self.find_node(root) {
                Some(node) => Some(node),
                None => return Ok(Vec::new()),
            },
            _ => None,
        };
        let under_text = under.filter(|_| request.case_sensitive);

        let (matcher, required) = NameMatcher::compile(request)?;
        let admitted = matcher.as_fuzzy().and_then(|fuzzy| fuzzy.stem_filter());

        let candidates = if let Some(fuzzy) = matcher.as_fuzzy() {
            self.fuzzy_candidates(&fuzzy.folded_query(), fuzzy.max_edits())
        } else if let Some(fuzzy) = matcher.tolerance() {
            self.fuzzy_candidates(&fuzzy.folded_query(), fuzzy.max_edits())
                .and_then(|near| {
                    let contained = self.required_candidates(&required)?;
                    Some(merge_sorted(&contained, &near))
                })
        } else {
            self.required_candidates(&required)
        };
        let candidates = match candidates {
            None if !extensions.is_empty() => {
                self.required_candidates(&Required::extensions(&extensions))
            }
            other => other,
        };
        let mut listed;
        let mut every;
        let candidates: &mut dyn Iterator<Item = u32> = match &candidates {
            Some(list) => {
                listed = list.iter().copied();
                &mut listed
            }
            None => {
                every = 0..self.slots.len() as u32;
                &mut every
            }
        };

        let stop_at = if request.fuzzy || request.rank {
            None
        } else {
            request.limit
        };
        let mut ranking = request
            .rank
            .then(|| Ranking::new(&matcher, request.limit, unix_now()));
        let mut path = String::new();
        let mut scratch = String::new();
        let mut chain = Vec::new();
        let mut matched: Vec<(u32, usize)> = Vec::new();
        for id in candidates {
            if stop_at.is_some_and(|limit| matched.len() >= limit) {
                break;
            }
            if let Some(filter) = &admitted {
                if !filter.admits(self.signatures[id as usize]) {
                    continue;
                }
            }
            let slot = self.slots[id as usize];
            if slot.node == NONE {
                continue;
            }
            if hidden.iter().any(|&root| self.is_within(slot.node, root)) {
                continue;
            }
            let is_dir = self.nodes[slot.node as usize].flags & DIRECTORY != 0;
            if let Some(kind) = kind {
                if (kind == EntryKind::Directory) != is_dir {
                    continue;
                }
            }
            if let Some(filter) = size {
                if slot.size == UNKNOWN_SIZE || !filter.matches(slot.size as f64) {
                    continue;
                }
            }
            if let Some(filter) = created {
                if slot.created == UNKNOWN_TIME || !filter.matches(slot.created) {
                    continue;
                }
            }
            if let Some(filter) = modified {
                if slot.modified == UNKNOWN_TIME || !filter.matches(slot.modified) {
                    continue;
                }
            }
            if let Some(root) = under_node {
                if !self.is_within(slot.node, root) {
                    continue;
                }
            }
            let name = self.entry_name(id);
            if !attribute_filters
                .iter()
                .all(|filter| filter.matches(slot.attributes, is_dir, name))
            {
                continue;
            }
            if !extensions.is_empty() {
                let extension = extension_of(name);
                let allowed = |allowed: &String| {
                    if request.case_sensitive {
                        allowed == extension
                    } else {
                        fold_eq(allowed, extension)
                    }
                };
                if !extensions.iter().any(allowed) {
                    continue;
                }
            }
            let signature = self.signatures[id as usize];
            let typos = ranking.as_ref().is_none_or(Ranking::typos_can_enter);
            let Some(distance) = matcher.distance_with(name, Some(signature), typos, &mut scratch)
            else {
                continue;
            };
            if path_filter.is_some() || under_text.is_some() {
                self.write_path(slot.node, &mut path, &mut chain);
                if let Some(filter) = &path_filter {
                    if !filter.matches(&path, request.case_sensitive, &mut scratch) {
                        continue;
                    }
                }
                if let Some(root) = under_text {
                    if !is_under(&path, root, true) {
                        continue;
                    }
                }
            }
            if let Some(ranking) = &mut ranking {
                ranking.offer(
                    Match {
                        slot: id,
                        name,
                        is_dir,
                        attributes: slot.attributes,
                        modified: (slot.modified != UNKNOWN_TIME).then_some(slot.modified),
                        distance,
                        parent: self.nodes[slot.node as usize].parent,
                    },
                    || self.ancestor_names(slot.node),
                );
            } else {
                matched.push((id, distance));
            }
        }

        if let Some(ranking) = ranking {
            return Ok(ranking.finish(|id| self.entry(id, &mut chain)));
        }
        let mut results: Vec<Entry> = if request.fuzzy {
            let mut ranked: Vec<_> = matched
                .into_iter()
                .map(|(id, distance)| (distance, id, self.entry(id, &mut chain)))
                .collect();
            ranked.sort_by(
                |(left_distance, left_id, left), (right_distance, right_id, right)| {
                    left_distance
                        .cmp(right_distance)
                        .then_with(|| compare_names(left, right, request.case_sensitive))
                        .then_with(|| left.path.cmp(&right.path))
                        .then_with(|| left_id.cmp(right_id))
                },
            );
            ranked.into_iter().map(|(_, _, entry)| entry).collect()
        } else {
            matched
                .into_iter()
                .map(|(id, _)| self.entry(id, &mut chain))
                .collect()
        };
        if let Some(limit) = request.limit {
            results.truncate(limit);
        }
        Ok(results)
    }

    fn required_candidates(&self, required: &Required) -> Option<Vec<u32>> {
        let mut candidates = if required.grams.is_empty() {
            None
        } else {
            let mut lists = Vec::with_capacity(required.grams.len());
            for gram in &required.grams {
                match self.trigrams.get(gram) {
                    Some(list) => lists.push(list),
                    None => return Some(Vec::new()),
                }
            }
            Some(Postings::intersect(&mut lists, ENOUGH_CANDIDATES))
        };
        for alternatives in &required.any_of {
            if candidates
                .as_ref()
                .is_some_and(|list| list.len() <= ENOUGH_CANDIDATES)
            {
                break;
            }
            let mut union: Vec<u32> = Vec::new();
            let mut unconstrained = false;
            for alternative in alternatives {
                match self.required_candidates(alternative) {
                    Some(list) => union = merge_sorted(&union, &list),
                    None => {
                        unconstrained = true;
                        break;
                    }
                }
            }
            if unconstrained {
                continue;
            }
            candidates = Some(match candidates {
                Some(list) => intersect_sorted(&list, &union),
                None => union,
            });
        }
        candidates
    }

    fn fuzzy_candidates(&self, folded_query: &str, max_edits: usize) -> Option<Vec<u32>> {
        let grams = trigram_keys(folded_query);
        let minimum_overlap = grams.len().saturating_sub(max_edits.saturating_mul(4));
        if minimum_overlap == 0 {
            return None;
        }
        let mut shared = vec![0u8; self.slots.len()];
        for gram in &grams {
            if let Some(postings) = self.trigrams.get(gram) {
                for id in postings.iter() {
                    let count = &mut shared[id as usize];
                    *count = count.saturating_add(1);
                }
            }
        }
        let needed = minimum_overlap.min(usize::from(u8::MAX)) as u8;
        Some(
            shared
                .iter()
                .enumerate()
                .filter(|(_, &count)| count >= needed)
                .map(|(id, _)| id as u32)
                .collect(),
        )
    }
}

fn merge_sorted(left: &[u32], right: &[u32]) -> Vec<u32> {
    let mut merged = Vec::with_capacity(left.len() + right.len());
    let (mut l, mut r) = (0, 0);
    while l < left.len() && r < right.len() {
        let next = left[l].min(right[r]);
        l += usize::from(left[l] == next);
        r += usize::from(right[r] == next);
        merged.push(next);
    }
    merged.extend_from_slice(&left[l..]);
    merged.extend_from_slice(&right[r..]);
    merged
}

fn intersect_sorted(left: &[u32], right: &[u32]) -> Vec<u32> {
    let mut common = Vec::new();
    let (mut l, mut r) = (0, 0);
    while l < left.len() && r < right.len() {
        match left[l].cmp(&right[r]) {
            std::cmp::Ordering::Less => l += 1,
            std::cmp::Ordering::Greater => r += 1,
            std::cmp::Ordering::Equal => {
                common.push(left[l]);
                l += 1;
                r += 1;
            }
        }
    }
    common
}

#[cfg(test)]
mod tests;
