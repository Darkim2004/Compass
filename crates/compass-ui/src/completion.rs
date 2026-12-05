//! Ghost completion of flag names and values in the bar (issue #62): the
//! rest of the word being typed, accepted with Tab.
//!
//! Suggestions come from the same tables as the flags and values
//! (`query_syntax::FLAGS`, `compass_core::input`), so a suggestion is always
//! valid. Values used before come first (`history.rs`, issue #63); for `:in`
//! the subfolders of the typed parent follow, listed by `folders.rs`, which
//! never keeps the bar waiting on a slow folder.

use crate::query_syntax::{completing, starts_with_ignore_case, Completing, Field, FLAGS};
use compass_core::input::{self, Category};

/// Where the suggestions come from beyond the static tables.
pub trait Sources {
    /// The values used with `key` (`type`, `kind`, `in`), best first.
    fn recent(&self, key: &str) -> Vec<String>;
    /// The subfolder names of `parent`, or `None` when they are not known
    /// in time.
    fn subfolders(&self, parent: &str) -> Option<Vec<String>>;
}

/// What to append to `text` to complete its last word, if anything.
pub fn complete(text: &str, home: Option<&str>, sources: &impl Sources) -> Option<String> {
    match completing(text)? {
        Completing::Name { prefix } => name(prefix),
        Completing::Value {
            field,
            typed,
            quoted,
        } => match field {
            Field::Type => extension(typed, sources),
            Field::Kind => kind(typed, sources),
            Field::In => folder(typed, quoted, home, sources),
            _ => None,
        },
    }
}

/// The first flag name, in the table's order, that `prefix` begins, and a
/// space to end it. The bar's names come before the aliases.
fn name(prefix: &str) -> Option<String> {
    let names = FLAGS.iter().map(|spec| spec.names[0]).chain(
        FLAGS
            .iter()
            .flat_map(|spec| spec.names[1..].iter().copied()),
    );
    names
        .filter(|name| name.len() > prefix.len())
        .find(|name| starts_with_ignore_case(name, prefix))
        .map(|name| format!("{} ", &name[prefix.len()..]))
}

/// The first candidate longer than `typed` that `typed` begins.
fn first_after(typed: &str, candidates: impl IntoIterator<Item = String>) -> Option<String> {
    candidates
        .into_iter()
        .find_map(|candidate| strip_prefix_ignore_case(&candidate, typed).map(str::to_owned))
        .filter(|suffix| !suffix.is_empty())
}

/// `text` without `prefix`, compared ignoring case character by character.
fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let mut rest = text.char_indices();
    for wanted in prefix.chars() {
        let (_, found) = rest.next()?;
        if !found.to_lowercase().eq(wanted.to_lowercase()) {
            return None;
        }
    }
    let at = rest.next().map_or(text.len(), |(at, _)| at);
    Some(&text[at..])
}

/// The last extension of a list (`pdf,d`), from the used ones and then
/// every category's, skipping those already in the list.
fn extension(typed: &str, sources: &impl Sources) -> Option<String> {
    let (before, last) = typed.rsplit_once(',').unwrap_or(("", typed));
    let given: Vec<String> = before
        .split(',')
        .map(|item| item.trim().trim_start_matches('.').to_ascii_lowercase())
        .collect();
    let last = last.trim_start();
    let bare = last.trim_start_matches('.');
    let known = Category::ALL
        .into_iter()
        .flat_map(|category| category.extensions().iter().map(|&item| item.to_owned()));
    let candidates = sources
        .recent("type")
        .into_iter()
        .chain(known)
        .filter(|item| !given.contains(item));
    first_after(bare, candidates)
}

/// A kind: the used ones, then `file`, `folder`, `any` and the categories.
fn kind(typed: &str, sources: &impl Sources) -> Option<String> {
    let known = ["file", "folder", "any"]
        .into_iter()
        .chain(Category::ALL.map(Category::name))
        .map(str::to_owned);
    let candidates = sources.recent("kind").into_iter().chain(known);
    // Only what `:kind` accepts, whatever the history holds.
    first_after(
        typed,
        candidates.filter(|candidate| input::parse_kind(candidate).is_ok()),
    )
}

/// A folder: the used ones under what is typed, then the subfolders of its
/// parent. `~` is completed as the profile folder but stays as typed.
fn folder(typed: &str, quoted: bool, home: Option<&str>, sources: &impl Sources) -> Option<String> {
    // Outside quotes, white space would end the value.
    let fits = |candidate: &String| quoted || !candidate.chars().any(char::is_whitespace);
    if typed.is_empty() {
        return None;
    }
    let expanded = input::expand_home(typed, home).ok()?;
    let used = sources.recent("in").into_iter().filter(fits);
    if let Some(suffix) = first_after(&expanded, used) {
        return Some(suffix);
    }
    let split = expanded.rfind(['\\', '/'])?;
    let (parent, partial) = (&expanded[..=split], &expanded[split + 1..]);
    let names = sources.subfolders(parent)?;
    first_after(partial, names.into_iter().filter(fits))
}

#[cfg(test)]
mod tests;
