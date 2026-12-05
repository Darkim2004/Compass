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
mod tests;
