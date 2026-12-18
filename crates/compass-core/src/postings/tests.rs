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
fn a_run_packs_to_its_header_and_a_wide_gap_becomes_an_exception() {
    let run = list(&(0..64).collect::<Vec<_>>());
    assert_eq!(run.bytes.len(), HEADER);
    let runs: Vec<u32> = (0..128).chain([5_000]).collect();
    let postings = list(&runs);
    assert_eq!(postings.iter().collect::<Vec<_>>(), runs);
    assert_eq!(postings.bytes.len(), 2 * HEADER + 2);
    assert_eq!(postings.iter().seek(100), Some(100));
    let mut cursor = postings.iter();
    assert_eq!(cursor.seek(40), Some(40));
    assert_eq!(cursor.seek(63), Some(63));
    assert_eq!(cursor.seek(64), Some(64));
    assert_eq!(cursor.next(), Some(65));
    assert_eq!(cursor.seek(127), Some(127));
    assert_eq!(cursor.seek(128), Some(5_000));
    let mut expected = Layout {
        header_bytes: HEADER,
        ..Layout::default()
    };
    expected.widths[0] = 1;
    assert_eq!(run.layout(), expected);

    let jump: Vec<u32> = (0..32)
        .chain((0..32).map(|i| 3_000_000_000 + i))
        .chain([3_100_000_000, 3_100_000_002, 3_100_000_009])
        .collect();
    let postings = list(&jump);
    assert_eq!(postings.iter().collect::<Vec<_>>(), jump);
    let layout = postings.layout();
    assert_eq!((layout.widths[0], layout.exceptions), (1, 1));
    assert_eq!(layout.exception_bytes, 1 + 5, "a position and 32 high bits");
    assert_eq!(layout.tail_bytes, 4 + 1 + 1);
    assert_eq!(layout.skip_bytes, 8);
    assert_eq!(layout.bytes(), postings.used_bytes());
    assert_eq!(Postings::default().layout(), Layout::default());
}

#[test]
fn packing_round_trips_at_every_width() {
    let mut rng = XorShift(0x5EED);
    for width in 0..=32 {
        let mask = ((1u64 << width) - 1) as u32;
        let mut values = [0u32; BLOCK_LEN];
        for value in &mut values {
            *value = rng.next() as u32 & mask;
        }
        values[7] = mask;
        let mut bytes = Vec::new();
        pack(&values, width, &mut bytes);
        assert_eq!(bytes.len(), BLOCK_LEN / 8 * width, "width {width}");
        let mut unpacked = [0u32; BLOCK_LEN];
        unpack(&bytes, width, &mut unpacked);
        assert_eq!(unpacked, values, "width {width}");
    }
}

#[test]
fn the_width_search_finds_the_first_cheapest_width() {
    let mut rng = XorShift(0xB10C);
    for round in 0..2_000 {
        let common = (rng.next() % 33) as usize;
        let mut histogram = [0usize; WIDTHS];
        for _ in 0..BLOCK_LEN {
            let length = match rng.next() % 4 {
                0 => (rng.next() % 33) as usize,
                _ => common.saturating_sub((rng.next() % 3) as usize),
            };
            histogram[length] += 1;
        }
        let cost = |width: usize| {
            let exceptions: usize = (width + 1..WIDTHS)
                .map(|length| histogram[length] * (1 + (length - width).div_ceil(7)))
                .sum();
            BLOCK_LEN / 8 * width + exceptions
        };
        let cheapest = (0..WIDTHS).min_by_key(|&width| cost(width)).unwrap();
        let exceptions = histogram[cheapest + 1..].iter().sum();
        assert_eq!(
            best_width(&histogram),
            (cheapest, exceptions),
            "round {round}: {histogram:?}"
        );
    }
}

#[test]
fn a_list_reads_back_after_every_push_across_block_boundaries() {
    let shapes: [Vec<u32>; 5] = [
        (0..129).collect(),
        (0..129).map(|i| i / 10 * 100_000 + i % 10).collect(),
        (0..64).chain((64..129).map(|i| i + (1 << 20))).collect(),
        (0..129).map(|i| u32::MAX - 200 + i).collect(),
        vec![u32::MAX - 3, u32::MAX - 2, u32::MAX - 1],
    ];
    for ids in shapes {
        let mut postings = Postings::default();
        for (count, &id) in ids.iter().enumerate() {
            postings.push(id);
            let read: Vec<u32> = postings.iter().collect();
            assert_eq!(read, ids[..=count], "after {} pushes", count + 1);
            assert_eq!(postings.layout().bytes(), postings.used_bytes());
        }
    }
}

