use super::crew::Crew;
use super::{Cell, SearchIndex, Sight, Wide, DIRECTORY, NONE};
use crate::filter::{AttributeFilter, DateFilter, NumericFilter};
use crate::matcher::{extension_of, NameMatcher, Required, StemFilter, Words};
use crate::postings::Postings;
use crate::query::{first_key, APPLICATION_KEY};
use crate::rank::{best_score, unix_now, Match, MatchClass, Ranking};
use crate::{
    compare_names, fold_chars, fold_eq, is_under_as_spelled, normalize_extensions,
    parse_attribute_filter, parse_date_filter, parse_kind, parse_size_filter, trigram_keys,
    validate_query, Entry, EntryKind, Found, PathFilter, PathRule, SearchRequest,
};
use anyhow::{bail, Result};
use std::collections::HashSet;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Instant;

const ENOUGH_CANDIDATES: usize = 32;

const MAX_TIER_SHARE: usize = 4;

const VISITS_PER_LOOK_AT_THE_CLOCK: u8 = 64;

struct Filters<'r> {
    case_sensitive: bool,
    kind: Option<EntryKind>,
    size: Option<NumericFilter>,
    created: Option<DateFilter>,
    modified: Option<DateFilter>,
    attributes: Vec<AttributeFilter>,
    extensions: Vec<String>,
    path: Option<PathFilter>,
    under_node: Option<u32>,
    under_text: Option<&'r str>,
    hidden: Vec<u32>,
    sight: Option<&'r Sight>,
    stems: Option<StemFilter>,
}

#[derive(Default)]
struct Scratch {
    path: String,
    text: String,
    chain: Vec<u32>,
}

enum Settled {
    Above(i32),
    Typos,
}

impl Settled {
    fn holds(&self, ranking: &Ranking<'_>) -> bool {
        match self {
            Self::Above(bound) => ranking.settled_above(*bound),
            Self::Typos => !ranking.typos_can_enter(),
        }
    }
}

struct Tiers<'c> {
    first: Vec<u32>,
    rest: Option<&'c [u32]>,
    settled: Settled,
    rest_stems: Option<StemFilter>,
}

#[derive(Clone, Copy)]
enum Ids<'c> {
    All(u32),
    Listed(&'c [u32]),
}

impl<'c> Ids<'c> {
    fn of(index: &SearchIndex, list: Option<&'c [u32]>) -> Self {
        list.map_or(Self::All(index.slots.len() as u32), Self::Listed)
    }

    fn len(self) -> usize {
        match self {
            Self::All(count) => count as usize,
            Self::Listed(list) => list.len(),
        }
    }
}

struct Terms<'c> {
    crew: &'c Crew<'c>,
    now: i64,
    ends: Instant,
}

struct Rest<'c> {
    first: &'c [u32],
    settled: &'c Settled,
    stems: Option<&'c StemFilter>,
}

struct Walk<'c> {
    ids: Ids<'c>,
    rest: Option<Rest<'c>>,
}

struct Pass<'i, 'q> {
    index: &'i SearchIndex,
    filters: &'q Filters<'q>,
    matcher: &'q NameMatcher,
    ranking: Option<Ranking<'q>>,
    matched: Vec<(u32, usize)>,
    stop_at: Option<usize>,
    scratch: Scratch,
    crew: &'q Crew<'q>,
    started: Instant,
    ends: Instant,
    visits: u8,
    is_late: bool,
}

impl Pass<'_, '_> {
    fn helper(&self) -> Self {
        Self {
            ranking: self.ranking.as_ref().map(Ranking::helper),
            matched: Vec::new(),
            scratch: Scratch::default(),
            ..*self
        }
    }

    fn settled(&self, settled: &Settled) -> bool {
        self.ranking
            .as_ref()
            .is_some_and(|ranking| settled.holds(ranking))
    }

    fn run(&mut self, walk: &Walk<'_>) {
        let count = walk.ids.len();
        if self.crew.is_empty() || self.ranking.is_none() {
            return self.part(walk, 0..count);
        }
        let mut at = 0;
        while at < count {
            if walk
                .rest
                .as_ref()
                .is_some_and(|rest| self.settled(rest.settled))
            {
                return;
            }
            if count - at >= self.crew.least_left && self.started.elapsed() >= self.crew.patience {
                let hired = self.crew.hire();
                if hired.count > 0 {
                    return self.split(walk, at..count, hired.count);
                }
            }
            let end = (at + self.crew.block).min(count);
            self.part(walk, at..end);
            at = end;
        }
    }

