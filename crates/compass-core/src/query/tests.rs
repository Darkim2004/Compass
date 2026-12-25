use super::Glob;
use crate::tests::{entry, exact, folded};
use crate::{SearchIndex, SearchRequest};

#[test]
fn plain_path_filter_is_a_substring_and_unicode_trigrams_are_complete() {
    let index = SearchIndex::new(vec![
        entry(
            "C:/Users/Ana/Ångström.txt",
            "Ångström.txt",
            Some(2),
            false,
            0,
        ),
        entry("C:/Users/Bob/other.txt", "other.txt", Some(2), false, 0),
    ]);
    let request = SearchRequest {
        query: Some("NGS".into()),
        path: Some("users/ana".into()),
        ..Default::default()
    };
    let results = index.search(&request).unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].name, "Ångström.txt");
}

#[test]
fn a_query_of_several_words_is_bounded_unless_it_is_matched_whole() {
    let index = SearchIndex::new(Vec::new());
    let words = |count: usize, first: &str| {
        std::iter::once(first)
            .chain(std::iter::repeat_n("a", count - 1))
            .collect::<Vec<_>>()
            .join(" ")
    };
    for (query, multi_word, exact, allowed) in [
        (words(256, "a"), true, false, true),
        (words(257, "a"), true, false, false),
        (words(257, "a"), false, false, true),
        (words(257, "a"), true, true, true),
        (words(257, "a*"), true, false, true),
    ] {
        let request = SearchRequest {
            query: Some(query),
            multi_word,
            exact,
            ..Default::default()
        };
        assert_eq!(
            index.search(&request).is_ok(),
            allowed,
            "multi_word {multi_word}, exact {exact}"
        );
    }
}

#[test]
fn fuzzy_options_are_validated_before_scanning_even_an_empty_index() {
    let index = SearchIndex::new(Vec::new());
    let request = SearchRequest {
        fuzzy: true,
        ..Default::default()
    };
    assert!(index.search(&request).is_err());

    let request = SearchRequest {
        query: Some("readme".into()),
        fuzzy: true,
        exact: true,
        ..Default::default()
    };
    assert!(index.search(&request).is_err());

    let request = SearchRequest {
        query: Some("read*".into()),
        fuzzy: true,
        ..Default::default()
    };
    assert!(index.search(&request).is_err());
}

fn found_by_path(index: &SearchIndex, pattern: &str, case_sensitive: bool) -> Vec<String> {
    let request = SearchRequest {
        path: Some(pattern.into()),
        case_sensitive,
        ..Default::default()
    };
    index
        .search(&request)
        .unwrap()
        .into_iter()
        .map(|entry| entry.path)
        .collect()
}

#[test]
fn a_path_filter_reads_either_separator_under_the_folded_rule() {
    let index = folded(vec![entry("C:\\Work\\a.txt", "a.txt", Some(1), false, 0)]);
    for (pattern, case_sensitive, matches) in [
        ("work/A", false, true),
        ("work\\A", false, true),
        ("Work/a", true, true),
        ("work\\a", true, false),
        ("c:\\WORK\\*", false, true),
        ("C:/Work/*", true, true),
        ("c:/work/*", true, false),
    ] {
        assert_eq!(
            !found_by_path(&index, pattern, case_sensitive).is_empty(),
            matches,
            "{pattern}, case sensitive {case_sensitive}"
        );
    }
}

#[test]
fn a_path_filter_keeps_backslashes_apart_under_the_exact_rule() {
    let index = exact(&["/r/a\\b/c.txt", "/r/a/b/c.txt"]);
    assert_eq!(found_by_path(&index, "A\\B", false), ["/r/a\\b/c.txt"]);
    assert_eq!(found_by_path(&index, "a\\b", true), ["/r/a\\b/c.txt"]);
    assert_eq!(found_by_path(&index, "a/b", false), ["/r/a/b/c.txt"]);
    assert!(found_by_path(&index, "A\\B", true).is_empty());
}

