use anyhow::{bail, Context, Result};
use globset::{GlobBuilder, GlobMatcher};

use crate::matcher;
use crate::model::{Entry, SearchRequest};
use crate::path::{fold, normalize_path};

pub(crate) enum PathFilter {
    Glob(GlobMatcher),
    Substring(String),
}

impl PathFilter {
    pub(crate) fn matches(&self, path: &str, case_sensitive: bool, scratch: &mut String) -> bool {
        match self {
            Self::Glob(matcher) => matcher.is_match(normalize_path(path)),
            Self::Substring(pattern) if case_sensitive => {
                normalize_path(path).contains(pattern.as_str())
            }
            Self::Substring(pattern) => {
                matcher::fold_into(path, scratch);
                if scratch.contains('\\') {
                    *scratch = scratch.replace('\\', "/");
                }
                scratch.contains(pattern.as_str())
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