    fn split(&mut self, walk: &Walk<'_>, left: Range<usize>, helpers: usize) {
        let block = self.crew.block;
        let next = AtomicUsize::new(left.start);
        let work = |pass: &mut Self| loop {
            let start = next.fetch_add(block, Ordering::Relaxed);
            if start >= left.end {
                break;
            }
            pass.part(walk, start..(start + block).min(left.end));
        };
        let work = &work;
        thread::scope(|scope| {
            // A helper that cannot start leaves its blocks to the others.
            let helpers: Vec<_> = (0..helpers)
                .filter_map(|_| {
                    let mut helper = self.helper();
                    thread::Builder::new()
                        .name("compass-search".into())
                        .spawn_scoped(scope, move || {
                            work(&mut helper);
                            (helper.ranking, helper.is_late)
                        })
                        .ok()
                })
                .collect();
            work(self);
            for helper in helpers {
                let (helped, is_late) = helper
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
                self.is_late |= is_late;
                if let (Some(ranking), Some(helped)) = (&mut self.ranking, helped) {
                    ranking.absorb(helped);
                }
            }
        });
    }

    fn part(&mut self, walk: &Walk<'_>, range: Range<usize>) {
        match walk.ids {
            Ids::All(_) => self.part_of(range.start as u32..range.end as u32, walk),
            Ids::Listed(list) => self.part_of(list[range].iter().copied(), walk),
        }
    }

    fn part_of(&mut self, ids: impl Iterator<Item = u32> + Clone, walk: &Walk<'_>) {
        let Some(rest) = &walk.rest else {
            return self.walk(ids);
        };
        let Some(lowest) = ids.clone().next() else {
            return;
        };
        let passed = rest.first.partition_point(|&id| id < lowest);
        let ids = without(ids, &rest.first[passed..]);
        self.walk_rest(ids, rest.settled, rest.stems);
    }

    fn walk(&mut self, ids: impl Iterator<Item = u32>) {
        for id in ids {
            if self
                .stop_at
                .is_some_and(|limit| self.matched.len() >= limit)
            {
                break;
            }
            self.visit(id);
        }
    }

    fn walk_rest(
        &mut self,
        ids: impl Iterator<Item = u32>,
        settled: &Settled,
        stems: Option<&StemFilter>,
    ) {
        for id in ids {
            if self.settled(settled) {
                break;
            }
            let signature = || self.index.signatures[id as usize];
            if stems.is_some_and(|filter| !filter.admits(signature())) {
                continue;
            }
            self.visit(id);
        }
    }

    #[inline(always)]
    fn visit(&mut self, id: u32) {
        if self.visits == 0 {
            self.visits = VISITS_PER_LOOK_AT_THE_CLOCK;
            self.is_late |= Instant::now() >= self.ends;
        }
        self.visits -= 1;
        if self.is_late {
            return;
        }
        let index = self.index;
        let typos = self.ranking.as_ref().is_none_or(Ranking::typos_can_enter);
        let Some((found, node)) =
            index.verify(id, self.filters, self.matcher, typos, &mut self.scratch)
        else {
            return;
        };
        match &mut self.ranking {
            Some(ranking) => ranking.offer(found, || index.ancestor_names(node)),
            None => self.matched.push((id, found.distance)),
        }
    }
}

impl SearchIndex {
    pub fn search(&self, request: &SearchRequest) -> Result<Vec<Entry>> {
        self.search_at(request, unix_now())
    }

    pub fn find(&self, request: &SearchRequest) -> Result<Found> {
        self.find_for(request, None)
    }

    pub fn find_for(&self, request: &SearchRequest, sight: Option<&Sight>) -> Result<Found> {
        self.find_at(request, sight, unix_now(), Crew::of_machine())
    }

    pub(crate) fn search_at(&self, request: &SearchRequest, now: i64) -> Result<Vec<Entry>> {
        Ok(self
            .find_at(request, None, now, Crew::of_machine())?
            .entries)
    }

