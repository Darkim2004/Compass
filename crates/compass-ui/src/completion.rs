use crate::query_syntax::{completing, starts_with_ignore_case, Completing, Field, FLAGS};
use compass_core::input::{self, Category};
use compass_core::PathRule;

pub trait Sources {
    fn recent(&self, key: &str) -> Vec<String>;
    fn subfolders(&self, parent: &str) -> Option<Vec<String>>;
}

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

fn first_after(typed: &str, candidates: impl IntoIterator<Item = String>) -> Option<String> {
    candidates
        .into_iter()
        .find_map(|candidate| strip_prefix_ignore_case(&candidate, typed).map(str::to_owned))
        .filter(|suffix| !suffix.is_empty())
}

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

// Where case tells folders apart, what was typed must already be how the name begins:
// the suggestion is only the text after it.
fn folder_after(typed: &str, candidates: impl IntoIterator<Item = String>) -> Option<String> {
    match PathRule::NATIVE {
        PathRule::Folded => first_after(typed, candidates),
        PathRule::Exact => candidates
            .into_iter()
            .find_map(|candidate| candidate.strip_prefix(typed).map(str::to_owned))
            .filter(|suffix| !suffix.is_empty()),
    }
}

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

fn kind(typed: &str, sources: &impl Sources) -> Option<String> {
    let known = ["file", "folder", "any"]
        .into_iter()
        .chain(Category::ALL.map(Category::name))
        .map(str::to_owned);
    let candidates = sources.recent("kind").into_iter().chain(known);
    first_after(
        typed,
        candidates.filter(|candidate| input::parse_kind(candidate).is_ok()),
    )
}

fn folder(typed: &str, quoted: bool, home: Option<&str>, sources: &impl Sources) -> Option<String> {
    let fits = |candidate: &String| quoted || !candidate.chars().any(char::is_whitespace);
    if typed.is_empty() {
        return None;
    }
    let expanded = input::expand_home(typed, home).ok()?;
    let used = sources.recent("in").into_iter().filter(fits);
    if let Some(suffix) = folder_after(&expanded, used) {
        return Some(suffix);
    }
    let split = expanded.rfind(PathRule::NATIVE.separators())?;
    let (parent, partial) = (&expanded[..=split], &expanded[split + 1..]);
    let names = sources.subfolders(parent)?;
    folder_after(partial, names.into_iter().filter(fits))
}

#[cfg(test)]
mod tests;
