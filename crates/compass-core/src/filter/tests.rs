use super::*;
use crate::tests::entry;
use crate::{attribute, Entry, SearchIndex, SearchRequest};

#[test]
fn size_date_kind_attributes_and_unknown_metadata() {
    let index = SearchIndex::new(vec![
        entry("/tmp/.secret.txt", ".secret.txt", Some(2_000), false, 0),
        entry("/tmp/folder", "folder", None, true, attribute::DIRECTORY),
    ]);
    let request = SearchRequest {
        size: Some(">=1KiB".into()),
        created: Some(">=2024-12-01".into()),
        kind: "file".into(),
        attributes: vec!["hidden".into()],
        ..Default::default()
    };
    let results = index.search(&request).unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].name, ".secret.txt");

    let unknown_size = SearchIndex::new(vec![entry("/x", "x", None, false, 0)]);
    let request = SearchRequest {
        size: Some(">0".into()),
        ..Default::default()
    };
    assert!(unknown_size.search(&request).unwrap().is_empty());
}

#[test]
fn iso_date_filter_matches_the_local_calendar_day() {
    let date = NaiveDate::from_ymd_opt(2025, 1, 1).unwrap();
    let created = local_midnight(date, "test").unwrap().timestamp() + 4_321;
    let index = SearchIndex::new(vec![Entry {
        created: Some(created),
        ..entry("/x/a", "a", Some(1), false, 0)
    }]);
    let request = SearchRequest {
        created: Some("2025-01-01".into()),
        ..Default::default()
    };
    assert_eq!(index.search(&request).unwrap().len(), 1);
}