    fn find_at(
        &self,
        request: &SearchRequest,
        sight: Option<&Sight>,
        now: i64,
        crew: &Crew<'_>,
    ) -> Result<Found> {
        validate_query(request)?;
        let terms = Terms {
            crew,
            now,
            ends: Instant::now() + crew.give_up,
        };
        let mut filters = self.filters(request, sight)?;
        let (matcher, required) = NameMatcher::compile(request)?;
        if let (Some(root), None) = (request.under.as_deref(), filters.under_text) {
            let Some(node) = self.find_node(root) else {
                return Ok(Found::default());
            };
            filters.under_node = Some(node);
        }
        filters.stems = matcher.as_fuzzy().and_then(|fuzzy| fuzzy.stem_filter());
        let also = self.admit(&request.also, &filters, &matcher, &terms);
        let entries = self.ranked_or_matched(request, &filters, &matcher, &required, &terms);
        let (Some(also), Some(entries)) = (also, entries) else {
            let seconds = crew.give_up.as_secs();
            bail!("the search took longer than {seconds} seconds and was stopped");
        };
        Ok(Found { entries, also })
    }

    fn admit(
        &self,
        paths: &[String],
        filters: &Filters<'_>,
        matcher: &NameMatcher,
        terms: &Terms<'_>,
    ) -> Option<Vec<Entry>> {
        let mut scratch = Scratch::default();
        let mut seen = HashSet::new();
        let mut admitted = Vec::new();
        for id in paths.iter().filter_map(|path| self.slot_of(path)) {
            if Instant::now() >= terms.ends {
                return None;
            }
            if seen.insert(id)
                && self
                    .verify(id, filters, matcher, true, &mut scratch)
                    .is_some()
            {
                admitted.push(self.entry(id, &mut scratch.chain));
            }
        }
        Some(admitted)
    }

    fn ranked_or_matched(
        &self,
        request: &SearchRequest,
        filters: &Filters<'_>,
        matcher: &NameMatcher,
        required: &Required,
        terms: &Terms<'_>,
    ) -> Option<Vec<Entry>> {
        let near = matcher
            .as_fuzzy()
            .or_else(|| matcher.tolerance())
            .and_then(|fuzzy| self.fuzzy_candidates(&fuzzy.folded_query(), fuzzy.max_edits()));
        let narrowed = near.is_some();
        let candidates = if let Some(words) = matcher.words() {
            if words.any_fuzzy {
                None
            } else {
                self.required_candidates(required)
            }
        } else if matcher.as_fuzzy().is_some() {
            near
        } else if matcher.tolerance().is_some() {
            near.and_then(|near| {
                let contained = self.required_candidates(required)?;
                Some(merge_sorted(&contained, &near))
            })
        } else {
            self.required_candidates(required)
        };
        let candidates = match candidates {
            None if !filters.extensions.is_empty() => {
                self.required_candidates(&Required::extensions(&filters.extensions))
            }
            other => other,
        };

        let mut pass = Pass {
            index: self,
            filters,
            matcher,
            ranking: request
                .rank
                .then(|| Ranking::new(matcher, request.limit, terms.now)),
            matched: Vec::new(),
            stop_at: if request.fuzzy || request.rank {
                None
            } else {
                request.limit
            },
            scratch: Scratch::default(),
            crew: terms.crew,
            started: Instant::now(),
            ends: terms.ends,
            visits: 0,
            is_late: false,
        };
        let tiers = if request.rank {
            self.tiers(
                matcher,
                required,
                candidates.as_deref(),
                narrowed,
                filters.kind == Some(EntryKind::Directory),
            )
        } else {
            None
        };
        match (tiers, &candidates) {
            (Some(tiers), _) => self.walk_tiers(&mut pass, tiers),
            (None, list) => pass.run(&Walk {
                ids: Ids::of(self, list.as_deref()),
                rest: None,
            }),
        }

        let Pass {
            ranking,
            matched,
            mut scratch,
            is_late,
            ..
        } = pass;
        if is_late {
            return None;
        }
        let chain = &mut scratch.chain;
        if let Some(ranking) = ranking {
            return Some(ranking.finish(|id| self.entry(id, chain)));
        }
        let mut results: Vec<Entry> = if request.fuzzy {
            let mut ranked: Vec<_> = matched
                .into_iter()
                .map(|(id, distance)| (distance, id, self.entry(id, chain)))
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
                .map(|(id, _)| self.entry(id, chain))
                .collect()
        };
        if let Some(limit) = request.limit {
            results.truncate(limit);
        }
        Some(results)
    }

