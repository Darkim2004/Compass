use compass_core::condition::code;
use compass_core::Condition;
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub const DISABLE_VARIABLE: &str = "COMPASS_NO_UPDATE_CHECK";

const HAS_RELEASES: bool = cfg!(windows);

const BUDGET: Duration = Duration::from_secs(2);

const MAX_FEED_BYTES: u64 = 64 * 1024;

pub struct Pending {
    started: Instant,
    latest: Option<mpsc::Receiver<String>>,
}

pub fn start() -> Pending {
    let started = Instant::now();
    let is_disabled = std::env::var_os(DISABLE_VARIABLE).is_some_and(|value| !value.is_empty());
    if is_disabled || !HAS_RELEASES {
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
    pub fn finish(self) -> Option<Condition> {
        let remaining = BUDGET.saturating_sub(self.started.elapsed());
        let latest = self.latest?.recv_timeout(remaining).ok()?;
        available(env!("CARGO_PKG_VERSION"), &latest)
    }
}

fn latest_version() -> Option<String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(BUDGET))
        .tls_config(
            ureq::tls::TlsConfig::builder()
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

fn version_in(feed: &str) -> Option<String> {
    let feed: serde_json::Value = serde_json::from_str(feed).ok()?;
    Some(feed.get("version")?.as_str()?.to_owned())
}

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
