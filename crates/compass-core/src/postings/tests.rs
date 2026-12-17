use super::*;

fn list(ids: &[u32]) -> Postings {
    let mut postings = Postings::default();
    for &id in ids {
        postings.push(id);
    }
    postings
}

#[test]
fn ids_round_trip_across_every_delta_width() {
    let ids = [0, 1, 2, 130, 20_000, 3_000_000, u32::MAX - 1];
    let postings = list(&ids);
    assert_eq!(postings.iter().collect::<Vec<_>>(), ids);
    assert_eq!(postings.len(), ids.len());
    assert_eq!(list(&[5, 6, 7, 8]).bytes.len(), 4);
}

#[test]
fn delta_widths_count_each_varint_once() {
    let postings = list(&[1, 200, 20_000, 3_000_000, u32::MAX - 1]);
    assert_eq!(postings.delta_widths(), [1, 1, 1, 1, 1]);
    assert_eq!(list(&[5, 6, 7, 8]).delta_widths(), [4, 0, 0, 0, 0]);
    assert_eq!(Postings::default().delta_widths(), [0; 5]);
}

#[test]
fn seeking_jumps_blocks_and_finds_the_next_id() {
    let ids: Vec<u32> = (0..1_000).map(|i| i * 3 + 7).collect();
    let postings = list(&ids);
    assert_eq!(postings.skips.len(), (1_000 - 1) / BLOCK as usize);
    let mut cursor = postings.iter();
    assert_eq!(cursor.seek(0), Some(7));
    assert_eq!(cursor.seek(7), Some(7));
    assert_eq!(cursor.seek(8), Some(10));
    assert_eq!(cursor.seek(1_500), Some(1_501));
    assert_eq!(cursor.seek(1_501), Some(1_501));
    assert_eq!(cursor.seek(2_000), Some(2_002));
    assert_eq!(cursor.seek(3_004), Some(3_004));
    assert_eq!(cursor.seek(3_005), None);
    for target in [0, 64 * 3 + 7, 64 * 3 + 8, 2_998] {
        let expected = ids.iter().copied().find(|&id| id >= target);
        assert_eq!(postings.iter().seek(target), expected, "seek({target})");
    }
}

#[test]
fn renumbering_drops_ids_maps_the_rest_and_keeps_the_skips_right() {
    let ids: Vec<u32> = (0..1_000)
        .map(|i| i * 3 + 7)
        .chain([20_000, 3_000_000, u32::MAX - 1])
        .collect();
    let even: Vec<u32> = ids.iter().copied().filter(|id| id % 2 == 0).collect();
    let mut wide = list(&ids);
    wide.renumber(|id| (id % 2 == 0).then_some(id));
    assert_eq!(wide.iter().collect::<Vec<_>>(), even);

    let mut dense = list(&ids);
    dense.renumber(|id| even.binary_search(&id).ok().map(|rank| rank as u32));
    let ranks: Vec<u32> = (0..even.len() as u32).collect();
    assert_eq!(dense.iter().collect::<Vec<_>>(), ranks);
    assert_eq!(dense.len(), ranks.len());
    assert_eq!(dense.skips.len(), (ranks.len() - 1) / BLOCK as usize);
    let mut cursor = dense.iter();
    for target in [0, 63, 64, 65, 300, 502, 503] {
        let expected = ranks.iter().copied().find(|&rank| rank >= target);
        assert_eq!(cursor.seek(target), expected, "seek({target})");
    }

    dense.renumber(|_| None);
    assert_eq!((dense.len(), dense.used_bytes()), (0, 0));
    assert_eq!(dense.iter().next(), None);
}

#[test]
fn intersection_keeps_ids_present_in_every_list() {
    let a = list(&[1, 3, 5, 7, 9, 200]);
    let b = list(&[3, 4, 5, 200, 300]);
    let c = list(&[0, 3, 5, 6, 200]);
    assert_eq!(Postings::intersect(&mut [&a, &b, &c], 0), vec![3, 5, 200]);
    assert!(Postings::intersect(&mut [&a, &list(&[2])], 0).is_empty());
    assert!(Postings::intersect(&mut [], 0).is_empty());
    let evens = list(&(0..10_000).map(|i| i * 2).collect::<Vec<_>>());
    let threes = list(&(0..7_000).map(|i| i * 3).collect::<Vec<_>>());
    let expected: Vec<u32> = (0..3_334).map(|i| i * 6).collect();
    assert_eq!(Postings::intersect(&mut [&evens, &threes], 0), expected);
    assert_eq!(
        Postings::intersect(&mut [&a, &b], 10),
        vec![3, 4, 5, 200, 300]
    );
}
