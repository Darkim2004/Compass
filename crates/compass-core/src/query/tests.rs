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
