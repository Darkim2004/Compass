//! Frecency: how much a thing used before deserves to come first now. Each
//! use counts, and a use loses half its weight every `HALF_LIFE_SECS`, so a
//! value used often long ago gives way to one used a few times lately.
//!
//! A pure function of numbers, so that every history the launcher keeps (flag
//! values, later opened files) orders its entries the same way.

/// After this long without a use, a value is worth half as much.
pub const HALF_LIFE_SECS: i64 = 30 * 24 * 3600;

/// The weight of `count` uses, the last at `last_used`, as of `now` (both
/// unix seconds). The count is not split by use time: the whole count decays
/// from the last use, which keeps one number and one time per value. A last
/// use in the future (the clock was set back) counts as just now.
pub fn score(count: u32, last_used: i64, now: i64) -> f64 {
    let age = now.saturating_sub(last_used).max(0);
    f64::from(count) * 0.5_f64.powf(age as f64 / HALF_LIFE_SECS as f64)
}

#[cfg(test)]
mod tests {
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
}