    fn filters<'r>(
        &self,
        request: &'r SearchRequest,
        sight: Option<&'r Sight>,
    ) -> Result<Filters<'r>> {
        let date = |value: &Option<String>| value.as_deref().map(parse_date_filter).transpose();
        let path = request
            .path
            .as_deref()
            .map(|pattern| PathFilter::compile(self.rule, pattern, request.case_sensitive))
            .transpose()?;
        let under = request.under.as_deref();
        let as_spelled = request.case_sensitive && self.rule == PathRule::Folded;
        Ok(Filters {
            case_sensitive: request.case_sensitive,
            kind: parse_kind(&request.kind)?,
            size: request.size.as_deref().map(parse_size_filter).transpose()?,
            created: date(&request.created)?,
            modified: date(&request.modified)?,
            attributes: request
                .attributes
                .iter()
                .map(|value| parse_attribute_filter(value))
                .collect::<Result<Vec<_>>>()?,
            extensions: normalize_extensions(&request.extensions, request.case_sensitive),
            path,
            under_node: None,
            under_text: under.filter(|_| as_spelled),
            hidden: self
                .hidden
                .iter()
                .filter_map(|path| self.find_node(path))
                .collect(),
            sight,
            stems: None,
        })
    }

    // Called once per record: as a call, it made a full pass about 7 % slower.
    #[inline(always)]
    fn verify<'i>(
        &'i self,
        id: u32,
        filters: &Filters<'_>,
        matcher: &NameMatcher,
        typos: bool,
        scratch: &mut Scratch,
    ) -> Option<(Match<'i>, u32)> {
        if filters
            .stems
            .as_ref()
            .is_some_and(|filter| !filter.admits(self.signatures[id as usize]))
        {
            return None;
        }
        let slot = self.slots[id as usize];
        if slot.node == NONE
            || filters
                .hidden
                .iter()
                .any(|&root| self.is_within(slot.node, root))
        {
            return None;
        }
        let is_dir = self.nodes[slot.node as usize].flags & DIRECTORY != 0;
        if filters
            .kind
            .is_some_and(|kind| (kind == EntryKind::Directory) != is_dir)
        {
            return None;
        }
        if filters.size.is_some_and(|filter| {
            !self
                .decode(id, slot.size, |wide| wide.size)
                .is_some_and(|size| filter.matches(size as f64))
        }) {
            return None;
        }
        let outside = |filter: Option<DateFilter>, cell: Cell, field: fn(&Wide) -> i64| {
            filter.is_some_and(|filter| {
                !self
                    .decode(id, cell, field)
                    .is_some_and(|time| filter.matches(time))
            })
        };
        if outside(filters.created, slot.created, |wide| wide.created)
            || outside(filters.modified, slot.modified, |wide| wide.modified)
        {
            return None;
        }
        if filters
            .under_node
            .is_some_and(|root| !self.is_within(slot.node, root))
        {
            return None;
        }
        let name = self.entry_name(id);
        if !filters
            .attributes
            .iter()
            .all(|filter| filter.matches(slot.attributes, is_dir, name))
        {
            return None;
        }
        if !filters.extensions.is_empty() {
            let extension = extension_of(name);
            let allowed = |allowed: &String| {
                if filters.case_sensitive {
                    allowed == extension
                } else {
                    fold_eq(allowed, extension)
                }
            };
            if !filters.extensions.iter().any(allowed) {
                return None;
            }
        }
        let signature = self.signatures[id as usize];
        let distance = matcher.distance_with(name, Some(signature), typos, &mut scratch.text)?;
        if filters.path.is_some() || filters.under_text.is_some() {
            self.write_path(slot.node, &mut scratch.path, &mut scratch.chain);
            if let Some(filter) = &filters.path {
                if !filter.matches(&scratch.path, &mut scratch.text) {
                    return None;
                }
            }
            if let Some(root) = filters.under_text {
                if !is_under_as_spelled(&scratch.path, root) {
                    return None;
                }
            }
        }
        if filters
            .sight
            .is_some_and(|sight| !self.shows(slot.node, sight))
        {
            return None;
        }
        let found = Match {
            slot: id,
            name,
            is_dir,
            attributes: slot.attributes,
            modified: self.decode(id, slot.modified, |wide| wide.modified),
            distance,
            parent: self.nodes[slot.node as usize].parent,
        };
        Some((found, slot.node))
    }

    fn tiers<'c>(
        &self,
        matcher: &NameMatcher,
        required: &Required,
        candidates: Option<&'c [u32]>,
        near: bool,
        folders: bool,
    ) -> Option<Tiers<'c>> {
        if let Some(words) = matcher.words() {
            return self.words_tiers(words, required, candidates);
        }
        if let Some(fuzzy) = matcher.tolerance() {
            let rarest = required
                .grams
                .iter()
                .map(|gram| self.listed_len(*gram))
                .min();
            if near || !self.worth_a_tier(rarest?) {
                return None;
            }
            return Some(Tiers {
                first: self.required_candidates(required)?,
                rest: candidates,
                settled: Settled::Typos,
                rest_stems: fuzzy.stem_filter(),
            });
        }
        let (first, settled) = match matcher.literal() {
            Some((query, _)) if required.grams.is_empty() => {
                let key = first_key(fold_chars(query).next()?);
                if !self.worth_a_tier(self.listed_len(key)) {
                    return None;
                }
                let initial = self.listed(key);
                let first = if folders {
                    initial
                } else {
                    merge_sorted(&initial, &self.listed(APPLICATION_KEY))
                };
                (first, best_score(MatchClass::WordStart, false))
            }
            Some(_) => return None,
            None if matcher.as_fuzzy().is_none() && !folders => (
                self.listed(APPLICATION_KEY),
                best_score(MatchClass::Substring, false),
            ),
            None => return None,
        };
        let first = match candidates {
            Some(list) => intersect_sorted(list, &first),
            None => first,
        };
        Some(Tiers {
            first,
            rest: candidates,
            settled: Settled::Above(settled),
            rest_stems: None,
        })
    }

    fn words_tiers<'c>(
        &self,
        words: &Words,
        required: &Required,
        candidates: Option<&'c [u32]>,
    ) -> Option<Tiers<'c>> {
        if !words.any_fuzzy {
            return None;
        }
        let rarest = required
            .grams
            .iter()
            .map(|gram| self.listed_len(*gram))
            .min()?;
        if !self.worth_a_tier(rarest) {
            return None;
        }
        let first = self.required_candidates(required)?;
        Some(Tiers {
            first: match candidates {
                Some(list) => intersect_sorted(list, &first),
                None => first,
            },
            rest: candidates,
            settled: Settled::Typos,
            rest_stems: None,
        })
    }

    fn walk_tiers(&self, pass: &mut Pass<'_, '_>, tiers: Tiers<'_>) {
        pass.run(&Walk {
            ids: Ids::Listed(&tiers.first),
            rest: None,
        });
        if pass.settled(&tiers.settled) {
            return;
        }
        pass.run(&Walk {
            ids: Ids::of(self, tiers.rest),
            rest: Some(Rest {
                first: &tiers.first,
                settled: &tiers.settled,
                stems: tiers.rest_stems.as_ref(),
            }),
        });
    }

    fn worth_a_tier(&self, length: usize) -> bool {
        length.saturating_mul(MAX_TIER_SHARE) <= self.slots.len()
    }

    fn listed_len(&self, key: u64) -> usize {
        self.trigrams.get(key).map_or(0, Postings::len)
    }

    fn listed(&self, key: u64) -> Vec<u32> {
        self.trigrams.get(key).map_or_else(Vec::new, Postings::ids)
    }

    fn required_candidates(&self, required: &Required) -> Option<Vec<u32>> {
        let keys = required.keys().count();
        let mut candidates = if keys == 0 {
            None
        } else {
            let mut lists = Vec::with_capacity(keys);
            for key in required.keys() {
                match self.trigrams.get(*key) {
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
            if let Some(postings) = self.trigrams.get(*gram) {
                postings.iter().for_each(|id| {
                    let count = &mut shared[id as usize];
                    *count = count.saturating_add(1);
                });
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

fn without<'a>(
    ids: impl Iterator<Item = u32> + 'a,
    skipped: &'a [u32],
) -> impl Iterator<Item = u32> + 'a {
    let mut next = 0;
    ids.filter(move |&id| {
        while skipped.get(next).is_some_and(|&skip| skip < id) {
            next += 1;
        }
        skipped.get(next) != Some(&id)
    })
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
