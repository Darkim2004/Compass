//! Ranked search (`SearchRequest::rank`).
//!
//! A ranked search does not stop at its limit: every match is scored, and
//! the best `limit` are kept in a bounded heap. The score comes from the
//! name, the slot and the names of the match's ancestors, which the index
//! walks without building a path. So a kept match has its final score, the
//! heap holds exactly `limit`, and paths are rebuilt only for the matches
//! returned. Once the heap is full, a match is classified only as far as it
//! could still beat the worst one kept, and its ancestors are walked only
//! if it still can then, so the many weak matches of a short query cost a
//! comparison or two each. The result is the same as scoring and sorting
//! every match (checked by a test in `index.rs`).
//!
//! The score is the match class, which dominates, plus adjustments that
//! only order names within a class:
//!
//! - **class**, best first: exact (the whole name, or its stem: `discord`
//!   finds `Discord.exe`; for an application, also a stem that ends with
//!   the query at a word start: `chrome` finds `Google Chrome.lnk`,
//!   `terminal` finds `WindowsTerminal.exe`), prefix, word start (after a
//!   character that is not a letter or digit, or at a camelCase hump), one
//!   fuzzy edit, plain substring, two or more fuzzy edits. A query that is
//!   not literal text (none, or a wildcard) puts every match in one class;
//! - **bonuses**: an exact name over an exact stem, applications
//!   (`.exe`, `.lnk`, `.appref-ms`) and more so under a Start Menu's
//!   `Programs` folder, and a recent modification. Folders get neither the
//!   exact-name nor the recency bonus: a folder's name has no extension to
//!   tell it from a stem, and its modification time changes whenever its
//!   contents do;
//! - **penalties**: depth, hidden or system attributes, and ancestors
//!   that hold noise or copies rather than things people look for
//!   (`WinSxS`, `SysWOW64`, the recycle bin, temporary files, recent-item
//!   shortcuts, `node_modules`, `.git`, `target`).
//!
//! Ties go to the shorter name, then the shallower path, then the lower
//! slot. Names are compared with `fold`, as everywhere else (see `matcher`).

use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;

use crate::matcher::{extension_of, stem_of, FuzzyMatcher, NameMatcher};
use crate::{attribute, fold_chars, fold_eq, Entry};

// All the weights, in one place.

/// The distance between two match classes. The adjustments within a class
/// never add up to this much (checked below), so a better class always
/// wins.
const CLASS_STEP: i32 = 1000;
/// A file whose whole name is exact over one whose stem is: `disc` before
/// `disc.iso`. Folders do not get it, so `Discord.lnk` and `chrome.exe`
/// come before a folder named `Discord` or `Chrome`.
const EXACT_NAME_BONUS: i32 = 40;
/// Larger than the most recency and depth can give a file over a
/// shallower or more recent one of the same class.
const APPLICATION_BONUS: i32 = 100;
/// Added to `APPLICATION_BONUS` under `Start Menu\Programs`, where an
/// application's entry point lives (for the machine and for each user).
const START_MENU_BONUS: i32 = 160;
/// Most for a file modified now, nothing from `RECENT_DAYS` on, falling
/// with the logarithm of the age.
const RECENCY_BONUS: i32 = 60;
const RECENT_DAYS: f64 = 365.0;
/// Per path component, up to `MAX_DEPTH_PENALTY`.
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

/// The most a match that is one fuzzy edit away can score: once the worst
/// match kept scores more, the edit distance of a name that does not
/// contain the query need not be computed.
const BEST_TYPO_SCORE: i32 =
    MatchClass::Typo as i32 * CLASS_STEP + RECENCY_BONUS + APPLICATION_BONUS + START_MENU_BONUS;

/// Extensions of applications, without their dot. Also the `app` kind
/// category (`input.rs`), so that what ranks as an app is what that kind
/// finds.
pub(crate) const APPLICATIONS: [&str; 3] = ["exe", "lnk", "appref-ms"];

/// Where applications are listed: consecutive ancestors, folded, from the
/// top down.
const START_MENU: &[&str] = &["start menu", "programs"];

