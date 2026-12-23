use crate::query::{first_key, last_key};
use crate::{build_glob, contains_glob_meta, default_max_edits, fold, fold_chars, trigram_keys};
use crate::{fold_eq, SearchRequest};
use anyhow::Result;
use globset::GlobMatcher;

pub(crate) const RANKED_FUZZY_MIN_CHARS: usize = 3;

pub(crate) enum NameMatcher {
    Any,
    Substring {
        query: String,
        case_sensitive: bool,
    },
    Exact {
        query: String,
        case_sensitive: bool,
    },
    Glob {
        matcher: GlobMatcher,
        folded: bool,
    },
    Fuzzy(Box<FuzzyMatcher>),
    Tolerant {
        query: String,
        case_sensitive: bool,
        fuzzy: Box<FuzzyMatcher>,
        stems: Option<StemFilter>,
    },
    Words(Box<Words>),
}

pub(crate) struct Words {
    pub(crate) words: Vec<Word>,
    checks: Vec<usize>,
    pub(crate) case_sensitive: bool,
    pub(crate) any_fuzzy: bool,
    pub(crate) typed: usize,
}

pub(crate) struct Word {
    pub(crate) text: String,
    fuzzy: Option<FuzzyMatcher>,
    screen: Option<StemFilter>,
}

impl NameMatcher {
    pub(crate) fn compile(request: &SearchRequest) -> Result<(Self, Required)> {
        let Some(query) = request.query.as_deref() else {
            return Ok((Self::Any, Required::default()));
        };
        let case_sensitive = request.case_sensitive;
        if contains_glob_meta(query) {
            if case_sensitive {
                let matcher = build_glob(query, true)?;
                return Ok((
                    Self::Glob {
                        matcher,
                        folded: false,
                    },
                    glob_requirements(query),
                ));
            }
            let unfolded = build_glob(query, false)?;
            // Folding breaks a class whose bounds fold out of order (`[Z-a]`): keep the unfolded one.
            let pattern = fold(query);
            return Ok(match build_glob(&pattern, true) {
                Ok(matcher) => (
                    Self::Glob {
                        matcher,
                        folded: true,
                    },
                    glob_requirements(&pattern),
                ),
                Err(_) => (
                    Self::Glob {
                        matcher: unfolded,
                        folded: false,
                    },
                    Required::default(),
                ),
            });
        }
        if request.multi_word && !request.exact {
            let words: Vec<&str> = query.split_whitespace().collect();
            if words.len() >= 2 {
                return Ok(Words::compile(&words, request));
            }
        }
        let fuzzy =
            request.fuzzy && !(request.rank && query.chars().count() < RANKED_FUZZY_MIN_CHARS);
        if fuzzy {
            let max_edits = request
                .max_edits
                .unwrap_or_else(|| default_max_edits(query));
            let matcher = FuzzyMatcher::new(query, max_edits, case_sensitive);
            if request.rank {
                let stems = matcher.stem_filter();
                return Ok((
                    Self::Tolerant {
                        query: if case_sensitive {
                            query.to_owned()
                        } else {
                            fold(query)
                        },
                        case_sensitive,
                        fuzzy: Box::new(matcher),
                        stems,
                    },
                    Required::literal(query),
                ));
            }
            return Ok((Self::Fuzzy(Box::new(matcher)), Required::default()));
        }
        let required = Required::literal(query);
        let query = if case_sensitive {
            query.to_owned()
        } else {
            fold(query)
        };
        Ok((
            if request.exact {
                Self::Exact {
                    query,
                    case_sensitive,
                }
            } else {
                Self::Substring {
                    query,
                    case_sensitive,
                }
            },
            required,
        ))
    }

    #[cfg(test)]
    pub(crate) fn distance(&self, name: &str, scratch: &mut String) -> Option<usize> {
        self.distance_with(name, None, true, scratch)
    }

