use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;

use crate::matcher::{extension_of, stem_of, FuzzyMatcher, NameMatcher};
use crate::{attribute, fold_chars, fold_eq, Entry};

const CLASS_STEP: i32 = 1000;
const EXACT_NAME_BONUS: i32 = 40;
const APPLICATION_BONUS: i32 = 100;
const START_MENU_BONUS: i32 = 160;
const RECENCY_BONUS: i32 = 60;
const RECENT_DAYS: f64 = 365.0;
const DEPTH_PENALTY: i32 = 8;
const MAX_DEPTH_PENALTY: i32 = 160;
const HIDDEN_OR_SYSTEM_PENALTY: i32 = 150;
const NOISY_PENALTY: i32 = 300;

const _: () = assert!(
    EXACT_NAME_BONUS
        + APPLICATION_BONUS
        + START_MENU_BONUS
        + RECENCY_BONUS
        + MAX_DEPTH_PENALTY
        + HIDDEN_OR_SYSTEM_PENALTY
        + NOISY_PENALTY
        < CLASS_STEP
);

const BEST_TYPO_SCORE: i32 = best_score(MatchClass::Typo, true);

pub(crate) const APPLICATIONS: [&str; 3] = ["exe", "lnk", "appref-ms"];

const START_MENU: &[&str] = &["start menu", "programs"];

const NOISY: [&[&str]; 15] = [
    &["windows", "winsxs"],
    &["windows", "installer"],
    &["windows", "serviceprofiles"],
    &["windows", "softwaredistribution"],
    &["windows", "syswow64"],
    &["system32", "config", "systemprofile"],
    &["microsoft", "windows", "recent"],
    &["microsoft", "windows", "winx"],
    &["users", "default"],
    &["$recycle.bin"],
    &["appdata", "local", "temp"],
    &["node_modules"],
    &[".git"],
    &["target"],
    &["windows", "temp"],
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum MatchClass {
    FarTypo,
    Substring,
    Typo,
    WordStart,
    Prefix,
    Exact,
}

impl MatchClass {
    const fn weight(self) -> i32 {
        self as i32 * CLASS_STEP
    }
}

pub(crate) fn is_application_name(name: &str) -> bool {
    APPLICATIONS
        .iter()
        .any(|extension| fold_eq(extension_of(name), extension))
}

pub(crate) const fn best_score(class: MatchClass, application: bool) -> i32 {
    let exact = if matches!(class, MatchClass::Exact) {
        EXACT_NAME_BONUS
    } else {
        0
    };
    let application = if application {
        APPLICATION_BONUS + START_MENU_BONUS
    } else {
        0
    };
    class.weight() + exact + RECENCY_BONUS + application
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Candidate {
    score: i32,
    name_length: u32,
    depth: u32,
    slot: u32,
}

impl Ord for Candidate {
    fn cmp(&self, other: &Self) -> Ordering {
        self.score
            .cmp(&other.score)
            .then_with(|| other.name_length.cmp(&self.name_length))
            .then_with(|| other.depth.cmp(&self.depth))
            .then_with(|| other.slot.cmp(&self.slot))
    }
}

impl PartialOrd for Candidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub(crate) struct Match<'a> {
    pub(crate) slot: u32,
    pub(crate) name: &'a str,
    pub(crate) is_dir: bool,
    pub(crate) attributes: u32,
    pub(crate) modified: Option<i64>,
    pub(crate) distance: usize,
    pub(crate) parent: u32,
}

pub(crate) struct Ranking<'q> {
    literal: Option<(&'q str, bool)>,
    tolerance: Option<&'q FuzzyMatcher>,
    capacity: usize,
    now: i64,
    best: BinaryHeap<Reverse<Candidate>>,
    walked: Option<(u32, Ancestry)>,
}

impl<'q> Ranking<'q> {
    pub(crate) fn new(matcher: &'q NameMatcher, limit: Option<usize>, now: i64) -> Self {
        Self {
            literal: matcher.literal(),
            tolerance: matcher.tolerance(),
            capacity: limit.unwrap_or(usize::MAX),
            now,
            best: BinaryHeap::new(),
            walked: None,
        }
    }

    fn floor(&self) -> Option<i32> {
        (self.best.len() >= self.capacity)
            .then(|| self.best.peek().map(|worst| worst.0.score))
            .flatten()
    }

    pub(crate) fn settled_above(&self, bound: i32) -> bool {
        self.floor().is_some_and(|floor| floor > bound)
    }

    pub(crate) fn typos_can_enter(&self) -> bool {
        self.tolerance.is_some()
            && self.capacity > 0
            && self.floor().is_none_or(|floor| BEST_TYPO_SCORE >= floor)
    }

    pub(crate) fn offer<'n, A>(&mut self, found: Match<'_>, ancestors: impl FnOnce() -> A)
    where
        A: Iterator<Item = &'n str>,
    {
        if self.capacity == 0 {
            return;
        }
        let application = !found.is_dir && is_application_name(found.name);
        let mut adjustment = if found.is_dir {
            0
        } else {
            recency_bonus(found.modified, self.now)
        };
        if application {
            adjustment += APPLICATION_BONUS;
        }
        if found.attributes & (attribute::HIDDEN | attribute::SYSTEM) != 0 {
            adjustment -= HIDDEN_OR_SYSTEM_PENALTY;
        }
        let hope = if application { START_MENU_BONUS } else { 0 };
        let floor = self.floor();
        let score = match self.literal {
            Some((query, case_sensitive)) => {
                let needed = floor.map(|floor| floor - adjustment - hope);
                let Some((class, exact_name)) = classify(
                    found.name,
                    query,
                    case_sensitive,
                    application,
                    self.tolerance,
                    found.distance,
                    needed,
                ) else {
                    return;
                };
                class.weight()
                    + if exact_name && !found.is_dir {
                        EXACT_NAME_BONUS
                    } else {
                        0
                    }
            }
            None => MatchClass::Substring.weight(),
        } + adjustment;
        if floor.is_some_and(|floor| score + hope < floor) {
            return;
        }
        let path = match self.walked {
            Some((parent, path)) if parent == found.parent => path,
            _ => {
                let path = ancestry(ancestors());
                self.walked = Some((found.parent, path));
                path
            }
        };
        let mut score = score
            - DEPTH_PENALTY
                .saturating_mul(path.depth.min(1 << 16) as i32)
                .min(MAX_DEPTH_PENALTY);
        if application && path.start_menu {
            score += START_MENU_BONUS;
        }
        if path.noisy {
            score -= NOISY_PENALTY;
        }
        if floor.is_some_and(|floor| score < floor) {
            return;
        }
        let candidate = Candidate {
            score,
            name_length: found.name.chars().count().min(u32::MAX as usize) as u32,
            depth: path.depth.min(u32::MAX as usize) as u32,
            slot: found.slot,
        };
        if self.best.len() < self.capacity {
            self.best.push(Reverse(candidate));
        } else if let Some(mut worst) = self.best.peek_mut() {
            if candidate > worst.0 {
                *worst = Reverse(candidate);
            }
        }
    }

    pub(crate) fn finish(self, mut entry: impl FnMut(u32) -> Entry) -> Vec<Entry> {
        self.best
            .into_sorted_vec()
            .into_iter()
            .map(|Reverse(candidate)| entry(candidate.slot))
            .collect()
    }
}