#[test]
fn a_wildcard_counts_characters_not_bytes() {
    let not_unicode = "th\u{10F0E9}.txt";
    let names = ["the.txt", "thé.txt", "th€.txt", not_unicode, "th\\.txt"];
    let paths = names.map(|name| format!("/r/{name}"));
    let index = exact(&paths.each_ref().map(String::as_str));
    for (pattern, found) in [
        ("th?.txt", &names[..]),
        ("th??.txt", &[]),
        ("th[é].txt", &["thé.txt"]),
        ("TH[É].txt", &["thé.txt"]),
        ("th[à-ü].txt", &["thé.txt"]),
        (
            "th[!é].txt",
            &["the.txt", "th€.txt", not_unicode, "th\\.txt"],
        ),
        ("th{é,€}.*", &["thé.txt", "th€.txt"]),
        ("th*.txt", &names[..]),
        ("*xe9*", &[]),
    ] {
        for (query, path) in [
            (Some(pattern.to_owned()), None),
            (None, Some(format!("/r/{pattern}"))),
        ] {
            let request = SearchRequest {
                query,
                path,
                ..Default::default()
            };
            let results = index.search(&request).unwrap();
            let results: Vec<&str> = results.iter().map(|entry| entry.name.as_str()).collect();
            assert_eq!(results, found, "{request:?}");
        }
    }
}

#[test]
fn wildcards_keep_the_rest_of_their_syntax() {
    for (pattern, name, matches) in [
        ("a*b", "a\nb", true),
        ("a.?", "a.b", true),
        ("a.?", "axb", false),
        ("a+(b)?", "a+(b)c", true),
        ("*", "a/b", false),
        ("**/b", "a/é/b", true),
        ("[!a]", "É", true),
        ("[Z-a]?", "_é", true),
        ("[Z-a]?", "Aé", true),
    ] {
        let glob = Glob::compile(pattern, false).unwrap();
        assert_eq!(
            glob.is_match(name, &mut String::new()),
            matches,
            "{pattern} on {name:?}"
        );
    }
    assert!(Glob::compile("[/]", false).is_ok());
    let error = Glob::compile("[é", false).err().unwrap();
    assert!(error.to_string().contains("invalid glob pattern '[é'"));
}

#[test]
fn path_wildcards_fold_as_names_do_under_the_exact_rule() {
    let index = exact(&["/r/ΟΔΟΣ/a.txt", "/r/οδος/a.txt", "/r/z/a.txt"]);
    assert_eq!(found_by_path(&index, "/r/οδοσ/*", false).len(), 2);
    assert_eq!(found_by_path(&index, "/R/ΟΔΟΣ/*.TXT", false).len(), 2);
    assert_eq!(found_by_path(&index, "/r/οδος/*", true), ["/r/οδος/a.txt"]);
    assert_eq!(found_by_path(&index, "/r/[Z-a]/*", false), ["/r/z/a.txt"]);
}

#[test]
fn path_wildcards_fold_as_names_do_under_the_folded_rule() {
    let index = folded(
        ["C:\\_\\a.txt", "C:\\ΟΔΟΣ\\a.txt", "C:\\B\\a.txt"]
            .map(|path| entry(path, "a.txt", Some(1), false, 0))
            .to_vec(),
    );
    let found = |pattern, case_sensitive| found_by_path(&index, pattern, case_sensitive);
    assert_eq!(found("c:/οδοσ/*", false), ["C:\\ΟΔΟΣ\\a.txt"]);
    assert_eq!(found("C:\\οδος\\*.TXT", false), ["C:\\ΟΔΟΣ\\a.txt"]);
    assert_eq!(found("C:/ΟΔΟΣ/*", true), ["C:\\ΟΔΟΣ\\a.txt"]);
    assert!(found("C:/οδοσ/*", true).is_empty());
    assert_eq!(found("c:/[A-z]/*", false), ["C:\\B\\a.txt"]);
}

#[cfg(unix)]
#[test]
fn a_backslash_escapes_a_path_wildcard_where_it_is_no_separator() {
    let index = exact(&["/r/a*b/c.txt", "/r/a\\b/c.txt", "/r/axb/c.txt"]);
    assert_eq!(found_by_path(&index, "/r/a\\*b/*", false), ["/r/a*b/c.txt"]);
    assert_eq!(
        found_by_path(&index, "/r/a\\\\b/*", false),
        ["/r/a\\b/c.txt"]
    );
}
