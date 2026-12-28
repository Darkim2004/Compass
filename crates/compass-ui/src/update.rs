use serde::Serialize;
use std::time::{Duration, Instant, SystemTime};

pub const FIRST_CHECK_DELAY: Duration = Duration::from_secs(60);
pub const CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const TICK: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum CheckOutcome {
    Latest { version: String },
    Found { version: String },
    Failed { message: String },
    Busy,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum UpdateStatus {
    Idle,
    Checking,
    Downloading {
        version: String,
        progress: Option<u8>,
    },
    Ready {
        version: String,
    },
    Available {
        version: String,
    },
    Installing {
        version: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct UpdateSnapshot {
    pub seq: u64,
    pub status: UpdateStatus,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Automatic {
    pub on: bool,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    pub check: bool,
    pub wait: Duration,
}

pub fn next_step(
    automatic: Automatic,
    since: &mut Option<(u64, Instant)>,
    now: Instant,
    due: bool,
) -> Step {
    if !automatic.on {
        *since = None;
        return Step {
            check: false,
            wait: TICK,
        };
    }
    let start = match *since {
        Some((generation, start)) if generation == automatic.generation => start,
        _ => {
            *since = Some((automatic.generation, now));
            now
        }
    };
    let waited = now.saturating_duration_since(start);
    if waited < FIRST_CHECK_DELAY {
        Step {
            check: false,
            wait: FIRST_CHECK_DELAY - waited,
        }
    } else {
        Step {
            check: due,
            wait: TICK,
        }
    }
}

pub fn due(last: Option<SystemTime>, now: SystemTime) -> bool {
    match last {
        None => true,
        Some(last) => now
            .duration_since(last)
            .map_or(true, |elapsed| elapsed >= CHECK_INTERVAL),
    }
}

pub fn percent(received: u64, total: Option<u64>) -> Option<u8> {
    let total = total.filter(|total| *total > 0)?;
    Some((received.saturating_mul(100) / total).min(100) as u8)
}

#[cfg(test)]
mod tests;