pub struct Scorer {
    matcher: NameMatcher,
    now: i64,
}

impl Scorer {
    pub fn new(request: &crate::SearchRequest) -> anyhow::Result<Self> {
        crate::validate_query(request)?;
        let (matcher, _) = NameMatcher::compile(request)?;
        Ok(Self {
            matcher,
            now: unix_now(),
        })
    }

    pub fn score(
        &self,
        path: &str,
        is_dir: bool,
        attributes: u32,
        modified: Option<i64>,
    ) -> Option<i32> {
        let mut components: Vec<&str> = path
            .split(['\\', '/'])
            .filter(|component| !component.is_empty())
            .collect();
        let name = components.pop()?;
        let distance = self
            .matcher
            .distance_with(name, None, true, &mut String::new())?;
        let mut ranking = Ranking::new(&self.matcher, Some(1), self.now);
        ranking.offer(
            Match {
                slot: 0,
                name,
                is_dir,
                attributes,
                modified,
                distance,
                parent: 0,
            },
            || components.iter().rev().copied(),
        );
        ranking
            .best
            .peek()
            .map(|Reverse(candidate)| candidate.score)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ancestry {
    depth: usize,
    start_menu: bool,
    noisy: bool,
}

fn ancestry<'n>(ancestors: impl Iterator<Item = &'n str>) -> Ancestry {
    let mut found = Ancestry {
        depth: 1,
        start_menu: false,
        noisy: false,
    };
    let mut below: [Option<&str>; 2] = [None, None];
    for name in ancestors {
        found.depth += 1;
        for component in name.rsplit(['/', '\\']) {
            let ascii = component.is_ascii();
            let is = |wanted: &str| is_component(component, ascii, wanted);
            found.start_menu |= starts_run(is, below, START_MENU);
            found.noisy |= NOISY.iter().any(|run| starts_run(is, below, run));
            below = [Some(component), below[0]];
        }
    }
    found
}

fn is_component(component: &str, ascii: bool, wanted: &str) -> bool {
    if ascii {
        component.len() == wanted.len() && component.eq_ignore_ascii_case(wanted)
    } else {
        fold_eq(component, wanted)
    }
}

fn starts_run(is: impl Fn(&str) -> bool, below: [Option<&str>; 2], run: &[&str]) -> bool {
    let Some((first, rest)) = run.split_first() else {
        return false;
    };
    rest.len() <= below.len()
        && is(first)
        && rest.iter().zip(below).all(|(wanted, seen)| {
            seen.is_some_and(|seen| is_component(seen, seen.is_ascii(), wanted))
        })
}

fn classify(
    name: &str,
    query: &str,
    case_sensitive: bool,
    application: bool,
    tolerance: Option<&FuzzyMatcher>,
    distance: usize,
    needed: Option<i32>,
) -> Option<(MatchClass, bool)> {
    let hopeless = |class: MatchClass, bonus: i32| {
        needed.is_some_and(|needed| class.weight() + bonus < needed)
    };
    let equal = |text: &str| {
        if case_sensitive {
            text == query
        } else {
            fold_eq(text, query)
        }
    };
    if tolerance.is_some() && distance > 0 {
        let class = fuzzy_class(Some(distance));
        return (!hopeless(class, 0)).then_some((class, false));
    }
    if hopeless(MatchClass::Exact, EXACT_NAME_BONUS) {
        return None;
    }
    if equal(name) {
        return Some((MatchClass::Exact, true));
    }
    if hopeless(MatchClass::Exact, 0) {
        return None;
    }
    let stem = stem_of(name);
    if equal(stem) || (application && word_starts(stem).any(|start| equal(&stem[start..]))) {
        return Some((MatchClass::Exact, false));
    }
    if hopeless(MatchClass::Prefix, 0) {
        return None;
    }
    if starts_with(name, query, case_sensitive) {
        return Some((MatchClass::Prefix, false));
    }
    if hopeless(MatchClass::WordStart, 0) {
        return None;
    }
    if word_starts(name).any(|start| starts_with(&name[start..], query, case_sensitive)) {
        return Some((MatchClass::WordStart, false));
    }
    let class = match tolerance {
        Some(fuzzy) if !hopeless(MatchClass::Typo, 0) => {
            MatchClass::Substring.max(fuzzy_class(fuzzy.distance(name)))
        }
        _ => MatchClass::Substring,
    };
    (!hopeless(class, 0)).then_some((class, false))
}

fn starts_with(text: &str, query: &str, case_sensitive: bool) -> bool {
    if case_sensitive {
        return text.starts_with(query);
    }
    if text.is_ascii() && query.is_ascii() {
        return text.len() >= query.len()
            && text.as_bytes()[..query.len()].eq_ignore_ascii_case(query.as_bytes());
    }
    let mut folded = fold_chars(text);
    query
        .chars()
        .all(|character| folded.next() == Some(character))
}

fn word_starts(name: &str) -> impl Iterator<Item = usize> + '_ {
    let mut previous: Option<char> = None;
    name.char_indices().filter_map(move |(at, character)| {
        let before = previous.replace(character)?;
        let starts = (!before.is_alphanumeric() && character.is_alphanumeric())
            || (before.is_lowercase() && character.is_uppercase());
        starts.then_some(at)
    })
}

