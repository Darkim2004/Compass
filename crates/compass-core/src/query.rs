use anyhow::{bail, Context, Result};
use globset::{GlobBuilder, GlobMatcher};

use crate::matcher;
use crate::model::{Entry, SearchRequest};
use crate::path::{fold, PathRule};

pub(crate) struct Glob {
    matcher: GlobMatcher,
    folded: bool,
}

impl Glob {
    pub(crate) fn compile(pattern: &str, case_sensitive: bool) -> Result<Self> {
        let as_typed = Self {
            matcher: build_glob(pattern, case_sensitive)?,
            folded: false,
        };
        if case_sensitive {
            return Ok(as_typed);
        }
        // Folding breaks a class whose bounds fold out of order (`[Z-a]`): keep the unfolded one.
        Ok(match build_glob(&fold(pattern), true) {
            Ok(matcher) => Self {
                matcher,
                folded: true,
            },
            Err(_) => as_typed,
        })
    }

    pub(crate) fn is_folded(&self) -> bool {
        self.folded
    }

    pub(crate) fn is_match(&self, text: &str, scratch: &mut String) -> bool {
        if !self.folded {
            return self.matcher.is_match(text);
        }
        matcher::fold_into(text, scratch);
        self.matcher.is_match(scratch.as_str())
    }
}

pub(crate) struct PathFilter {
    rule: PathRule,
    case_sensitive: bool,
    pattern: PathPattern,
}

enum PathPattern {
    AsciiCaseGlob(GlobMatcher),
    Glob(Glob),
    Substring(String),
}

impl PathFilter {
    pub(crate) fn compile(rule: PathRule, pattern: &str, case_sensitive: bool) -> Result<Self> {
        let pattern = rule.normalized(pattern);
        let pattern = if contains_glob_meta(&pattern) {
            match rule {
                PathRule::Folded => {
                    PathPattern::AsciiCaseGlob(build_glob(&pattern, case_sensitive)?)
                }
                PathRule::Exact => PathPattern::Glob(Glob::compile(&pattern, case_sensitive)?),
            }
        } else if case_sensitive {
            PathPattern::Substring(pattern.into_owned())
        } else {
            PathPattern::Substring(fold(&pattern))
        };
        Ok(Self {
            rule,
            case_sensitive,
            pattern,
        })
    }

    pub(crate) fn matches(&self, path: &str, scratch: &mut String) -> bool {
        match &self.pattern {
            PathPattern::AsciiCaseGlob(matcher) => matcher.is_match(&*self.rule.normalized(path)),
            PathPattern::Glob(glob) => glob.is_match(path, scratch),
            PathPattern::Substring(pattern) if self.case_sensitive => {
                self.rule.normalized(path).contains(pattern.as_str())
            }
            PathPattern::Substring(pattern) => {
                matcher::fold_into(path, scratch);
                self.rule.normalized(scratch).contains(pattern.as_str())
            }
        }
    }
}

const MAX_WORDS: usize = 256;

pub(crate) const MAX_ALSO: usize = 1000;

pub(crate) fn validate_query(request: &SearchRequest) -> Result<()> {
    if request.also.len() > MAX_ALSO {
        bail!("a search can name at most {MAX_ALSO} paths to report too");
    }
    let query = request.query.as_deref();
    let has_glob = query.is_some_and(contains_glob_meta);
    if request.fuzzy {
        let Some(query) = query else {
            bail!("fuzzy search requires a query");
        };
        if query.is_empty() {
            bail!("fuzzy search requires a non-empty query");
        }
        if request.exact {
            bail!("fuzzy and exact search cannot be combined");
        }
        if has_glob {
            bail!("fuzzy search cannot be combined with wildcard queries");
        }
    } else if request.max_edits.is_some() {
        bail!("max_edits can only be set for fuzzy search");
    }
    if request.multi_word
        && !request.exact
        && !has_glob
        && query.is_some_and(|query| query.split_whitespace().nth(MAX_WORDS).is_some())
    {
        bail!("a query of several words can have at most {MAX_WORDS} words");
    }
    Ok(())
}

const ANCHOR: u64 = 1 << 63;
const FIRST: u64 = ANCHOR | 1 << 21;
const LAST: u64 = ANCHOR | 2 << 21;
pub(crate) const APPLICATION_KEY: u64 = ANCHOR | 3 << 21;

pub(crate) fn first_key(folded: char) -> u64 {
    FIRST | folded as u64
}

pub(crate) fn last_key(folded: char) -> u64 {
    LAST | folded as u64
}

pub(crate) fn name_keys(folded: &str) -> Vec<u64> {
    let mut keys = trigram_keys(folded);
    keys.extend(folded.chars().next().map(first_key));
    keys.extend(folded.chars().next_back().map(last_key));
    if crate::rank::is_application_name(folded) {
        keys.push(APPLICATION_KEY);
    }
    keys
}

pub(crate) fn trigram_keys(folded: &str) -> Vec<u64> {
    let chars: Vec<char> = folded.chars().collect();
    let mut grams: Vec<u64> = chars
        .windows(3)
        .map(|window| ((window[0] as u64) << 42) | ((window[1] as u64) << 21) | (window[2] as u64))
        .collect();
    grams.sort_unstable();
    grams.dedup();
    grams
}

pub(crate) fn default_max_edits(query: &str) -> usize {
    if query.chars().count() <= 5 {
        1
    } else {
        2
    }
}

pub(crate) fn compare_names(
    left: &Entry,
    right: &Entry,
    case_sensitive: bool,
) -> std::cmp::Ordering {
    if case_sensitive {
        left.name.cmp(&right.name)
    } else {
        left.name
            .to_lowercase()
            .cmp(&right.name.to_lowercase())
            .then_with(|| left.name.cmp(&right.name))
    }
}

pub(crate) fn build_glob(pattern: &str, case_sensitive: bool) -> Result<GlobMatcher> {
    GlobBuilder::new(pattern)
        .case_insensitive(!case_sensitive)
        .literal_separator(true)
        .build()
        .with_context(|| format!("invalid glob pattern '{pattern}'"))
        .map(|glob| glob.compile_matcher())
}

pub(crate) fn contains_glob_meta(value: &str) -> bool {
    value
        .chars()
        .any(|character| matches!(character, '*' | '?' | '[' | '{'))
}

pub(crate) fn normalize_extensions(values: &[String], case_sensitive: bool) -> Vec<String> {
    values
        .iter()
        .map(|value| {
            let extension = value.trim().trim_start_matches('.');
            if case_sensitive {
                extension.to_owned()
            } else {
                fold(extension)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
