//! Compiled name queries.
//!
//! A search prepares its query once: the text is case-folded, a wildcard is
//! compiled, a fuzzy pattern gets its bit masks. Checking a candidate name
//! then allocates nothing (non-ASCII names are folded into a buffer the
//! search reuses).
//!
//! Case-insensitive matching uses `fold`, the folding behind the trigram
//! index, for every kind of query. A name the matcher accepts therefore
//! always contains the trigrams the candidate filter asked for.

use crate::{build_glob, contains_glob_meta, default_max_edits, fold, fold_chars, trigram_keys};
use crate::{fold_eq, SearchRequest};
use anyhow::Result;
use globset::GlobMatcher;

/// The shortest query (in characters) a ranked search matches fuzzily;
/// shorter ones match as substrings. Plain `--fuzzy` has no such minimum.
pub(crate) const RANKED_FUZZY_MIN_CHARS: usize = 3;

/// What a search requires of an entry's name.
pub(crate) enum NameMatcher {
    /// No query: every name matches.
    Any,
    /// `query` is folded unless the search is case-sensitive.
    Substring {
        query: String,
        case_sensitive: bool,
    },
    Exact {
        query: String,
        case_sensitive: bool,
    },
    /// With `folded`, the pattern was folded and compiled case-sensitively,
    /// and is matched against the folded name.
    Glob {
        matcher: GlobMatcher,
        folded: bool,
    },
    Fuzzy(Box<FuzzyMatcher>),
    /// A ranked fuzzy query: names that contain the query (folded unless
    /// the search is case-sensitive) or whose stem is within the fuzzy
    /// budget. On its own the fuzzy part would lose the names a query is
    /// the beginning of (`disc` is three edits from `Discord`).
    Tolerant {
        query: String,
        case_sensitive: bool,
        fuzzy: Box<FuzzyMatcher>,
        /// The fuzzy part's signature test, when signatures apply.
        stems: Option<StemFilter>,
    },
}

impl NameMatcher {
    /// The matcher for `request` (already validated) and the trigrams every
    /// name it accepts must contain.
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
            // Reject an invalid pattern as written, then prefer the folded
            // form. Folding can only break a pattern through a character
            // class whose bounds fold out of order (`[Z-a]`); such a
            // pattern keeps the pattern compiler's own case folding and
            // gets no trigram filter.
            let unfolded = build_glob(query, false)?;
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
        // A ranked query shorter than this is not fuzzy: one edit away from
        // one or two characters is nearly every short name.
        let fuzzy =
            request.fuzzy && !(request.rank && query.chars().count() < RANKED_FUZZY_MIN_CHARS);
        if fuzzy {
            let max_edits = request
                .max_edits
                .unwrap_or_else(|| default_max_edits(query));
            let matcher = FuzzyMatcher::new(query, max_edits, case_sensitive);
            if request.rank {
                // The substring part takes its candidates from the
                // trigrams it requires, the fuzzy part from shared ones.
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
            // Fuzzy candidates come from counting shared trigrams instead.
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

    /// Whether `name` matches, as the fuzzy edit distance (zero for every
    /// other kind of query, and for a ranked fuzzy query whose name
    /// contains it). `scratch` is reused between calls.
    #[cfg(test)]
    pub(crate) fn distance(&self, name: &str, scratch: &mut String) -> Option<usize> {
        self.distance_with(name, None, true, scratch)
    }

    /// `distance`, given the stored stem signature of `name` when there is
    /// one, which spares a ranked fuzzy query most edit distances. Without
    /// `typos`, a ranked fuzzy query accepts only names that contain it
    /// (the ranking has nothing a typo could still beat).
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
        };
        matched.then_some(0)
    }

    /// The matcher of an unranked fuzzy query, whose every match is within
    /// its budget.
    pub(crate) fn as_fuzzy(&self) -> Option<&FuzzyMatcher> {
        match self {
            Self::Fuzzy(matcher) => Some(matcher),
            _ => None,
        }
    }

    /// The fuzzy part of a ranked fuzzy query.
    pub(crate) fn tolerance(&self) -> Option<&FuzzyMatcher> {
        match self {
            Self::Tolerant { fuzzy, .. } => Some(fuzzy),
            _ => None,
        }
    }

