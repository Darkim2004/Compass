use compass_core::condition::code;
use compass_core::Severity;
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

// The tray's item, which checks, installs or opens the release's page.
impl UpdateStatus {
    pub fn label(&self) -> String {
        match self {
            Self::Idle => "Check for updates".to_owned(),
            Self::Checking => "Checking for updates…".to_owned(),
            Self::Downloading { version, .. } => format!("Downloading Compass {version}…"),
            Self::Ready { version } => format!("Install Compass {version} and restart"),
            Self::Available { version } => format!("Download Compass {version}…"),
            Self::Installing { version } => format!("Installing Compass {version}…"),
        }
    }

    pub fn is_choosable(&self) -> bool {
        matches!(
            self,
            Self::Idle | Self::Ready { .. } | Self::Available { .. }
        )
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Notice {
    pub severity: Severity,
    pub code: Option<&'static str>,
    pub message: String,
}

// What a check that was asked for in the tray found.
pub fn notice(outcome: &CheckOutcome, in_app: bool) -> Option<Notice> {
    const DOWNLOADS: &str = if cfg!(windows) {
        "get its setup program"
    } else {
        "open its page"
    };
    let (severity, code, message) = match outcome {
        CheckOutcome::Latest { version } => (
            Severity::Info,
            None,
            format!("Compass {version} is the latest version."),
        ),
        CheckOutcome::Found { version } if in_app => (
            Severity::Info,
            Some(code::UPDATE_AVAILABLE),
            format!(
                "Compass {version} is ready to install. Choose \"Install Compass {version} and restart\" in the Compass tray menu, or open Settings."
            ),
        ),
        CheckOutcome::Found { version } => (
            Severity::Info,
            Some(code::UPDATE_AVAILABLE),
            format!(
                "Compass {version} is available. Choose \"Download Compass {version}…\" in the Compass tray menu to {DOWNLOADS}."
            ),
        ),
        CheckOutcome::Failed { message } => {
            (Severity::Error, Some(code::UPDATE_FAILED), message.clone())
        }
        CheckOutcome::Busy => return None,
    };
    Some(Notice {
        severity,
        code,
        message,
    })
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
