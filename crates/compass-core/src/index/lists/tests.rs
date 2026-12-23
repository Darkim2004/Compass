use super::*;
use std::collections::HashMap;

fn assert_holds(lists: &PostingLists, expected: &HashMap<u64, Vec<u32>>) {
    assert_eq!(lists.len(), expected.len());
    for (&key, ids) in expected {
        assert_eq!(
            lists.get(key).map(Postings::ids).as_ref(),
            Some(ids),
            "{key}"
        );
    }
    let listed: HashMap<u64, Vec<u32>> = lists
        .iter()
        .map(|(key, postings)| (key, postings.ids()))
        .collect();
    assert_eq!(&listed, expected);
}

#[test]
fn every_key_keeps_its_own_list() {
    let mut lists = PostingLists::default();
    let mut expected: HashMap<u64, Vec<u32>> = HashMap::new();
    for id in 0..20_000u32 {
        for key in [u64::from(id % 7), u64::from(1 + id / 3) << 40, u64::MAX] {
            lists.push(key, id);
            expected.entry(key).or_default().push(id);
        }
    }
    assert_holds(&lists, &expected);
    lists.shrink_to_fit();
    assert_holds(&lists, &expected);
    assert!(lists.get(1 << 39).is_none());
}

#[test]
fn renumbering_drops_emptied_lists_and_finds_the_others() {
    let mut lists = PostingLists::default();
    let mut expected: HashMap<u64, Vec<u32>> = HashMap::new();
    for id in 0..2_997u32 {
        lists.push(u64::from(id % 999), id);
    }
    lists.renumber(|old| (old % 3 != 0).then(|| old - old / 3 - 1));
    for id in (0..2_997u32).filter(|id| id % 3 != 0) {
        expected
            .entry(u64::from(id % 999))
            .or_default()
            .push(id - id / 3 - 1);
    }
    assert_holds(&lists, &expected);
    assert!(lists.get(0).is_none());

    lists.shrink_to_fit();
    for key in [999, 0, 1] {
        lists.push(key, 5_000);
        expected.entry(key).or_default().push(5_000);
    }
    assert_holds(&lists, &expected);
}

#[test]
fn a_new_key_after_a_trim_does_not_double_the_lists() {
    let mut lists = PostingLists::default();
    for key in 0..20_000 {
        lists.push(key, 0);
    }
    lists.shrink_to_fit();
    let trimmed = lists.allocated_bytes();
    lists.push(20_000, 1);
    let grown = lists.allocated_bytes();
    assert!(
        grown > trimmed && grown <= trimmed + trimmed / 7,
        "{trimmed} bytes grew to {grown}"
    );
}
