use super::*;

const NOW: i64 = 1_763_500_000;

#[test]
fn a_newer_use_beats_an_older_one_at_the_same_count() {
    assert!(score(3, NOW - 3600, NOW) > score(3, NOW - 86_400, NOW));
}

#[test]
fn more_uses_beat_fewer_at_the_same_age() {
    let used = NOW - 5 * 86_400;
    assert!(score(4, used, NOW) > score(3, used, NOW));
    assert_eq!(score(0, used, NOW), 0.0);
}

#[test]
fn one_half_life_halves_the_score() {
    let full = score(8, NOW, NOW);
    assert_eq!(full, 8.0);
    let halved = score(8, NOW - HALF_LIFE_SECS, NOW);
    assert!((halved - 4.0).abs() < 1e-9, "{halved}");
    let quartered = score(8, NOW - 2 * HALF_LIFE_SECS, NOW);
    assert!((quartered - 2.0).abs() < 1e-9, "{quartered}");
}

#[test]
fn a_use_in_the_future_is_as_new_as_now() {
    assert_eq!(score(2, NOW + 10_000, NOW), score(2, NOW, NOW));
    assert_eq!(score(2, i64::MAX, NOW), 2.0);
}

#[test]
fn an_extreme_age_decays_to_nothing_without_overflowing() {
    assert_eq!(score(5, i64::MIN, NOW), 0.0);
}
