pub const HALF_LIFE_SECS: i64 = 30 * 24 * 3600;

pub fn score(count: u32, last_used: i64, now: i64) -> f64 {
    let age = now.saturating_sub(last_used).max(0);
    f64::from(count) * 0.5_f64.powf(age as f64 / HALF_LIFE_SECS as f64)
}

#[cfg(test)]
mod tests;
