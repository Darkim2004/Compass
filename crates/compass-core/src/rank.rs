use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;

use crate::matcher::{
    contains_folded, extension_of, matches_initials, stem_of, word_starts, FuzzyMatcher, Initials,
    NameMatcher, Words,
};
use crate::{attribute, fold_chars, fold_eq, Entry};

pub const CLASS_STEP: i32 = 2000;
const EXACT_NAME_BONUS: i32 = 40;
const APPLICATION_BONUS: i32 = 100;
const START_MENU_BONUS: i32 = 160;
const RECENCY_BONUS: i32 = 60;
const RECENT_DAYS: f64 = 365.0;
pub(crate) const DEPTH_PENALTY: i32 = 8;
const MAX_DEPTH_PENALTY: i32 = 160;
const HIDDEN_OR_SYSTEM_PENALTY: i32 = 150;
const NOISY_PENALTY: i32 = 300;
const COVERAGE_BONUS: i32 = 60;
const ORDER_BONUS: i32 = 30;
const ADJACENCY_BONUS: i32 = 30;
const EDIT_PENALTY: i32 = 40;
const MAX_EDIT_PENALTY: i32 = 160;
const INITIALS_PENALTY: i32 = 40;

const CLASS_SPREAD: i32 = EXACT_NAME_BONUS
    + APPLICATION_BONUS
    + START_MENU_BONUS
    + RECENCY_BONUS
    + COVERAGE_BONUS
    + ORDER_BONUS
    + ADJACENCY_BONUS
    + MAX_DEPTH_PENALTY
    + HIDDEN_OR_SYSTEM_PENALTY
    + NOISY_PENALTY
    + MAX_EDIT_PENALTY
    + INITIALS_PENALTY;

const _: () = assert!(CLASS_SPREAD < CLASS_STEP);

pub const MIN_CLASS_GAP: i32 = CLASS_STEP - CLASS_SPREAD;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum WordsClass {
    Fuzzy,
    Substring,
    WordPrefix,
    ExactWords,
    Phrase,
}

impl WordsClass {
    const fn weight(self) -> i32 {
        self as i32 * CLASS_STEP
    }

    const fn best_bonus(self) -> i32 {
        match self {
            Self::Fuzzy => COVERAGE_BONUS - EDIT_PENALTY,
            Self::Phrase => COVERAGE_BONUS + ORDER_BONUS + ADJACENCY_BONUS + EXACT_NAME_BONUS,
            _ => COVERAGE_BONUS + ORDER_BONUS + ADJACENCY_BONUS,
        }
    }
}

pub(crate) const fn best_score_words(class: WordsClass, application: bool) -> i32 {
    let application = if application {
        APPLICATION_BONUS + START_MENU_BONUS
    } else {
        0
    };
    class.weight() + class.best_bonus() + RECENCY_BONUS + application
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
    words: Option<&'q Words>,
    typo_bound: Option<i32>,
    capacity: usize,
    now: i64,
    best: BinaryHeap<Reverse<Candidate>>,
    floor: Option<i32>,
    walked: Option<(u32, Ancestry)>,
    scratch: WordsScratch,
}

impl<'q> Ranking<'q> {
    pub(crate) fn new(matcher: &'q NameMatcher, limit: Option<usize>, now: i64) -> Self {
        let words = matcher.words();
        let typo_bound = if matcher.tolerance().is_some() {
            Some(BEST_TYPO_SCORE)
        } else if words.is_some_and(|words| words.any_fuzzy) {
            Some(best_score_words(WordsClass::Fuzzy, true))
        } else {
            None
        };
        Self {
            literal: matcher.literal(),
            tolerance: matcher.tolerance(),
            words,
            typo_bound,
            capacity: limit.unwrap_or(usize::MAX),
            now,
            best: BinaryHeap::new(),
            floor: None,
            walked: None,
            scratch: WordsScratch::default(),
        }
    }

