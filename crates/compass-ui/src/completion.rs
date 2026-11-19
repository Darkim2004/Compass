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
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Fixed {
        recent: HashMap<&'static str, Vec<String>>,
        folders: HashMap<String, Vec<String>>,
    }

    impl Sources for Fixed {
        fn recent(&self, key: &str) -> Vec<String> {
            self.recent.get(key).cloned().unwrap_or_default()
        }

        fn subfolders(&self, parent: &str) -> Option<Vec<String>> {
            self.folders
                .iter()
                .find(|(known, _)| known.eq_ignore_ascii_case(parent))
                .map(|(_, names)| names.clone())
        }
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn fixed() -> Fixed {
        let mut fixed = Fixed::default();
        fixed.folders.insert(
            "C:\\".into(),
            strings(&["Program Files", "Projects", "Users"]),
        );
        fixed.folders.insert(
            "C:\\Users\\A\\".into(),
            strings(&["Documents", "Downloads"]),
        );
        fixed
    }

    fn complete_with(text: &str, sources: &Fixed) -> Option<String> {
        complete(text, Some("C:\\Users\\A"), sources)
    }

    fn completed(text: &str) -> Option<String> {
        complete_with(text, &fixed())
    }

    #[test]
    fn flag_names_in_the_tables_order() {
        assert_eq!(completed(":mo").as_deref(), Some("dified "));
        assert_eq!(completed("report --ty").as_deref(), Some("pe "));
        // A prefix of several: the first in the table, the bar's name first.
        assert_eq!(completed(":c").as_deref(), Some("ase "));
        assert_eq!(completed(":").as_deref(), Some("type "));
        assert_eq!(completed(":e").as_deref(), Some("xact "));
        assert_eq!(completed(":un").as_deref(), Some("der "));
        assert_eq!(completed(":no").as_deref(), Some("-fuzzy "));
        // A whole name, or no flag at all, has nothing to add.
        assert_eq!(completed(":type"), None);
        assert_eq!(completed(":)"), None);
        assert_eq!(completed("report"), None);
    }

    #[test]
    fn values_used_before_come_first() {
        assert_eq!(completed(":type p").as_deref(), Some("ng"));
        let mut sources = fixed();
        sources.recent.insert("type", strings(&["pdf"]));
        assert_eq!(complete_with(":type p", &sources).as_deref(), Some("df"));
        assert_eq!(complete_with(":type ", &sources).as_deref(), Some("pdf"));
        // The last of a list, skipping what it already holds.
        assert_eq!(
            complete_with(":type pdf,p", &sources).as_deref(),
            Some("ng")
        );
        assert_eq!(complete_with(":type x,.p", &sources).as_deref(), Some("df"));
        assert_eq!(completed(":kind f").as_deref(), Some("ile"));
        assert_eq!(completed(":kind fo").as_deref(), Some("lder"));
        assert_eq!(completed(":kind im").as_deref(), Some("age"));
        sources.recent.insert("kind", strings(&["folder", "bogus"]));
        assert_eq!(complete_with(":kind f", &sources).as_deref(), Some("older"));
        assert_eq!(complete_with(":kind b", &sources), None);
        // Nothing to suggest for the other value flags.
        assert_eq!(completed(":size >1"), None);
    }

    #[test]
    fn folders_under_the_typed_parent() {
        assert_eq!(completed(":in C:\\U").as_deref(), Some("sers"));
        assert_eq!(completed(":in c:\\pro").as_deref(), Some("jects"));
        assert_eq!(completed(":in ~\\Doc").as_deref(), Some("uments"));
        // A space would end an unquoted value; inside quotes it is fine.
        assert_eq!(completed(":in C:\\Prog"), None);
        assert_eq!(completed(":in \"C:\\Prog").as_deref(), Some("ram Files"));
        // A parent that does not exist, or is not listed in time.
        assert_eq!(completed(":in D:\\x"), None);
        assert_eq!(completed(":in "), None);
        // Folders used before come first, expanded `~` included.
        let mut sources = fixed();
        sources
            .recent
            .insert("in", strings(&["C:\\Users\\A\\Downloads\\Work"]));
        assert_eq!(
            complete_with(":in ~\\D", &sources).as_deref(),
            Some("ownloads\\Work")
        );
    }

    #[test]
    fn prefixes_compare_without_case() {
        assert_eq!(strip_prefix_ignore_case("Users", "us"), Some("ers"));
        assert_eq!(
            strip_prefix_ignore_case("\u{c9}t\u{e9}", "\u{e9}"),
            Some("t\u{e9}")
        );
        assert_eq!(strip_prefix_ignore_case("ab", "abc"), None);
        assert_eq!(strip_prefix_ignore_case("ab", ""), Some("ab"));
    }
}
