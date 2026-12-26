use crate::currency::{self, Rates};
use crate::json_file;
use crate::platform::folders;
use chrono::NaiveDate;
use compass_core::condition::code;
use compass_core::Severity;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const FEED_URL: &str = "https://www.ecb.europa.eu/stats/eurofxref/eurofxref-daily.xml";
const REFRESH: Duration = Duration::from_secs(12 * 60 * 60);
const RETRY: Duration = Duration::from_secs(15 * 60);
const TICK: Duration = Duration::from_secs(60 * 60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_FEED_BYTES: usize = 64 * 1024;
const FILE: &str = "rates.json";
const DATE_FORMAT: &str = "%Y-%m-%d";

#[derive(Default)]
struct Held {
    on: bool,
    rates: Option<Arc<Rates>>,
    fetched: Option<SystemTime>,
    failed: Option<SystemTime>,
}

pub struct CurrencyRates {
    held: Mutex<Held>,
    wake: Condvar,
    file: Option<PathBuf>,
}

#[derive(Debug, PartialEq, Eq)]
struct Step {
    fetch: bool,
    wait: Duration,
}

fn next(
    on: bool,
    fetched: Option<SystemTime>,
    failed: Option<SystemTime>,
    now: SystemTime,
) -> Step {
    let waiting = |wait: Duration| Step {
        fetch: false,
        wait: wait.min(TICK),
    };
    if !on {
        return waiting(TICK);
    }
    if let Some(elapsed) = failed.and_then(|failed| now.duration_since(failed).ok()) {
        if elapsed < RETRY {
            return waiting(RETRY - elapsed);
        }
    }
    let due_in = fetched
        .and_then(|fetched| now.duration_since(fetched).ok())
        .map_or(Duration::ZERO, |elapsed| REFRESH.saturating_sub(elapsed));
    if due_in.is_zero() {
        Step {
            fetch: true,
            wait: Duration::ZERO,
        }
    } else {
        waiting(due_in)
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cache {
    fetched: u64,
    date: String,
    rates: BTreeMap<String, f64>,
}

impl Cache {
    fn new(rates: &Rates, fetched: SystemTime) -> Cache {
        Cache {
            fetched: fetched
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_secs()),
            date: rates.date().format(DATE_FORMAT).to_string(),
            rates: rates.per_euro().clone(),
        }
    }

    fn rates(self) -> Result<(Rates, SystemTime), String> {
        let date = NaiveDate::parse_from_str(&self.date, DATE_FORMAT)
            .map_err(|error| format!("the date {:?} is invalid: {error}", self.date))?;
        let rates = Rates::new(date, self.rates)?;
        let fetched = UNIX_EPOCH
            .checked_add(Duration::from_secs(self.fetched))
            .ok_or_else(|| format!("the download time {} is invalid", self.fetched))?;
        Ok((rates, fetched))
    }
}

fn read_cache(path: &Path) -> Result<Option<(Rates, SystemTime)>, String> {
    let Some(text) = json_file::read(path).map_err(|error| error.to_string())? else {
        return Ok(None);
    };
    let cache: Cache = serde_json::from_str(&text).map_err(|error| error.to_string())?;
    cache.rates().map(Some)
}

impl CurrencyRates {
    pub fn new(on: bool, data: Option<&Path>) -> CurrencyRates {
        CurrencyRates {
            held: Mutex::new(Held {
                on,
                ..Held::default()
            }),
            wake: Condvar::new(),
            file: data.map(|folder| folder.join(FILE)),
        }
    }

    pub fn current(&self) -> Option<Arc<Rates>> {
        let held = self.held();
        held.on.then(|| held.rates.clone()).flatten()
    }

    pub fn set_enabled(&self, on: bool) -> bool {
        let mut held = self.held();
        let changed = held.on != on;
        held.on = on;
        drop(held);
        self.wake.notify_all();
        changed
    }

    pub fn start(rates: Arc<CurrencyRates>) {
        let spawned = std::thread::Builder::new()
            .name("compass-rates".into())
            .spawn(move || {
                rates.restore();
                rates.schedule();
            });
        if let Err(error) = spawned {
            compass_log::warn(&format!(
                "exchange rates: cannot start their downloads: {error}"
            ));
        }
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(|lock| lock.into_inner())
    }

    fn restore(&self) {
        let Some(path) = &self.file else {
            compass_log::warn(&format!(
                "exchange rates: {}, they are kept in memory only",
                folders::NO_DATA
            ));
            return;
        };
        match read_cache(path) {
            Ok(Some((rates, fetched))) => {
                compass_log::info(&format!(
                    "exchange rates of {} read from {}",
                    rates.date(),
                    path.display()
                ));
                let mut held = self.held();
                held.rates = Some(Arc::new(rates));
                held.fetched = Some(fetched);
            }
            Ok(None) => {}
            Err(error) => compass_log::warn(&format!(
                "exchange rates: {} is unusable, they are downloaded again: {error}",
                path.display()
            )),
        }
    }

    fn schedule(&self) {
        let mut held = self.held();
        loop {
            let step = next(held.on, held.fetched, held.failed, SystemTime::now());
            if step.fetch {
                drop(held);
                let outcome = download().and_then(|feed| currency::parse_ecb(&feed));
                self.finish(outcome, SystemTime::now(), |cache| self.save(cache));
                held = self.held();
                continue;
            }
            held = self
                .wake
                .wait_timeout(held, step.wait)
                .unwrap_or_else(|lock| lock.into_inner())
                .0;
        }
    }

    fn finish(
        &self,
        outcome: Result<Rates, String>,
        now: SystemTime,
        save: impl FnOnce(&Cache) -> io::Result<()>,
    ) {
        let mut held = self.held();
        let accepted =
            outcome.and_then(|candidate| currency::accept(held.rates.as_deref(), candidate));
        match accepted {
            Ok(rates) => {
                let cache = Cache::new(&rates, now);
                let date = rates.date();
                held.rates = Some(Arc::new(rates));
                held.fetched = Some(now);
                held.failed = None;
                drop(held);
                compass_log::info(&format!("exchange rates of {date} downloaded"));
                if let Err(error) = save(&cache) {
                    compass_log::warn(&format!("cannot save the exchange rates: {error}"));
                }
            }
            Err(error) => {
                let first = held.failed.is_none();
                held.failed = Some(now);
                drop(held);
                if first {
                    compass_log::write(
                        Severity::Warning,
                        Some(code::RATES_FAILED),
                        &format!("cannot download the exchange rates: {error}"),
                    );
                }
            }
        }
    }

    fn save(&self, cache: &Cache) -> io::Result<()> {
        match &self.file {
            Some(path) => json_file::save(path, cache),
            None => Ok(()),
        }
    }
}

fn download() -> Result<String, String> {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        // Fails only when another thread installed one first, which is as good.
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    tauri::async_runtime::block_on(fetch()).map_err(|error| format!("{error:#}"))
}

async fn fetch() -> anyhow::Result<String> {
    let client = reqwest::Client::builder()
        .user_agent(concat!("Compass/", env!("CARGO_PKG_VERSION")))
        .timeout(REQUEST_TIMEOUT)
        .https_only(true)
        .build()?;
    let mut response = client.get(FEED_URL).send().await?.error_for_status()?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > MAX_FEED_BYTES {
            anyhow::bail!("the feed is larger than {MAX_FEED_BYTES} bytes");
        }
        body.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8(body)?)
}

#[cfg(test)]
mod tests;