/// Ancestors whose contents are noise for a launcher, each a run of
/// consecutive folded ancestor names from the top down
/// (`…\Windows\WinSxS\…`).
///
/// `Users\Default` (the template profile), `Windows\ServiceProfiles` and
/// `System32\config\systemprofile` (the profiles of service accounts and of
/// LocalSystem) and `Windows\SoftwareDistribution` (Windows Update's
/// downloads) hold copies of real shortcuts and programs, seen on a whole
/// C: drive on 2026-11-14 (`docs/BENCHMARKS.md`). So do `Windows\SysWOW64`
/// (the 32-bit copies of System32's programs) and a profile's
/// `Microsoft\Windows\WinX` (the Win+X menu's shortcuts), and
/// `Microsoft\Windows\Recent` holds shortcuts to recently opened documents,
/// not applications (2026-11-15).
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

/// How well a name matches the query, worst first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum MatchClass {
    /// Two or more fuzzy edits.
    FarTypo,
    Substring,
    /// One fuzzy edit.
    Typo,
    WordStart,
    Prefix,
    Exact,
}

impl MatchClass {
    fn weight(self) -> i32 {
        self as i32 * CLASS_STEP
    }
}

/// A match kept for ranking. Greater is better.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Candidate {
    score: i32,
    /// In characters; the shorter name wins a tie.
    name_length: u32,
    /// Path components; then the shallower path wins.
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

/// What a ranked search knows about one match from its slot.
pub(crate) struct Match<'a> {
    pub(crate) slot: u32,
    pub(crate) name: &'a str,
    pub(crate) is_dir: bool,
    pub(crate) attributes: u32,
    pub(crate) modified: Option<i64>,
    /// What the matcher returned for the name.
    pub(crate) distance: usize,
    /// Identifies the match's parent: matches with the same parent have
    /// the same ancestors, walked once for all of them.
    pub(crate) parent: u32,
}

/// The matches of one ranked search, best kept.
pub(crate) struct Ranking<'q> {
    /// The query text and whether case counts; see `NameMatcher::literal`.
    literal: Option<(&'q str, bool)>,
    tolerance: Option<&'q FuzzyMatcher>,
    /// How many matches are kept: the limit.
    capacity: usize,
    now: i64,
    best: BinaryHeap<Reverse<Candidate>>,
    /// The last parent walked and what its ancestors gave: siblings are
    /// mostly found one after another.
    walked: Option<(u32, Ancestry)>,
}

impl<'q> Ranking<'q> {
    /// `now` is in Unix seconds, for the recency bonus.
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

    /// The score of the worst match kept, once there are enough. A match
    /// scoring less is dropped; an equal one may still win a tie.
    fn floor(&self) -> Option<i32> {
        (self.best.len() >= self.capacity)
            .then(|| self.best.peek().map(|worst| worst.0.score))
            .flatten()
    }

    /// Whether a match one fuzzy edit away could still be kept. When it
    /// cannot, the matcher need not compute the edit distance of a name
    /// that does not contain the query.
    pub(crate) fn typos_can_enter(&self) -> bool {
        self.tolerance.is_some()
            && self.capacity > 0
            && self.floor().is_none_or(|floor| BEST_TYPO_SCORE >= floor)
    }

    /// Score a match and keep it if it is among the best so far.
    /// `ancestors` gives the names of its ancestors, nearest first; it is
    /// asked for only when the match can still be kept.
    pub(crate) fn offer<'n, A>(&mut self, found: Match<'_>, ancestors: impl FnOnce() -> A)
    where
        A: Iterator<Item = &'n str>,
    {
        if self.capacity == 0 {
            return;
        }
        let application = !found.is_dir
            && APPLICATIONS
                .iter()
                .any(|extension| fold_eq(extension_of(found.name), extension));
        // Everything known before the ancestors are walked.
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
        // The most the ancestors can add: the depth and the noise only
        // take away.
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
                // `classify` gave up assuming the bonus: a folder is kept
                // or dropped by the floor below.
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

    /// The matches kept, best first, each built by `entry`.
    pub(crate) fn finish(self, mut entry: impl FnMut(u32) -> Entry) -> Vec<Entry> {
        // Ascending `Reverse`, so the best first.
        self.best
            .into_sorted_vec()
            .into_iter()
            .map(|Reverse(candidate)| entry(candidate.slot))
            .collect()
    }
}

