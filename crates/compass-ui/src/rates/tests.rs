use super::*;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

const CODES: [&str; 10] = [
    "USD", "JPY", "GBP", "CHF", "SEK", "NOK", "DKK", "PLN", "CZK", "HUF",
];

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let directory = std::env::temp_dir().join(format!(
            "compass-ui-rates-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&directory);
        Self(directory)
    }

    fn file(&self) -> PathBuf {
        self.0.join("Compass").join(FILE)
    }

    fn write(&self, text: &str) {
        std::fs::create_dir_all(self.0.join("Compass")).unwrap();
        std::fs::write(self.file(), text).unwrap();
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn day(text: &str) -> NaiveDate {
    NaiveDate::parse_from_str(text, DATE_FORMAT).unwrap()
}

fn rates_of(date: &str) -> Rates {
    let per_euro = CODES
        .iter()
        .enumerate()
        .map(|(index, code)| ((*code).to_owned(), index as f64 + 1.5))
        .collect();
    Rates::new(day(date), per_euro).unwrap()
}

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

const NOW: u64 = 1_800_000_000;

fn held(rates: &CurrencyRates) -> (Option<Rates>, Option<SystemTime>, Option<SystemTime>) {
    let held = rates.held();
    (held.rates.as_deref().cloned(), held.fetched, held.failed)
}

fn holding(on: bool, rates: Rates, fetched: SystemTime) -> CurrencyRates {
    let cell = CurrencyRates::new(on, None);
    {
        let mut held = cell.held();
        held.rates = Some(Arc::new(rates));
        held.fetched = Some(fetched);
    }
    cell
}

#[test]
fn downloads_at_once_when_nothing_was_ever_downloaded() {
    let step = next(true, None, None, at(NOW));
    assert_eq!(
        step,
        Step {
            fetch: true,
            wait: Duration::ZERO
        }
    );
}

#[test]
fn downloads_again_twelve_hours_after_the_last_download() {
    let hours = |count: u64| count * 60 * 60;
    let fetched = Some(at(NOW - hours(12) + 1));
    assert_eq!(
        next(true, fetched, None, at(NOW)),
        Step {
            fetch: false,
            wait: Duration::from_secs(1)
        }
    );
    assert!(next(true, Some(at(NOW - hours(12))), None, at(NOW)).fetch);
    assert_eq!(
        next(true, Some(at(NOW - hours(1))), None, at(NOW)),
        Step {
            fetch: false,
            wait: TICK
        },
        "a long wait wakes every hour to notice a sleep or a clock change"
    );
}

#[test]
fn a_download_time_in_the_future_is_due() {
    assert!(next(true, Some(at(NOW + 60)), None, at(NOW)).fetch);
}

#[test]
fn retries_a_failure_after_fifteen_minutes() {
    let fetched = Some(at(NOW - 13 * 60 * 60));
    assert_eq!(
        next(true, fetched, Some(at(NOW - 15 * 60 + 1)), at(NOW)),
        Step {
            fetch: false,
            wait: Duration::from_secs(1)
        }
    );
    assert!(next(true, fetched, Some(at(NOW - 15 * 60)), at(NOW)).fetch);
    assert!(next(true, None, Some(at(NOW - 15 * 60)), at(NOW)).fetch);
}

#[test]
fn downloads_nothing_while_switched_off() {
    assert_eq!(
        next(false, None, None, at(NOW)),
        Step {
            fetch: false,
            wait: TICK
        }
    );
}

#[test]
fn the_switch_hides_the_rates_and_reports_only_a_change() {
    let cell = holding(true, rates_of("2026-12-18"), at(NOW));
    assert!(cell.current().is_some());
    assert!(cell.set_enabled(false));
    assert!(!cell.set_enabled(false), "the same value changes nothing");
    assert!(cell.current().is_none());
    assert!(
        held(&cell).0.is_some(),
        "switching off keeps the rates held"
    );
    assert!(cell.set_enabled(true));
    assert_eq!(cell.current().as_deref(), Some(&rates_of("2026-12-18")));
}

#[test]
fn a_download_is_published_and_saved() {
    let cell = CurrencyRates::new(true, None);
    let mut saved = None;
    cell.finish(Ok(rates_of("2026-12-18")), at(NOW), |cache| {
        saved = Some(serde_json::to_value(cache).unwrap());
        Ok(())
    });
    assert_eq!(cell.current().as_deref(), Some(&rates_of("2026-12-18")));
    assert_eq!(
        held(&cell),
        (Some(rates_of("2026-12-18")), Some(at(NOW)), None)
    );
    let saved = saved.expect("the rates are saved");
    assert_eq!(saved["fetched"], NOW);
    assert_eq!(saved["date"], "2026-12-18");
    assert_eq!(saved["rates"]["USD"], 1.5);
}

#[test]
fn rates_that_cannot_be_saved_are_still_used() {
    let cell = CurrencyRates::new(true, None);
    cell.finish(Ok(rates_of("2026-12-18")), at(NOW), |_| {
        Err(io::Error::other("the disk is full"))
    });
    assert_eq!(
        held(&cell),
        (Some(rates_of("2026-12-18")), Some(at(NOW)), None)
    );
    assert!(!next(true, Some(at(NOW)), None, at(NOW)).fetch);
}

#[test]
fn older_rates_are_refused_and_retried_later() {
    let cell = holding(true, rates_of("2026-12-18"), at(NOW - 13 * 60 * 60));
    cell.finish(Ok(rates_of("2026-12-17")), at(NOW), |_| {
        panic!("refused rates are not saved")
    });
    let (rates, fetched, failed) = held(&cell);
    assert_eq!(rates, Some(rates_of("2026-12-18")));
    assert_eq!(fetched, Some(at(NOW - 13 * 60 * 60)));
    assert_eq!(failed, Some(at(NOW)));
    assert_eq!(
        next(true, fetched, failed, at(NOW)),
        Step {
            fetch: false,
            wait: RETRY
        }
    );
}

#[test]
fn a_correction_of_the_same_day_replaces_the_rates() {
    let cell = holding(true, rates_of("2026-12-18"), at(NOW - 60));
    let mut corrected = rates_of("2026-12-18").per_euro().clone();
    corrected.insert("USD".into(), 1.07);
    let corrected = Rates::new(day("2026-12-18"), corrected).unwrap();
    cell.finish(Ok(corrected.clone()), at(NOW), |_| Ok(()));
    assert_eq!(held(&cell), (Some(corrected), Some(at(NOW)), None));
}

#[test]
fn a_failed_download_keeps_what_is_held() {
    let cell = holding(true, rates_of("2026-12-18"), at(NOW - 13 * 60 * 60));
    cell.finish(Err("offline".into()), at(NOW), |_| {
        panic!("nothing is saved after a failure")
    });
    assert_eq!(
        held(&cell),
        (
            Some(rates_of("2026-12-18")),
            Some(at(NOW - 13 * 60 * 60)),
            Some(at(NOW))
        )
    );
    assert!(cell.current().is_some());
}

#[test]
fn the_saved_rates_are_read_back_at_start() {
    let temp = Temp::new();
    json_file::save(&temp.file(), &Cache::new(&rates_of("2026-12-18"), at(NOW))).unwrap();
    let cell = CurrencyRates::new(true, Some(&temp.0));
    cell.restore();
    assert_eq!(
        held(&cell),
        (Some(rates_of("2026-12-18")), Some(at(NOW)), None)
    );
}

#[test]
fn no_saved_rates_is_no_rates() {
    let temp = Temp::new();
    assert_eq!(read_cache(&temp.file()), Ok(None));
    let cell = CurrencyRates::new(true, Some(&temp.0));
    cell.restore();
    assert_eq!(held(&cell), (None, None, None));
}

#[test]
fn an_unusable_saved_file_is_ignored() {
    let valid = serde_json::to_value(Cache::new(&rates_of("2026-12-18"), at(NOW))).unwrap();
    let with = |key: &str, value: serde_json::Value| {
        let mut cache = valid.clone();
        cache[key] = value;
        cache.to_string()
    };
    let mut negative = valid.clone();
    negative["rates"]["USD"] = (-1.0).into();
    let mut few = valid.clone();
    few["rates"].as_object_mut().unwrap().remove("USD");
    for text in [
        "not json".to_owned(),
        with("date", "18 Dec".into()),
        with("fetched", u64::MAX.into()),
        with("extra", true.into()),
        negative.to_string(),
        few.to_string(),
    ] {
        let temp = Temp::new();
        temp.write(&text);
        assert!(read_cache(&temp.file()).is_err(), "{text}");
        let cell = CurrencyRates::new(true, Some(&temp.0));
        cell.restore();
        assert_eq!(held(&cell), (None, None, None), "{text}");
    }
}