fn fuzzy_class(distance: Option<usize>) -> MatchClass {
    match distance {
        Some(0) => MatchClass::Exact,
        Some(1) => MatchClass::Typo,
        _ => MatchClass::FarTypo,
    }
}

pub(crate) fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs().min(i64::MAX as u64) as i64)
}

fn recency_bonus(modified: Option<i64>, now: i64) -> i32 {
    let Some(modified) = modified else {
        return 0;
    };
    let days = (now.saturating_sub(modified)).max(0) as f64 / 86_400.0;
    if days >= RECENT_DAYS {
        return 0;
    }
    let fraction = 1.0 - (1.0 + days).ln() / (1.0 + RECENT_DAYS).ln();
    (f64::from(RECENCY_BONUS) * fraction).round() as i32
}

#[cfg(test)]
pub(crate) fn path_terms_from_text(path: &str) -> (bool, bool) {
    let Some(end) = path.rfind(['/', '\\']) else {
        return (false, false);
    };
    let mut parent = String::with_capacity(end + 2);
    parent.push('/');
    for character in fold_chars(&path[..end]) {
        parent.push(if character == '\\' { '/' } else { character });
    }
    parent.push('/');
    let fragment = |run: &[&str]| format!("/{}/", run.join("/"));
    (
        parent.contains(&fragment(START_MENU)),
        NOISY.iter().any(|run| parent.contains(&fragment(run))),
    )
}

#[cfg(test)]
pub(crate) fn path_terms<'n>(ancestors: impl Iterator<Item = &'n str>) -> (usize, bool, bool) {
    let found = ancestry(ancestors);
    (found.depth, found.start_menu, found.noisy)
}

#[cfg(test)]
mod tests;