    pub(crate) fn helper(&self) -> Self {
        Self {
            best: BinaryHeap::new(),
            walked: None,
            scratch: WordsScratch::default(),
            ..*self
        }
    }

    pub(crate) fn absorb(&mut self, mut helper: Self) {
        self.best.append(&mut helper.best);
        while self.best.len() > self.capacity {
            self.best.pop();
        }
        self.raise_floor();
    }

    fn raise_floor(&mut self) {
        if self.best.len() >= self.capacity {
            let worst = self.best.peek().map(|worst| worst.0.score);
            self.floor = self.floor.max(worst);
        }
    }

    pub(crate) fn settled_above(&self, bound: i32) -> bool {
        self.floor.is_some_and(|floor| floor > bound)
    }

    pub(crate) fn typos_can_enter(&self) -> bool {
        self.capacity > 0
            && self
                .typo_bound
                .is_some_and(|bound| self.floor.is_none_or(|floor| bound >= floor))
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
        let floor = self.floor;
        let score = match (self.literal, self.words) {
            (Some((query, case_sensitive)), _) => {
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
            (None, Some(words)) => {
                let needed = floor.map(|floor| floor - adjustment - hope);
                let Some((class, bonus)) = classify_words(
                    found.name,
                    words,
                    found.distance,
                    !found.is_dir,
                    needed,
                    &mut self.scratch,
                ) else {
                    return;
                };
                class.weight() + bonus
            }
            (None, None) => MatchClass::Substring.weight(),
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
        let score = score + place_adjustment(application, path);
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
        self.raise_floor();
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
        name: &str,
        is_dir: bool,
        attributes: u32,
        modified: Option<i64>,
    ) -> Option<i32> {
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
            || ancestors_of(path),
        );
        ranking
            .best
            .peek()
            .map(|Reverse(candidate)| candidate.score)
    }

    pub fn score_initials(&self, path: &str, name: &str) -> Option<i32> {
        // Not `literal()`: a whole-name search takes no abbreviation.
        let (NameMatcher::Substring {
            query,
            case_sensitive,
        }
        | NameMatcher::Tolerant {
            query,
            case_sensitive,
            ..
        }) = &self.matcher
        else {
            return None;
        };
        let stem = stem_of(name);
        let held = if *case_sensitive {
            stem.contains(query.as_str())
        } else {
            contains_folded(stem, query, &mut String::new())
        };
        // A name that holds the text as typed is not being abbreviated.
        if held {
            return None;
        }
        let class = match matches_initials(stem, query, *case_sensitive)? {
            Initials::Alone => MatchClass::Prefix,
            Initials::Continued => MatchClass::Exact,
        };
        let application = is_application_name(name);
        let bonus = if application { APPLICATION_BONUS } else { 0 };
        let place = place_adjustment(application, ancestry(ancestors_of(path)));
        Some(class.weight() - INITIALS_PENALTY + bonus + place)
    }
}

// As the index places them: empty components (a UNC prefix) are ancestors too.
fn ancestors_of(path: &str) -> impl Iterator<Item = &str> {
    path.trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .skip(1)
}

fn place_adjustment(application: bool, path: Ancestry) -> i32 {
    let mut adjustment = -DEPTH_PENALTY
        .saturating_mul(path.depth.min(1 << 16) as i32)
        .min(MAX_DEPTH_PENALTY);
    if application && path.start_menu {
        adjustment += START_MENU_BONUS;
    }
    if path.noisy {
        adjustment -= NOISY_PENALTY;
    }
    adjustment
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum WordKind {
    Substring,
    Prefix,
    Exact,
}

#[derive(Clone, Copy, Debug)]
struct Occurrence {
    start: usize,
    end: usize,
    kind: WordKind,
}

#[derive(Default)]
struct WordsScratch {
    occurrences: Vec<Occurrence>,
    folded: String,
}

struct Text<'a> {
    name: &'a str,
    same_offsets: Option<&'a str>,
}

impl<'a> Text<'a> {
    fn new(name: &'a str, case_sensitive: bool, folded: &'a mut String) -> Self {
        let same_offsets = if case_sensitive {
            Some(name)
        } else if name.is_ascii() {
            folded.clear();
            folded.push_str(name);
            folded.make_ascii_lowercase();
            Some(folded.as_str())
        } else {
            None
        };
        Self { name, same_offsets }
    }