#[test]
fn one_cursor_mixes_next_and_seek_across_blocks_and_the_tail() {
    let ids: Vec<u32> = (0..3 * 64 + 10).map(|i| i * 2 + 1).collect();
    let postings = list(&ids);
    let end_of_block_one = ids[127];
    let first_of_tail = ids[192];
    let mut cursor = postings.iter();
    assert_eq!(cursor.next(), Some(1));
    assert_eq!(cursor.next(), Some(3));
    assert_eq!(cursor.seek(ids[70]), Some(ids[70]));
    assert_eq!(cursor.seek(ids[70]), Some(ids[70]));
    assert_eq!(cursor.next(), Some(ids[71]));
    assert_eq!(cursor.seek(end_of_block_one), Some(end_of_block_one));
    assert_eq!(cursor.next(), Some(ids[128]));
    assert_eq!(cursor.seek(first_of_tail), Some(first_of_tail));
    assert_eq!(cursor.seek(first_of_tail + 1), Some(ids[193]));
    assert_eq!(cursor.next(), Some(ids[194]));
    assert_eq!(cursor.seek(ids[201] + 1), None);
    assert_eq!(cursor.next(), None);

    let mut cursor = postings.iter();
    assert_eq!(cursor.next(), Some(1));
    assert_eq!(cursor.seek(ids[130]), Some(ids[130]));
    assert_eq!(cursor.collect::<Vec<_>>(), ids[131..]);
}

#[test]
fn renumbering_can_move_a_wide_gap_into_another_block() {
    let ids: Vec<u32> = (0..64).chain((64..128).map(|i| i + (1 << 20))).collect();
    let mut postings = list(&ids);
    postings.renumber(|id| id.checked_sub(1));
    let expected: Vec<u32> = ids[1..].iter().map(|id| id - 1).collect();
    assert_eq!(postings.iter().collect::<Vec<_>>(), expected);
    assert_eq!(postings.len(), 127);
    assert_eq!(postings.layout().bytes(), postings.used_bytes());
    let mut cursor = postings.iter();
    for &id in &expected {
        assert_eq!(cursor.seek(id), Some(id));
    }
}

#[test]
fn random_lists_behave_like_sorted_vectors() {
    let mut rng = XorShift(0x9E37_79B9_7F4A_7C15);
    for round in 0..400 {
        let lists: Vec<Vec<u32>> = (0..3).map(|_| random_ids(&mut rng)).collect();
        let postings: Vec<Postings> = lists.iter().map(|ids| list(ids)).collect();
        for (ids, postings) in lists.iter().zip(&postings) {
            assert_eq!(postings.iter().collect::<Vec<_>>(), *ids, "round {round}");
            assert_eq!(postings.len(), ids.len());
            assert_eq!(postings.layout().bytes(), postings.used_bytes());
            check_seeks(&mut rng, ids, postings);
            check_renumbering(&mut rng, ids, postings);
        }
        let exact: Vec<u32> = lists[0]
            .iter()
            .copied()
            .filter(|id| lists[1..].iter().all(|ids| ids.binary_search(id).is_ok()))
            .collect();
        let mut all: Vec<&Postings> = postings.iter().collect();
        assert_eq!(Postings::intersect(&mut all, 0), exact, "round {round}");
        let shortest = lists.iter().min_by_key(|ids| ids.len()).unwrap();
        let early = Postings::intersect(&mut all, 32);
        assert!(exact.iter().all(|id| early.binary_search(id).is_ok()));
        assert!(early.iter().all(|id| shortest.binary_search(id).is_ok()));
    }
}

fn random_ids(rng: &mut XorShift) -> Vec<u32> {
    let len = (rng.next() % 700) as usize;
    let shape = rng.next() % 5;
    let mut ids = Vec::with_capacity(len);
    let mut next = (rng.next() % 1_000) as u32;
    while ids.len() < len {
        ids.push(next);
        let gap = match shape {
            0 => 1 + rng.next() % 2,
            1 if rng.next().is_multiple_of(20) => 100 + rng.next() % 100_000,
            1 => 1,
            2 => 1 + rng.next() % 10_000,
            3 if rng.next().is_multiple_of(300) => 2 + rng.next() % 1_000,
            3 => 1,
            _ => 1 + rng.next() % (1 << 26),
        } as u32;
        match next.checked_add(gap) {
            Some(id) if id < u32::MAX => next = id,
            _ => break,
        }
    }
    ids
}

fn check_seeks(rng: &mut XorShift, ids: &[u32], postings: &Postings) {
    let mut cursor = postings.iter();
    let mut target = 0u32;
    let last = ids.last().copied().unwrap_or(0);
    loop {
        let expected = ids.iter().copied().find(|&id| id >= target);
        assert_eq!(cursor.seek(target), expected, "seek({target})");
        if expected.is_none() {
            break;
        }
        target = match rng.next() % 3 {
            0 => target,
            1 => expected.unwrap() + 1,
            _ => target.saturating_add((rng.next() % u64::from(last / 8 + 2)) as u32),
        };
    }
}

fn check_renumbering(rng: &mut XorShift, ids: &[u32], postings: &Postings) {
    let kept: Vec<u32> = ids
        .iter()
        .copied()
        .filter(|_| !rng.next().is_multiple_of(4))
        .collect();
    let mut renumbered = postings.clone();
    renumbered.renumber(|id| kept.binary_search(&id).ok().map(|rank| rank as u32));
    let ranks: Vec<u32> = (0..kept.len() as u32).collect();
    assert_eq!(renumbered.iter().collect::<Vec<_>>(), ranks);
    assert_eq!(renumbered.layout().bytes(), renumbered.used_bytes());
}

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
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
