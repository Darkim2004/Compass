use super::*;
use crate::tests::entry;

#[test]
fn a_cancelled_load_stops_early_and_returns_nothing() {
    let mut store = Store::in_memory().unwrap();
    let entries: Vec<Entry> = (0..LOAD_CHECK_INTERVAL * 3)
        .map(|i| entry(&format!("/x/{i}"), "f", Some(1), false, 0))
        .collect();
    store.save_entries(&entries).unwrap();
    let mut checks = 0;
    let loaded = store
        .load_index_while(|| {
            checks += 1;
            checks < 2
        })
        .unwrap();
    assert!(loaded.is_none());
    assert_eq!(checks, 2);
    let loaded = store.load_index_while(|| true).unwrap().unwrap();
    assert_eq!(loaded.len(), entries.len());
}

#[test]
fn a_load_under_roots_reads_only_those_admitted_there() {
    let mut store = Store::in_memory().unwrap();
    let mut entries = vec![
        entry("C:/a", "a", Some(1), false, 0),
        entry("C:/mnt/vol/b", "b", Some(1), false, 0),
        entry("D:/c", "c", Some(1), false, 0),
        entry("E:/d", "d", Some(1), false, 0),
    ];
    entries.extend(
        (0..LOAD_CHECK_INTERVAL * 2).map(|i| entry(&format!("E:/x/{i}"), "f", None, false, 0)),
    );
    store.save_entries(&entries).unwrap();
    let roots = ["c:".to_owned(), "E:".to_owned()];
    let loaded = store
        .load_index_under_while(&roots, |entry| !entry.path.contains("/mnt/"), || true)
        .unwrap()
        .unwrap();
    let mut paths: Vec<String> = loaded
        .active_entries()
        .map(|entry| entry.path.clone())
        .filter(|path| !path.starts_with("E:/x/"))
        .collect();
    paths.sort();
    assert_eq!(paths, ["C:/a", "E:/d"]);
    assert_eq!(loaded.len(), 2 + LOAD_CHECK_INTERVAL * 2);
    assert!(store
        .load_index_under_while(&roots, |_| true, || false)
        .unwrap()
        .is_none());
}