    fn match_at(&self, at: usize, word: &str) -> Option<(usize, bool)> {
        match self.same_offsets {
            Some(text) => text[at..].starts_with(word).then_some((word.len(), true)),
            None => folded_match(&self.name[at..], word),
        }
    }

    fn next_match(&self, from: usize, word: &str) -> Option<(usize, usize, bool)> {
        match self.same_offsets {
            Some(text) => text[from..].find(word).map(|found| {
                let start = from + found;
                (start, start + word.len(), true)
            }),
            None => self.name[from..].char_indices().find_map(|(offset, _)| {
                let start = from + offset;
                folded_match(&self.name[start..], word)
                    .map(|(length, clean)| (start, start + length, clean))
            }),
        }
    }

    fn after(&self, at: usize) -> usize {
        at + self.name[at..].chars().next().map_or(1, char::len_utf8)
    }
}

fn classify_words(
    name: &str,
    words: &Words,
    distance: usize,
    file: bool,
    needed: Option<i32>,
    scratch: &mut WordsScratch,
) -> Option<(WordsClass, i32)> {
    let hopeless = |class: WordsClass, bonus: i32| {
        needed.is_some_and(|needed| class.weight() + bonus < needed)
    };
    let coverage = coverage_bonus(name, words);
    if distance > 0 {
        let edits = i32::try_from(distance).unwrap_or(i32::MAX);
        let bonus = coverage - EDIT_PENALTY.saturating_mul(edits).min(MAX_EDIT_PENALTY);
        return (!hopeless(WordsClass::Fuzzy, bonus)).then_some((WordsClass::Fuzzy, bonus));
    }
    let placed_bonus = coverage + ORDER_BONUS + ADJACENCY_BONUS;
    let whole_bonus = if file { EXACT_NAME_BONUS } else { 0 };
    if hopeless(WordsClass::Phrase, placed_bonus + whole_bonus) {
        return None;
    }
    let text = Text::new(name, words.case_sensitive, &mut scratch.folded);
    if is_phrase(&text, words) {
        let whole = file && is_whole(&text, words);
        let bonus = placed_bonus + if whole { whole_bonus } else { 0 };
        return (!hopeless(WordsClass::Phrase, bonus)).then_some((WordsClass::Phrase, bonus));
    }
    if hopeless(WordsClass::ExactWords, placed_bonus) {
        return None;
    }
    let occurrences = &mut scratch.occurrences;
    occurrences.clear();
    let mut weakest = WordKind::Exact;
    let mut placed = true;
    for word in &words.words {
        match best_occurrence(&text, &word.text) {
            Some(occurrence) => {
                weakest = weakest.min(occurrence.kind);
                occurrences.push(occurrence);
            }
            None => {
                weakest = WordKind::Substring;
                placed = false;
            }
        }
    }
    let class = match weakest {
        WordKind::Exact => WordsClass::ExactWords,
        WordKind::Prefix => WordsClass::WordPrefix,
        WordKind::Substring => WordsClass::Substring,
    };
    let mut bonus = coverage;
    if placed {
        if occurrences
            .windows(2)
            .all(|pair| pair[0].start < pair[1].start)
        {
            bonus += ORDER_BONUS;
        }
        occurrences.sort_unstable_by_key(|occurrence| (occurrence.start, occurrence.end));
        let adjacent = occurrences.windows(2).all(|pair| {
            pair[0].end <= pair[1].start
                && !name[pair[0].end..pair[1].start]
                    .chars()
                    .any(char::is_alphanumeric)
        });
        if adjacent {
            bonus += ADJACENCY_BONUS;
        }
    }
    (!hopeless(class, bonus)).then_some((class, bonus))
}

fn coverage_bonus(name: &str, words: &Words) -> i32 {
    let length = if name.is_ascii() {
        name.len()
    } else {
        name.chars().count()
    }
    .max(1);
    let share = words.typed.min(length) as f64 / length as f64;
    (f64::from(COVERAGE_BONUS) * share).round() as i32
}

fn is_phrase(text: &Text<'_>, words: &Words) -> bool {
    let Some((first, rest)) = words.words.split_first() else {
        return false;
    };
    let mut from = 0;
    while let Some((start, end, clean)) = text.next_match(from, &first.text) {
        from = text.after(start);
        if !(clean && is_boundary(text.name, start) && is_boundary(text.name, end)) {
            continue;
        }
        let mut end = end;
        let chained = rest
            .iter()
            .all(|word| match next_exact_word(text, end, &word.text) {
                Some(next) => {
                    end = next;
                    true
                }
                None => false,
            });
        if chained {
            return true;
        }
    }
    false
}

fn is_whole(text: &Text<'_>, words: &Words) -> bool {
    let mut end = 0;
    for word in &words.words {
        let Some(next) = next_exact_word(text, end, &word.text) else {
            return false;
        };
        end = next;
    }
    let separators_up_to =
        |limit: usize| end <= limit && !text.name[end..limit].chars().any(char::is_alphanumeric);
    separators_up_to(stem_of(text.name).len()) || separators_up_to(text.name.len())
}

fn next_exact_word(text: &Text<'_>, mut at: usize, word: &str) -> Option<usize> {
    loop {
        if let Some(end) = exact_word_at(text, at, word) {
            return Some(end);
        }
        let character = text.name[at..].chars().next()?;
        if character.is_alphanumeric() {
            return None;
        }
        at += character.len_utf8();
    }
}

fn exact_word_at(text: &Text<'_>, start: usize, word: &str) -> Option<usize> {
    let (length, clean) = text.match_at(start, word)?;
    let end = start + length;
    (clean && is_boundary(text.name, start) && is_boundary(text.name, end)).then_some(end)
}

fn best_occurrence(text: &Text<'_>, word: &str) -> Option<Occurrence> {
    let mut best: Option<Occurrence> = None;
    let mut from = 0;
    while let Some((start, end, clean)) = text.next_match(from, word) {
        from = text.after(start);
        let kind = if !is_boundary(text.name, start) {
            WordKind::Substring
        } else if clean && is_boundary(text.name, end) {
            WordKind::Exact
        } else {
            WordKind::Prefix
        };
        if best.is_none_or(|best| kind > best.kind) {
            best = Some(Occurrence { start, end, kind });
            if kind == WordKind::Exact {
                break;
            }
        }
    }
    best
}

fn folded_match(text: &str, word: &str) -> Option<(usize, bool)> {
    let mut wanted = word.chars();
    let mut expected = wanted.next()?;
    for (at, character) in text.char_indices() {
        let mut buffer = [0; 4];
        let mut folded = fold_chars(character.encode_utf8(&mut buffer));
        while let Some(found) = folded.next() {
            if found != expected {
                return None;
            }
            match wanted.next() {
                Some(next) => expected = next,
                None => return Some((at + character.len_utf8(), folded.next().is_none())),
            }
        }
    }
    None
}

fn is_boundary(name: &str, at: usize) -> bool {
    let (Some(before), Some(after)) = (name[..at].chars().next_back(), name[at..].chars().next())
    else {
        return true;
    };
    before.is_alphanumeric() != after.is_alphanumeric()
        || (before.is_lowercase() && after.is_uppercase())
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
