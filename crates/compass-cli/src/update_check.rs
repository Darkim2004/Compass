//! `compass status`'s note about a newer version (issue #88): the CLI reads
//! the version in the update feed (`compass_service::release::feed_url`)
//! while it asks the service for its status, and adds an `update.available`
//! info condition when the feed names a newer release. The CLI only tells;
//! the launcher installs. A check that fails or is late says nothing.

use compass_core::condition::code;
use compass_core::Condition;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Set (to anything) to skip the check, for example on a machine that must
/// not reach GitHub.
pub const DISABLE_VARIABLE: &str = "COMPASS_NO_UPDATE_CHECK";

/// The most the check may delay `compass status`, from when it starts.
const BUDGET: Duration = Duration::from_secs(2);

/// The feed is a few hundred bytes; anything larger is not it.
const MAX_FEED_BYTES: u64 = 64 * 1024;

/// A check under way.
pub struct Pending {
    started: Instant,
    latest: Option<mpsc::Receiver<String>>,
}

/// Start reading the feed in the background, unless `DISABLE_VARIABLE` is
/// set.
pub fn start() -> Pending {
    let started = Instant::now();
    if std::env::var_os(DISABLE_VARIABLE).is_some_and(|value| !value.is_empty()) {
        return Pending {
            started,
            latest: None,
        };
    }
    let (sender, receiver) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("compass-update-check".into())
        .spawn(move || {
            if let Some(version) = latest_version() {
                let _ = sender.send(version);
            }
        });
    Pending {
        started,
        latest: spawned.ok().map(|_| receiver),
    }
}

impl Pending {
    /// The note to add, waiting for the feed no longer than the budget
    /// allows.
    pub fn finish(self) -> Option<Condition> {
        let remaining = BUDGET.saturating_sub(self.started.elapsed());
        let latest = self.latest?.recv_timeout(remaining).ok()?;
        available(env!("CARGO_PKG_VERSION"), &latest)
    }
}

/// The version the feed names, or `None` on any failure.
fn latest_version() -> Option<String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(BUDGET))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                // The Windows certificate store, as the launcher's updater.
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .into();
    let mut response = agent
        .get(compass_service::release::feed_url())
        .header("Accept", "application/json")
        .call()
        .ok()?;
    let text = response
        .body_mut()
        .with_config()
        .limit(MAX_FEED_BYTES)
        .read_to_string()
        .ok()?;
    version_in(&text)
}

/// The `version` of a feed (`latest.json`).
fn version_in(feed: &str) -> Option<String> {
    let feed: serde_json::Value = serde_json::from_str(feed).ok()?;
    Some(feed.get("version")?.as_str()?.to_owned())
}

/// The note for a feed naming `latest` when this is `current`: only a newer
/// release, never a pre-release (the feed never names one).
fn available(current: &str, latest: &str) -> Option<Condition> {
    let parse = |version: &str| semver::Version::parse(version.trim_start_matches('v')).ok();
    let (current_version, latest_version) = (parse(current)?, parse(latest)?);
    if latest_version <= current_version || !latest_version.pre.is_empty() {
        return None;
    }
    Some(Condition::info(
        code::UPDATE_AVAILABLE,
        format!(
            "Compass {latest_version} is available (this is {current_version}): {}",
            compass_service::release::release_page(&latest_version.to_string())
        ),
    ))
}

#[cfg(test)]
mod tests;