    /// The text a name is compared with, folded unless the search is
    /// case-sensitive, and whether it is; `None` for a query that is not
    /// literal text (none at all, a wildcard, an unranked fuzzy query).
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

/// `fold(value)` written into `out`, replacing its contents.
pub(crate) fn fold_into(value: &str, out: &mut String) {
    out.clear();
    if value.is_ascii() {
        out.push_str(value);
        out.make_ascii_lowercase();
    } else {
        out.extend(fold_chars(value));
    }
}

/// Whether `fold(name)` contains `query`, which is already folded.
pub(crate) fn contains_folded(name: &str, query: &str, scratch: &mut String) -> bool {
    if name.is_ascii() {
        // Folding ASCII yields ASCII, which holds no other character.
        return query.is_ascii() && ascii_contains_folded(name.as_bytes(), query.as_bytes());
    }
    fold_into(name, scratch);
    scratch.contains(query)
}

/// Whether ASCII `haystack` contains lowercase ASCII `needle`, ignoring case.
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

/// The name without its extension, as `Path::file_stem` defines it for one
/// path component: the text before the last dot, or the whole name when
/// that dot leads it (`.gitignore`) or there is none.
pub(crate) fn stem_of(name: &str) -> &str {
    if name == ".." {
        return name;
    }
    match name.rfind('.') {
        None | Some(0) => name,
        Some(dot) => &name[..dot],
    }
}

/// The extension as `Path::extension` defines it, or the empty text.
pub(crate) fn extension_of(name: &str) -> &str {
    if name == ".." {
        return "";
    }
    match name.rfind('.') {
        None | Some(0) => "",
        Some(dot) => &name[dot + 1..],
    }
}

/// A stem signature keeps the stem's length above this many bits of
/// character classes.
const SIGNATURE_LENGTH_SHIFT: u32 = 26;
const SIGNATURE_CLASSES: u32 = 26;
/// The longest length a signature records; longer stems are stored as this.
const SIGNATURE_LONGEST: u32 = 63;

/// One of 26 classes for a character: its own for each ASCII letter, and
/// a hashed one for everything else.
fn character_class(character: char) -> u32 {
    if character.is_ascii_lowercase() {
        character as u32 - 'a' as u32
    } else {
        ((character as u32).wrapping_mul(0x9E37_79B1) >> 27) % SIGNATURE_CLASSES
    }
}

/// A 32-bit summary of the stem of a name that is already folded: its
/// length in characters (at most `SIGNATURE_LONGEST`) and which character
/// classes occur in it. The index stores one per record, so a fuzzy search
/// over every record reads four bytes for most of them instead of their
/// names; see `StemFilter`.
pub(crate) fn stem_signature(folded_name: &str) -> u32 {
    let mut classes = 0u32;
    let mut length = 0u32;
    for character in stem_of(folded_name).chars() {
        classes |= 1 << character_class(character);
        length += 1;
    }
    (length.min(SIGNATURE_LONGEST) << SIGNATURE_LENGTH_SHIFT) | classes
}

/// What a stem signature must show for its name to be within a fuzzy
/// query's edit budget. Two facts about `k` edits make it safe: lengths
/// differ by at most `k`, and at most `k` distinct characters of the query
/// can be missing from the name, since each of them costs an edit wherever
/// it stands in the query (a swap removes none). Every name it admits is
/// still checked by the matcher.
pub(crate) struct StemFilter {
    shortest: u32,
    longest: u32,
    classes: u32,
    max_missing: u32,
}

impl StemFilter {
    pub(crate) fn admits(&self, signature: u32) -> bool {
        // A recorded length of `SIGNATURE_LONGEST` means that or more,
        // which `shortest` allows for by never exceeding it.
        let length = signature >> SIGNATURE_LENGTH_SHIFT;
        (self.shortest..=self.longest).contains(&length)
            && (self.classes & !signature).count_ones() <= self.max_missing
    }
}

/// Patterns of at most this many characters use the bit-parallel distance.
const WORD: usize = 64;

/// A fuzzy query: names whose stem (or whole name, for a query containing a
/// dot) is within `max_edits` OSA edits of it (insert, delete, substitute,
/// or swap two adjacent characters).
///
/// The distance is computed with the bit-vector algorithm of Hyyro (2003),
/// "A Bit-Vector Algorithm for Computing Levenshtein and Damerau Edit
/// Distances": a column of the dynamic-programming table is kept as a few
/// machine words, so one name costs a handful of word operations per
/// character and no memory. Queries longer than a word fall back to the
/// table.
pub(crate) struct FuzzyMatcher {
    /// The query's characters, folded unless the search is case-sensitive.
    pattern: Vec<char>,
    max_edits: usize,
    case_sensitive: bool,
    /// The query has a dot, so it is compared with whole names.
    whole_name: bool,
    /// For each ASCII character, the pattern positions holding it. When
    /// case is ignored both cases of a letter share one mask.
    ascii: [u64; 128],
    /// The same for the pattern's other characters.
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

    /// The folded query text, whose trigrams select candidates.
    pub(crate) fn folded_query(&self) -> String {
        fold(&self.pattern.iter().collect::<String>())
    }

    pub(crate) fn max_edits(&self) -> usize {
        self.max_edits
    }

    /// The signature test for this query, when stored signatures apply to
    /// it: they describe folded stems, so not to a case-sensitive query
    /// nor to one compared with whole names.
    pub(crate) fn stem_filter(&self) -> Option<StemFilter> {
        if self.case_sensitive || self.whole_name {
            return None;
        }
        let length = u32::try_from(self.pattern.len()).unwrap_or(u32::MAX);
        let budget = u32::try_from(self.max_edits).unwrap_or(u32::MAX);
        Some(StemFilter {
            shortest: length.saturating_sub(budget).min(SIGNATURE_LONGEST),
            longest: length.saturating_add(budget),
            classes: self.pattern.iter().fold(0, |classes, &character| {
                classes | 1 << character_class(character)
            }),
            max_missing: budget,
        })
    }