/// Scores one path at a time on the scale of a ranked search, for results
/// that come from elsewhere and are merged with an index's: the launcher's
/// application catalog (issue #16) scores its apps and the service's rows
/// with it. The score is the one `Ranking` gives, from the path's text:
/// the name is its last component, the ancestors the others.
pub struct Scorer {
    matcher: NameMatcher,
    now: i64,
}

impl Scorer {
    /// The scorer for the query of `request`, validated as a search would.
    pub fn new(request: &crate::SearchRequest) -> anyhow::Result<Self> {
        crate::validate_query(request)?;
        let (matcher, _) = NameMatcher::compile(request)?;
        Ok(Self {
            matcher,
            now: unix_now(),
        })
    }

    /// The score `path` would get in a ranked search, or `None` when its
    /// name does not match the query. Greater is better.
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

/// What a match's ancestors tell the ranking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ancestry {
    /// Path components, the match's own included.
    depth: usize,
    /// Under a Start Menu's `Programs` folder.
    start_menu: bool,
    /// Under a noisy folder (`NOISY`).
    noisy: bool,
}

/// Walk the names of a match's ancestors, nearest first. A name holding a
/// separator itself (as a root may) counts as the components it separates,
/// as it would in the path; the depth counts names.
fn ancestry<'n>(ancestors: impl Iterator<Item = &'n str>) -> Ancestry {
    let mut found = Ancestry {
        depth: 1,
        start_menu: false,
        noisy: false,
    };
    // The two components below the current one, nearest first: enough for
    // the longest run in `NOISY`.
    let mut below: [Option<&str>; 2] = [None, None];
    for name in ancestors {
        found.depth += 1;
        for component in name.rsplit(['/', '\\']) {
            // Most components are ASCII and of no listed length: a
            // comparison of lengths settles them.
            let ascii = component.is_ascii();
            let is = |wanted: &str| is_component(component, ascii, wanted);
            found.start_menu |= starts_run(is, below, START_MENU);
            found.noisy |= NOISY.iter().any(|run| starts_run(is, below, run));
            below = [Some(component), below[0]];
        }
    }
    found
}

/// Whether `component` (ASCII if `ascii`) folds to `wanted`, a folded
/// ASCII name.
fn is_component(component: &str, ascii: bool, wanted: &str) -> bool {
    if ascii {
        component.len() == wanted.len() && component.eq_ignore_ascii_case(wanted)
    } else {
        fold_eq(component, wanted)
    }
}

/// Whether `run` (folded components from the top down) starts at the
/// component `is` tests, with `below` the components under it, nearest
/// first.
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

/// The class of a name the matcher accepted, and whether the whole name is
/// the query. `query` is folded unless the search is case-sensitive. The
/// name of an `application` is also exact when its stem ends with the
/// query at a word start (`Google Chrome.lnk` for `chrome`), as people name
/// applications without their vendor (user decision, 2026-11-15).
/// `tolerance` is the fuzzy part of a ranked fuzzy query, for which
/// `distance` (what the matcher returned) is zero when the name contains
/// the query and its edit distance otherwise.
///
/// Classes are tried best first. With `needed`, the least class weight
/// (exact name bonus included) a match can still be kept with, this gives
/// up as soon as only weaker classes remain.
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
        // Not contained: the matcher took the name for its distance.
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
        // Contained, and perhaps also one typo away, which ranks higher.
        Some(fuzzy) if !hopeless(MatchClass::Typo, 0) => {
            MatchClass::Substring.max(fuzzy_class(fuzzy.distance(name)))
        }
        _ => MatchClass::Substring,
    };
    (!hopeless(class, 0)).then_some((class, false))
}

/// Whether `text` begins with `query`, which is folded unless the search is
/// case-sensitive.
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

/// Where the words of `name` other than the first start, in bytes: after a
/// character that is not a letter or digit, and at a lowercase letter
/// followed by an uppercase one.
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

/// The current time in Unix seconds (zero before 1970).
pub(crate) fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs().min(i64::MAX as u64) as i64)
}

fn recency_bonus(modified: Option<i64>, now: i64) -> i32 {
    let Some(modified) = modified else {
        return 0;
    };
    // A time in the future counts as now.
    let days = (now.saturating_sub(modified)).max(0) as f64 / 86_400.0;
    if days >= RECENT_DAYS {
        return 0;
    }
    let fraction = 1.0 - (1.0 + days).ln() / (1.0 + RECENT_DAYS).ln();
    (f64::from(RECENCY_BONUS) * fraction).round() as i32
}