    pub(crate) fn distance_with(
        &self,
        name: &str,
        signature: Option<u32>,
        typos: bool,
        scratch: &mut String,
    ) -> Option<usize> {
        let matched = match self {
            Self::Tolerant {
                query,
                case_sensitive,
                fuzzy,
                stems,
            } => {
                let contained = if *case_sensitive {
                    name.contains(query.as_str())
                } else {
                    contains_folded(name, query, scratch)
                };
                if contained {
                    return Some(0);
                }
                if !typos {
                    return None;
                }
                if let (Some(filter), Some(signature)) = (stems, signature) {
                    if !filter.admits(signature) {
                        return None;
                    }
                }
                return fuzzy.distance(name);
            }
            Self::Any => true,
            Self::Substring {
                query,
                case_sensitive: true,
            } => name.contains(query.as_str()),
            Self::Substring { query, .. } => contains_folded(name, query, scratch),
            Self::Exact {
                query,
                case_sensitive: true,
            } => name == query,
            Self::Exact { query, .. } => fold_eq(name, query),
            Self::Glob {
                matcher,
                folded: false,
            } => matcher.is_match(name),
            Self::Glob { matcher, .. } => {
                fold_into(name, scratch);
                matcher.is_match(scratch.as_str())
            }
            Self::Fuzzy(matcher) => return matcher.distance(name),
            Self::Words(words) => return words.distance(name, signature, typos, scratch),
        };
        matched.then_some(0)
    }

    pub(crate) fn words(&self) -> Option<&Words> {
        match self {
            Self::Words(words) => Some(words),
            _ => None,
        }
    }

    pub(crate) fn as_fuzzy(&self) -> Option<&FuzzyMatcher> {
        match self {
            Self::Fuzzy(matcher) => Some(matcher),
            _ => None,
        }
    }

    pub(crate) fn tolerance(&self) -> Option<&FuzzyMatcher> {
        match self {
            Self::Tolerant { fuzzy, .. } => Some(fuzzy),
            _ => None,
        }
    }

    pub(crate) fn literal(&self) -> Option<(&str, bool)> {
        match self {
            Self::Substring {
                query,
                case_sensitive,
            }
            | Self::Exact {
                query,
                case_sensitive,
            }
            | Self::Tolerant {
                query,
                case_sensitive,
                ..
            } => Some((query, *case_sensitive)),
            _ => None,
        }
    }
}

pub(crate) fn fold_into(value: &str, out: &mut String) {
    out.clear();
    if value.is_ascii() {
        out.push_str(value);
        out.make_ascii_lowercase();
    } else {
        out.extend(fold_chars(value));
    }
}

pub(crate) fn contains_folded(name: &str, query: &str, scratch: &mut String) -> bool {
    if name.is_ascii() {
        return query.is_ascii() && ascii_contains_folded(name.as_bytes(), query.as_bytes());
    }
    fold_into(name, scratch);
    scratch.contains(query)
}

impl Words {
    fn compile(words: &[&str], request: &SearchRequest) -> (NameMatcher, Required) {
        let typed = words.iter().map(|word| word.chars().count()).sum();
        let mut required = Required::default();
        let words: Vec<Word> = words
            .iter()
            .map(|&word| {
                required.grams.extend(trigram_keys(&fold(word)));
                Word::new(word, request)
            })
            .collect();
        let any_fuzzy = words.iter().any(|word| word.fuzzy.is_some());
        let mut checks: Vec<usize> = (0..words.len()).collect();
        checks.sort_by_key(|&at| words[at].fuzzy.is_some());
        let words = Self {
            words,
            checks,
            case_sensitive: request.case_sensitive,
            any_fuzzy,
            typed,
        };
        (NameMatcher::Words(Box::new(words)), required.normalized())
    }

    fn distance(
        &self,
        name: &str,
        signature: Option<u32>,
        typos: bool,
        scratch: &mut String,
    ) -> Option<usize> {
        let folded = !self.case_sensitive && !name.is_ascii();
        if folded {
            fold_into(name, scratch);
        }
        let mut total = 0;
        for word in self.checks.iter().map(|&at| &self.words[at]) {
            let text = word.text.as_str();
            let literal = if self.case_sensitive {
                name.contains(text)
            } else if folded {
                scratch.contains(text)
            } else {
                text.is_ascii() && ascii_contains_folded(name.as_bytes(), text.as_bytes())
            };
            if literal {
                continue;
            }
            let fuzzy = word.fuzzy.as_ref().filter(|_| typos)?;
            if let (Some(screen), Some(signature)) = (&word.screen, signature) {
                if !screen.admits(signature) {
                    return None;
                }
            }
            total += fuzzy.prefix_distance(name)?;
        }
        Some(total)
    }
}

