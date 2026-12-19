use crate::tests::entry;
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