/// Whether a path is under a Start Menu and under a noisy folder, read from
/// the path text the way ranking did before it walked ancestors: the
/// reference `ancestry` is tested against.
#[cfg(test)]
pub(crate) fn path_terms_from_text(path: &str) -> (bool, bool) {
    let Some(end) = path.rfind(['/', '\\']) else {
        return (false, false);
    };
    // The parent, folded, with `/` before and after every component.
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

/// `ancestry` of the given ancestor names (nearest first), as the depth,
/// the Start Menu and the noise.
#[cfg(test)]
pub(crate) fn path_terms<'n>(ancestors: impl Iterator<Item = &'n str>) -> (usize, bool, bool) {
    let found = ancestry(ancestors);
    (found.depth, found.start_menu, found.noisy)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn class(name: &str, query: &str) -> MatchClass {
        classify(name, query, false, false, None, 0, None)
            .unwrap()
            .0
    }

    #[test]
    fn names_are_classified_from_exact_to_substring() {
        assert_eq!(class("Discord", "discord"), MatchClass::Exact);
        assert_eq!(class("Discord.exe", "discord"), MatchClass::Exact);
        assert_eq!(class("Discord.exe", "disc"), MatchClass::Prefix);
        assert_eq!(class("Update Discord.lnk", "disc"), MatchClass::WordStart);
        assert_eq!(class("my-discord.txt", "disc"), MatchClass::WordStart);
        assert_eq!(class("my_disc.iso", "disc"), MatchClass::WordStart);
        assert_eq!(class("old.disc", "disc"), MatchClass::WordStart);
        assert_eq!(class("BetterDiscord.zip", "disc"), MatchClass::WordStart);
        assert_eq!(class("(discord).png", "disc"), MatchClass::WordStart);
        assert_eq!(class("undiscovered.txt", "disc"), MatchClass::Substring);
        // A lowercase name has no humps.
        assert_eq!(class("betterdiscord.zip", "disc"), MatchClass::Substring);
        // Folding is `fold`'s: final sigma is sigma.
        assert_eq!(
            class(
                "\u{39f}\u{394}\u{39f}\u{3a3}",
                "\u{3bf}\u{3b4}\u{3bf}\u{3c3}"
            ),
            MatchClass::Exact
        );
        assert_eq!(class("Caf\u{c9} Menu", "caf\u{e9}"), MatchClass::Prefix);
        assert_eq!(
            class("Le Caf\u{c9}.txt", "caf\u{e9}"),
            MatchClass::WordStart
        );
    }

    #[test]
    fn an_exact_name_is_kept_apart_from_an_exact_stem_and_case_can_count() {
        let classify = |name, query, case_sensitive| {
            classify(name, query, case_sensitive, false, None, 0, None).unwrap()
        };
        assert_eq!(
            classify("Discord", "discord", false),
            (MatchClass::Exact, true)
        );
        assert_eq!(
            classify("Discord.lnk", "discord", false),
            (MatchClass::Exact, false)
        );
        assert_eq!(classify("Discord.lnk", "Disc", true).0, MatchClass::Prefix);
        assert_eq!(
            classify("my discord.lnk", "Disc", true).0,
            MatchClass::Substring
        );
    }

    #[test]
    fn an_application_whose_stem_ends_with_the_query_is_exact() {
        let classify = |name, query, application| {
            classify(name, query, false, application, None, 0, None).unwrap()
        };
        for (name, query) in [
            ("Google Chrome.lnk", "chrome"),
            ("Windows PowerShell.lnk", "powershell"),
            ("Google Chrome.lnk", "google chrome"),
            ("WindowsTerminal.exe", "terminal"),
            ("SystemSettings.exe", "settings"),
            ("01a - Windows PowerShell.lnk", "windows powershell"),
            ("Microsoft Edge.appref-ms", "edge"),
        ] {
            assert_eq!(
                classify(name, query, true),
                (MatchClass::Exact, false),
                "{name}"
            );
        }
        // Only applications, and only the end of the stem at a word start.
        assert_eq!(
            classify("Google Chrome.txt", "chrome", false).0,
            MatchClass::WordStart
        );
        assert_eq!(
            classify("Notepad++.lnk", "notepad", true).0,
            MatchClass::Prefix
        );
        assert_eq!(
            classify("Windows PowerShell (x86).lnk", "powershell", true).0,
            MatchClass::WordStart
        );
        assert_eq!(
            classify("windowsterminal.exe", "terminal", true).0,
            MatchClass::Substring
        );
        // Case can count.
        let sensitive = |query| {
            super::classify("Google Chrome.lnk", query, true, true, None, 0, None)
                .unwrap()
                .0
        };
        assert_eq!(sensitive("Chrome"), MatchClass::Exact);
        assert_ne!(sensitive("chrome"), MatchClass::Exact);
        // Given up on like any exact match.
        assert_eq!(
            super::classify(
                "Google Chrome.lnk",
                "chrome",
                false,
                true,
                None,
                0,
                Some(MatchClass::Exact.weight() + 1)
            ),
            None
        );
    }

    #[test]
    fn fuzzy_matches_are_classified_by_their_distance() {
        let fuzzy = FuzzyMatcher::new("discord", 2, false);
        let classify = |name, distance| {
            classify(name, "discord", false, false, Some(&fuzzy), distance, None)
                .unwrap()
                .0
        };
        assert_eq!(classify("dsicord.exe", 1), MatchClass::Typo);
        assert_eq!(classify("dsicodr.exe", 2), MatchClass::FarTypo);
        // Contained in the middle of a word, but also one edit away.
        assert_eq!(classify("xdiscord.txt", 0), MatchClass::Typo);
        assert_eq!(classify("undiscordant.txt", 0), MatchClass::Substring);
    }

    #[test]
    fn classification_gives_up_once_only_weaker_classes_remain() {
        let needed = Some(MatchClass::Prefix.weight());
        assert_eq!(
            classify("Discord.exe", "disc", false, false, None, 0, needed),
            Some((MatchClass::Prefix, false))
        );
        assert_eq!(
            classify("my disc.iso", "disc", false, false, None, 0, needed),
            None
        );
        assert_eq!(
            classify("disc", "disc", false, false, None, 0, Some(5_040)),
            Some((MatchClass::Exact, true))
        );
        assert_eq!(
            classify("disc.iso", "disc", false, false, None, 0, Some(5_001)),
            None
        );
    }

    #[test]
    fn a_full_ranking_keeps_the_same_best_matches_as_an_unbounded_one() {
        // Pruning must not change which matches are kept.
        let matcher = NameMatcher::Substring {
            query: "ab".into(),
            case_sensitive: false,
        };
        let names: Vec<String> = (0..300)
            .map(|i| match i % 6 {
                0 => format!("ab{i}"),
                1 => format!("x ab{i}"),
                2 => format!("xab{i}"),
                3 => "ab".to_owned(),
                4 => format!("ab{i}.exe"),
                _ => format!("xx-ab.{i}"),
            })
            .collect();
        // Ancestors, nearest first: some deep, some noisy, some applications
        // in a Start Menu (whose bonus is known only after the walk).
        let ancestors: Vec<Vec<&str>> = (0..300)
            .map(|i| match i % 7 {
                0 => vec!["Programs", "Start Menu", "C:"],
                1 => vec!["x", "node_modules", "C:"],
                2 => vec!["a", "b", "c", "d", "C:"],
                _ => vec!["C:"; 1 + i % 4],
            })
            .collect();
        let kept = |limit: Option<usize>| {
            let mut ranking = Ranking::new(&matcher, limit, 0);
            for (slot, name) in names.iter().enumerate() {
                ranking.offer(
                    Match {
                        slot: slot as u32,
                        name,
                        is_dir: false,
                        attributes: 0,
                        modified: None,
                        distance: 0,
                        // Each match its own parent: nothing to reuse.
                        parent: slot as u32,
                    },
                    || ancestors[slot].iter().copied(),
                );
            }
            ranking.best.into_sorted_vec()
        };
        let all = kept(None);
        for limit in [1, 10, 37, 300] {
            let bounded = kept(Some(limit));
            assert_eq!(bounded.len(), limit);
            assert_eq!(bounded[..], all[..limit], "limit {limit}");
        }
    }

    #[test]
    fn recency_falls_with_age_and_stops_after_a_year() {
        let now = 1_800_000_000;
        assert_eq!(recency_bonus(Some(now), now), RECENCY_BONUS);
        assert_eq!(recency_bonus(Some(now + 86_400), now), RECENCY_BONUS);
        let day = recency_bonus(Some(now - 86_400), now);
        let month = recency_bonus(Some(now - 30 * 86_400), now);
        assert!(RECENCY_BONUS > day && day > month && month > 0);
        assert_eq!(recency_bonus(Some(now - 400 * 86_400), now), 0);
        assert_eq!(recency_bonus(None, now), 0);
    }

    #[test]
    fn ancestors_give_the_depth_the_start_menu_and_the_noise() {
        // From the path text, as ranking used to read it, and from the
        // ancestor names, nearest first.
        let walk = |path: &str| {
            let mut names: Vec<&str> = path.split(['/', '\\']).collect();
            names.pop();
            names.reverse();
            let (_, start_menu, noisy) = path_terms(names.into_iter());
            assert_eq!((start_menu, noisy), path_terms_from_text(path), "{path}");
            (start_menu, noisy)
        };
        let menu =
            "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\Discord Inc\\Discord.lnk";
        assert_eq!(walk(menu), (true, false));
        assert_eq!(
            walk("C:\\Users\\a\\Start Menu\\Programs.lnk"),
            (false, false)
        );
        assert_eq!(
            walk("C:\\Windows\\WinSxS\\amd64_x\\notepad.exe"),
            (false, true)
        );
        assert_eq!(walk("C:\\WINDOWS\\Temp\\x.log"), (false, true));
        // Copies of real shortcuts and programs.
        let copies = [
            "C:\\Users\\Default\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs\\x.lnk",
            "C:\\Windows\\ServiceProfiles\\LocalService\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs\\x.lnk",
        ];
        for copy in copies {
            assert_eq!(walk(copy), (true, true));
        }
        assert_eq!(
            walk("C:\\Windows\\SoftwareDistribution\\Download\\x\\Taskmgr.exe"),
            (false, true)
        );
        // 32-bit copies, the LocalSystem profile, recent-item and Win+X
        // shortcuts.
        let copies = [
            "C:\\Windows\\SysWOW64\\WindowsPowerShell\\v1.0\\powershell.exe",
            "C:\\Windows\\System32\\config\\systemprofile\\AppData\\Roaming\\x.lnk",
            "C:\\Users\\a\\AppData\\Roaming\\Microsoft\\Windows\\Recent\\settings.lnk",
            "C:\\Users\\a\\AppData\\Local\\Microsoft\\Windows\\WinX\\Group3\\01a - Windows PowerShell.lnk",
        ];
        for copy in copies {
            assert_eq!(walk(copy), (false, true), "{copy}");
        }
        assert_eq!(
            walk("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"),
            (false, false)
        );
        assert_eq!(walk("C:\\Users\\a\\Recent\\x.lnk"), (false, false));
        assert_eq!(walk("C:\\x\\config\\systemprofile\\x.lnk"), (false, false));
        assert_eq!(walk("C:\\Users\\a\\Default\\x.txt"), (false, false));
        assert_eq!(walk("C:\\Users\\Default User\\x.txt"), (false, false));
        assert_eq!(walk("C:\\Windows\\x\\Temp\\x.log"), (false, false));
        assert_eq!(
            walk("C:\\Users\\a\\AppData\\Local\\Temp\\x.lnk"),
            (false, true)
        );
        assert_eq!(walk("C:\\Users\\a\\AppData\\Temp\\x.lnk"), (false, false));
        assert_eq!(walk("C:\\Users\\a\\Local\\Temp\\x.lnk"), (false, false));
        assert_eq!(
            walk("/home/a/project/node_modules/x/index.js"),
            (false, true)
        );
        // Only ancestors count: a folder named like the noise is not noise.
        assert_eq!(walk("C:\\work\\node_modules"), (false, false));
        assert_eq!(walk("C:\\work\\targets\\a.txt"), (false, false));
        assert_eq!(walk("relative"), (false, false));
        // Folding is `fold`'s.
        assert_eq!(walk("C:\\x\\.GIT\\config"), (false, true));
        // A name may hold separators, as a root may.
        assert_eq!(
            path_terms(["WinSxS", "\\\\?\\C:\\Windows"].into_iter()),
            (3, false, true)
        );
        assert_eq!(path_terms(std::iter::empty()), (1, false, false));
    }
}