impl Word {
    fn new(word: &str, request: &SearchRequest) -> Self {
        let case_sensitive = request.case_sensitive;
        let fuzzy = (request.fuzzy && word.chars().count() >= RANKED_FUZZY_MIN_CHARS)
            .then(|| {
                let max_edits = request.max_edits.unwrap_or_else(|| default_max_edits(word));
                FuzzyMatcher::new(word, max_edits, case_sensitive)
            })
            .and_then(FuzzyMatcher::for_prefixes);
        Self {
            text: if case_sensitive {
                word.to_owned()
            } else {
                fold(word)
            },
            screen: fuzzy.as_ref().and_then(FuzzyMatcher::prefix_filter),
            fuzzy,
        }
    }

    #[cfg(test)]
    pub(crate) fn is_fuzzy(&self) -> bool {
        self.fuzzy.is_some()
    }
}

pub(crate) fn word_starts(name: &str) -> impl Iterator<Item = usize> + '_ {
    let mut previous: Option<char> = None;
    name.char_indices().filter_map(move |(at, character)| {
        let before = previous.replace(character)?;
        let starts = (!before.is_alphanumeric() && character.is_alphanumeric())
            || (before.is_lowercase() && character.is_uppercase());
        starts.then_some(at)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Initials {
    Continued,
    Alone,
}

pub(crate) fn matches_initials(name: &str, query: &str, case_sensitive: bool) -> Option<Initials> {
    // A character never folds to more characters than its UTF-8 bytes.
    let length = query.chars().take(name.len() + 1).count();
    if length < 2 || length > name.len() {
        return None;
    }
    let query: Vec<char> = query.chars().collect();
    let mut reached = vec![None; query.len() + 1];
    reached[0] = Some(Initials::Alone);
    let mut starts = std::iter::once(0).chain(word_starts(name)).peekable();
    while let Some(start) = starts.next() {
        let word = &name[start..starts.peek().copied().unwrap_or(name.len())];
        let end = word.find(|character: char| !character.is_alphanumeric());
        let word = &word[..end.unwrap_or(word.len())];
        let first = word.chars().next().map_or(0, |first| {
            if case_sensitive {
                1
            } else {
                first.to_lowercase().count()
            }
        });
        // Backwards, so that a word serves one chunk only.
        for at in (0..query.len()).rev() {
            let Some(so_far) = reached[at] else {
                continue;
            };
            let shared = if case_sensitive {
                common_prefix(word.chars(), &query[at..])
            } else {
                common_prefix(fold_chars(word), &query[at..])
            };
            let ends = reached.iter_mut().enumerate().skip(at + 1).take(shared);
            for (end, cell) in ends {
                // A single chunk would be a prefix of one word, not initials.
                if at == 0 && end == query.len() {
                    continue;
                }
                let kind = if end - at > first {
                    Initials::Continued
                } else {
                    so_far
                };
                *cell = (*cell).max(Some(kind));
            }
        }
    }
    reached[query.len()]
}

fn common_prefix(text: impl Iterator<Item = char>, query: &[char]) -> usize {
    text.zip(query)
        .take_while(|(found, wanted)| found == *wanted)
        .count()
}

fn ascii_contains_folded(haystack: &[u8], needle: &[u8]) -> bool {
    let Some(&first) = needle.first() else {
        return true;
    };
    if needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|window| {
        window[0].to_ascii_lowercase() == first && window.eq_ignore_ascii_case(needle)
    })
}

pub(crate) fn stem_of(name: &str) -> &str {
    if name == ".." {
        return name;
    }
    match name.rfind('.') {
        None | Some(0) => name,
        Some(dot) => &name[..dot],
    }
}

pub(crate) fn extension_of(name: &str) -> &str {
    if name == ".." {
        return "";
    }
    match name.rfind('.') {
        None | Some(0) => "",
        Some(dot) => &name[dot + 1..],
    }
}

const SIGNATURE_LENGTH_SHIFT: u32 = 26;
const SIGNATURE_CLASSES: u32 = 26;
const SIGNATURE_LONGEST: u32 = 63;

fn character_class(character: char) -> u32 {
    if character.is_ascii_lowercase() {
        character as u32 - 'a' as u32
    } else {
        ((character as u32).wrapping_mul(0x9E37_79B1) >> 27) % SIGNATURE_CLASSES
    }
}

pub(crate) fn stem_signature(folded_name: &str) -> u32 {
    let mut classes = 0u32;
    let mut length = 0u32;
    for character in stem_of(folded_name).chars() {
        classes |= 1 << character_class(character);
        length += 1;
    }
    (length.min(SIGNATURE_LONGEST) << SIGNATURE_LENGTH_SHIFT) | classes
}

pub(crate) struct StemFilter {
    shortest: u32,
    longest: u32,
    classes: u32,
    max_missing: u32,
}

impl StemFilter {
    pub(crate) fn admits(&self, signature: u32) -> bool {
        let length = signature >> SIGNATURE_LENGTH_SHIFT;
        (self.shortest..=self.longest).contains(&length)
            && (self.classes & !signature).count_ones() <= self.max_missing
    }
}

const WORD: usize = 64;

pub(crate) struct FuzzyMatcher {
    pattern: Vec<char>,
    max_edits: usize,
    case_sensitive: bool,
    whole_name: bool,
    ascii: [u64; 128],
    other: Vec<(char, u64)>,
}

impl FuzzyMatcher {
    pub(crate) fn new(query: &str, max_edits: usize, case_sensitive: bool) -> Self {
        let pattern: Vec<char> = if case_sensitive {
            query.chars().collect()
        } else {
            fold_chars(query).collect()
        };
        let mut ascii = [0u64; 128];
        let mut other: Vec<(char, u64)> = Vec::new();
        for (position, &character) in pattern.iter().enumerate().take(WORD) {
            let bit = 1u64 << position;
            if character.is_ascii() {
                ascii[character as usize] |= bit;
                if !case_sensitive {
                    ascii[character.to_ascii_uppercase() as usize] |= bit;
                }
            } else if let Some((_, mask)) = other.iter_mut().find(|(known, _)| *known == character)
            {
                *mask |= bit;
            } else {
                other.push((character, bit));
            }
        }
        Self {
            pattern,
            max_edits,
            case_sensitive,
            whole_name: query.contains('.'),
            ascii,
            other,
        }
    }

    pub(crate) fn folded_query(&self) -> String {
        fold(&self.pattern.iter().collect::<String>())
    }

    pub(crate) fn max_edits(&self) -> usize {
        self.max_edits
    }

    pub(crate) fn stem_filter(&self) -> Option<StemFilter> {
        self.screen(u32::saturating_add)
    }

    fn prefix_filter(&self) -> Option<StemFilter> {
        self.screen(|_, _| u32::MAX)
    }

    fn screen(&self, longest: impl FnOnce(u32, u32) -> u32) -> Option<StemFilter> {
        if self.case_sensitive || self.whole_name {
            return None;
        }
        let length = u32::try_from(self.pattern.len()).unwrap_or(u32::MAX);
        let budget = u32::try_from(self.max_edits).unwrap_or(u32::MAX);
        Some(StemFilter {
            shortest: length.saturating_sub(budget).min(SIGNATURE_LONGEST),
            longest: longest(length, budget),
            classes: self.pattern.iter().fold(0, |classes, &character| {
                classes | 1 << character_class(character)
            }),
            max_missing: budget,
        })
    }

    fn for_prefixes(mut self) -> Option<Self> {
        let length = self.pattern.len();
        self.max_edits = self.max_edits.min(length);
        (length <= WORD && self.max_edits > 0).then_some(self)
    }

    pub(crate) fn prefix_distance(&self, name: &str) -> Option<usize> {
        let target = if self.whole_name { name } else { stem_of(name) };
        let length = self.pattern.len();
        // A character never folds to more characters than its UTF-8 bytes.
        if target.len() + self.max_edits < length {
            return None;
        }
        let longest = length + self.max_edits;
        let ascii = target.is_ascii();
        let mut best = usize::MAX;
        for start in std::iter::once(0).chain(word_starts(target)) {
            let rest = &target[start..];
            if rest.len() + self.max_edits < length {
                break;
            }
            let distance = if ascii {
                self.prefix_columns(rest.bytes().map(|byte| self.ascii[byte as usize]), longest)
            } else if self.case_sensitive {
                self.prefix_columns(rest.chars().map(|character| self.mask(character)), longest)
            } else {
                self.prefix_columns(
                    fold_chars(rest).map(|character| self.mask(character)),
                    longest,
                )
            };
            best = best.min(distance);
            if best == 0 {
                break;
            }
        }
        (best <= self.max_edits).then_some(best)
    }

    fn prefix_columns(&self, text: impl Iterator<Item = u64>, longest: usize) -> usize {
        let budget = self.max_edits;
        let mut absent = 0;
        // Each character absent from the pattern costs an edit, so a longer prefix cannot recover.
        let text = text.take(longest).take_while(move |&mask| {
            absent += usize::from(mask == 0);
            absent <= budget
        });
        let mut best = usize::MAX;
        for distance in Columns::new(self.pattern.len(), text) {
            best = best.min(distance);
            if best == 0 {
                break;
            }
        }
        best
    }

    pub(crate) fn distance(&self, name: &str) -> Option<usize> {
        let target = if self.whole_name { name } else { stem_of(name) };
        let length = self.pattern.len();
        // A character never folds to more characters than its UTF-8 bytes.
        if target.len() + self.max_edits < length {
            return None;
        }
        let longest = length + self.max_edits;
        let distance = if target.is_ascii() {
            if target.len() > longest {
                return None;
            }
            if length > WORD {
                self.table_distance(target)
            } else {
                self.word_distance(target.bytes().map(|byte| self.ascii[byte as usize]))
            }
        } else {
            let count = if self.case_sensitive {
                target.chars().count()
            } else {
                fold_chars(target).count()
            };
            if count > longest || count + self.max_edits < length {
                return None;
            }
            if length > WORD {
                self.table_distance(target)
            } else if self.case_sensitive {
                self.word_distance(target.chars().map(|character| self.mask(character)))
            } else {
                self.word_distance(fold_chars(target).map(|character| self.mask(character)))
            }
        };
        (distance <= self.max_edits).then_some(distance)
    }

    fn mask(&self, character: char) -> u64 {
        if character.is_ascii() {
            return self.ascii[character as usize];
        }
        self.other
            .iter()
            .find(|(known, _)| *known == character)
            .map_or(0, |(_, mask)| *mask)
    }

    fn word_distance(&self, text: impl Iterator<Item = u64>) -> usize {
        let length = self.pattern.len();
        Columns::new(length, text).fold(length, |_, distance| distance)
    }

    fn table_distance(&self, target: &str) -> usize {
        let pattern: String = self.pattern.iter().collect();
        if self.case_sensitive {
            strsim::osa_distance(&pattern, target)
        } else {
            strsim::osa_distance(&pattern, &fold(target))
        }
    }
}

struct Columns<I> {
    text: I,
    last: u64,
    vp: u64,
    vn: u64,
    d0: u64,
    previous: u64,
    distance: usize,
}

impl<I: Iterator<Item = u64>> Columns<I> {
    fn new(length: usize, text: I) -> Self {
        debug_assert!((1..=WORD).contains(&length));
        Self {
            text,
            last: 1u64 << (length - 1),
            vp: u64::MAX,
            vn: 0,
            d0: 0,
            previous: 0,
            distance: length,
        }
    }
}

impl<I: Iterator<Item = u64>> Iterator for Columns<I> {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        let matches = self.text.next()?;
        let swapped = ((!self.d0 & matches) << 1) & self.previous;
        self.d0 =
            (((matches & self.vp).wrapping_add(self.vp)) ^ self.vp) | matches | self.vn | swapped;
        let hp = self.vn | !(self.d0 | self.vp);
        let hn = self.d0 & self.vp;
        if hp & self.last != 0 {
            self.distance += 1;
        }
        if hn & self.last != 0 {
            self.distance -= 1;
        }
        let hp = (hp << 1) | 1;
        let hn = hn << 1;
        self.vp = hn | !(self.d0 | hp);
        self.vn = hp & self.d0;
        self.previous = matches;
        Some(self.distance)
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Required {
    pub(crate) grams: Vec<u64>,
    pub(crate) anchors: Vec<u64>,
    pub(crate) any_of: Vec<Vec<Required>>,
}

impl Required {
    pub(crate) fn literal(text: &str) -> Self {
        Self {
            grams: trigram_keys(&fold(text)),
            ..Self::default()
        }
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = &u64> {
        self.grams.iter().chain(&self.anchors)
    }

    pub(crate) fn extensions(extensions: &[String]) -> Self {
        let alternatives: Vec<Required> = extensions
            .iter()
            .map(|extension| Self::literal(&format!(".{extension}")))
            .collect();
        let mut required = Self::default();
        if !alternatives.is_empty() && alternatives.iter().all(|one| !one.is_unconstrained()) {
            required.any_of.push(alternatives);
        }
        required
    }

    pub(crate) fn is_unconstrained(&self) -> bool {
        self.grams.is_empty() && self.anchors.is_empty() && self.any_of.is_empty()
    }

    fn normalized(mut self) -> Self {
        self.grams.sort_unstable();
        self.grams.dedup();
        self.any_of
            .retain(|group| group.iter().all(|one| !one.is_unconstrained()));
        self
    }
}

pub(crate) fn glob_requirements(pattern: &str) -> Required {
    if pattern.contains('\\') {
        // A backslash escapes the next character on some platforms and separates paths on others.
        return Required::default();
    }
    let mut characters = pattern.chars().peekable();
    match glob_sequence(&mut characters, 0) {
        Some(required) if characters.peek().is_none() => required,
        _ => Required::default(),
    }
}

type Characters<'a> = std::iter::Peekable<std::str::Chars<'a>>;

const MAX_GLOB_DEPTH: usize = 16;

fn glob_sequence(characters: &mut Characters<'_>, depth: usize) -> Option<Required> {
    if depth > MAX_GLOB_DEPTH {
        return None;
    }
    let mut required = Required::default();
    let leading = characters.peek().copied();
    let mut run = String::new();
    let end_run = |run: &mut String, required: &mut Required| {
        required.grams.extend(trigram_keys(&fold(run)));
        run.clear();
    };
    while let Some(&character) = characters.peek() {
        match character {
            ',' | '}' if depth > 0 => break,
            '*' | '?' => {
                characters.next();
                end_run(&mut run, &mut required);
            }
            '[' => {
                characters.next();
                end_run(&mut run, &mut required);
                skip_class(characters)?;
            }
            '{' => {
                characters.next();
                end_run(&mut run, &mut required);
                let mut alternatives = Vec::new();
                loop {
                    alternatives.push(glob_sequence(characters, depth + 1)?);
                    match characters.next()? {
                        ',' => {}
                        '}' => break,
                        _ => return None,
                    }
                }
                required.any_of.push(alternatives);
            }
            literal => {
                characters.next();
                run.push(literal);
            }
        }
    }
    if depth == 0 {
        required.anchors = anchor_keys(leading, run.chars().next_back());
    }
    end_run(&mut run, &mut required);
    Some(required.normalized())
}

fn anchor_keys(first: Option<char>, last: Option<char>) -> Vec<u64> {
    let literal = |character: &char| {
        !matches!(
            character,
            '*' | '?' | '[' | ']' | '{' | '}' | ',' | '/' | '\\'
        )
    };
    let folded = |character: char| fold(character.encode_utf8(&mut [0; 4]));
    let mut keys = Vec::new();
    keys.extend(
        first
            .filter(literal)
            .and_then(|character| folded(character).chars().next())
            .map(first_key),
    );
    keys.extend(
        last.filter(literal)
            .and_then(|character| folded(character).chars().next_back())
            .map(last_key),
    );
    keys
}

fn skip_class(characters: &mut Characters<'_>) -> Option<()> {
    if matches!(characters.peek(), Some('!' | '^')) {
        characters.next();
    }
    let mut first = true;
    loop {
        if characters.next()? == ']' && !first {
            return Some(());
        }
        first = false;
    }
}

#[cfg(test)]
mod tests;