    /// The distance from the query to `name`, if within the edit budget.
    pub(crate) fn distance(&self, name: &str) -> Option<usize> {
        let target = if self.whole_name { name } else { stem_of(name) };
        let length = self.pattern.len();
        // The distance is at least the difference in length. A character
        // never folds to more characters than its UTF-8 bytes, so the byte
        // length bounds the folded length from above.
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

    /// Hyyro's algorithm. `text` yields, for each character of the target,
    /// the pattern positions holding that character. The pattern must fit
    /// one word and be non-empty.
    ///
    /// `vp`/`vn` hold where the current column increases/decreases going
    /// down, `d0` where the diagonal step is free, `hp`/`hn` the horizontal
    /// differences; `distance` follows the column's last cell.
    fn word_distance(&self, text: impl Iterator<Item = u64>) -> usize {
        let length = self.pattern.len();
        debug_assert!((1..=WORD).contains(&length));
        let last = 1u64 << (length - 1);
        let mut vp = u64::MAX;
        let mut vn = 0u64;
        let mut d0 = 0u64;
        let mut previous = 0u64;
        let mut distance = length;
        for matches in text {
            // A swap: this character matches the pattern one position
            // back, and the previous one matched this position.
            let swapped = ((!d0 & matches) << 1) & previous;
            d0 = (((matches & vp).wrapping_add(vp)) ^ vp) | matches | vn | swapped;
            let hp = vn | !(d0 | vp);
            let hn = d0 & vp;
            if hp & last != 0 {
                distance += 1;
            }
            if hn & last != 0 {
                distance -= 1;
            }
            // The first row of the table counts insertions: shift in a one.
            let hp = (hp << 1) | 1;
            let hn = hn << 1;
            vp = hn | !(d0 | hp);
            vn = hp & d0;
            previous = matches;
        }
        distance
    }

    /// Dynamic-programming fallback for patterns longer than a word.
    fn table_distance(&self, target: &str) -> usize {
        let pattern: String = self.pattern.iter().collect();
        if self.case_sensitive {
            strsim::osa_distance(&pattern, target)
        } else {
            strsim::osa_distance(&pattern, &fold(target))
        }
    }
}

/// Trigrams that every name matching a query must contain: all of `grams`
/// and, for each group in `any_of`, every trigram of at least one of its
/// alternatives.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Required {
    pub(crate) grams: Vec<u64>,
    pub(crate) any_of: Vec<Vec<Required>>,
}

impl Required {
    /// The trigrams of a text that names must contain, ignoring case.
    pub(crate) fn literal(text: &str) -> Self {
        Self {
            grams: trigram_keys(&fold(text)),
            any_of: Vec::new(),
        }
    }

    /// Names must end with one of `extensions` (given without their dot).
    /// An extension of one character has no trigram, so a list holding one
    /// requires nothing.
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
        self.grams.is_empty() && self.any_of.is_empty()
    }

    /// Sort the trigrams and drop groups that require nothing.
    fn normalized(mut self) -> Self {
        self.grams.sort_unstable();
        self.grams.dedup();
        self.any_of
            .retain(|group| group.iter().all(|one| !one.is_unconstrained()));
        self
    }
}

/// The literal text a wildcard pattern requires, as trigrams (Cox, "Regular
/// Expression Matching with a Trigram Index", 2012, applied to globs).
///
/// A run of literal characters must appear in the name as it is written, so
/// every run of three or more contributes its trigrams. `*`, `?` and
/// `[...]` end a run; `{a,b}` requires one of its alternatives. The pattern
/// is one that `build_glob` accepted. Anything this does not understand
/// requires nothing, which is always safe: the candidates are then every
/// record, and each candidate is checked by the compiled pattern anyway.
pub(crate) fn glob_requirements(pattern: &str) -> Required {
    // A backslash escapes the next character on some platforms and is a
    // path separator on others.
    if pattern.contains('\\') {
        return Required::default();
    }
    let mut characters = pattern.chars().peekable();
    match glob_sequence(&mut characters, 0) {
        Some(required) if characters.peek().is_none() => required,
        _ => Required::default(),
    }
}

type Characters<'a> = std::iter::Peekable<std::str::Chars<'a>>;

/// Deeper nesting than any real pattern; beyond it nothing is required.
const MAX_GLOB_DEPTH: usize = 16;

/// Parse up to the end of the pattern or, inside braces, up to the `,` or
/// `}` ending this alternative (which is left unread).
fn glob_sequence(characters: &mut Characters<'_>, depth: usize) -> Option<Required> {
    if depth > MAX_GLOB_DEPTH {
        return None;
    }
    let mut required = Required::default();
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
    end_run(&mut run, &mut required);
    Some(required.normalized())
}

/// Skip a character class whose `[` was just read. A `]` directly after
/// the bracket (or its negation mark) is a member, not the end.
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
