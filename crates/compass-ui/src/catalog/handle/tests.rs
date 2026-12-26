use super::*;
use std::sync::mpsc;

#[cfg(windows)]
mod watched;

fn counted() -> (
    impl Fn() -> Catalog + Send + 'static,
    mpsc::Receiver<Instant>,
) {
    let (sender, builds) = mpsc::channel();
    let build = move || {
        let _ = sender.send(Instant::now());
        Catalog::default()
    };
    (build, builds)
}

#[test]
fn the_first_build_waits_for_the_watcher_to_be_open() {
    let (build, builds) = counted();
    let handle = CatalogHandle::start_with(build, Duration::from_secs(60), |_| Ok(())).unwrap();
    assert!(builds.recv_timeout(Duration::from_millis(300)).is_err());
    assert!(!handle.opened(), "on time");
    builds
        .recv_timeout(Duration::from_secs(10))
        .expect("the first build");
    assert!(
        builds.recv_timeout(Duration::from_millis(500)).is_err(),
        "only one"
    );
}

#[test]
fn the_first_build_starts_anyway_and_a_late_watcher_asks_for_one_more() {
    let (build, builds) = counted();
    let first_wait = Duration::from_millis(200);
    let before = Instant::now();
    let handle = CatalogHandle::start_with(build, first_wait, |_| Ok(())).unwrap();
    let first = builds
        .recv_timeout(Duration::from_secs(10))
        .expect("a build with no watcher open");
    assert!(first - before >= first_wait, "{:?}", first - before);
    assert!(handle.opened(), "late");
    builds
        .recv_timeout(Duration::from_secs(10))
        .expect("one more once it is open");
    assert!(
        builds.recv_timeout(Duration::from_millis(500)).is_err(),
        "only one"
    );
}

#[test]
fn the_first_build_starts_at_once_without_a_watcher() {
    let (build, builds) = counted();
    let before = Instant::now();
    let _handle = CatalogHandle::start_with(build, Duration::from_secs(60), |_| {
        Err(std::io::Error::other("no thread"))
    })
    .unwrap();
    builds
        .recv_timeout(Duration::from_secs(10))
        .expect("a build at once");
    assert!(before.elapsed() < Duration::from_secs(10));
}

fn with_problems(problems: &[&str]) -> Catalog {
    Catalog::new(Vec::new(), problems.iter().map(|&p| p.to_owned()).collect())
}

fn aborted(failure: &str) -> Catalog {
    Catalog::not_built(failure.to_owned())
}

#[test]
fn unchanged_catalog_problems_are_reported_once() {
    let mut reports = CatalogReports::default();
    assert_eq!(
        reports.report(&with_problems(&["a: gone"])),
        ["the app catalog skipped 1 item(s): a: gone"]
    );
    assert!(reports.report(&with_problems(&["a: gone"])).is_empty());
}

#[test]
fn only_the_added_problem_is_reported() {
    let mut reports = CatalogReports::default();
    reports.report(&with_problems(&["a: gone"]));
    assert_eq!(
        reports.report(&with_problems(&["a: gone", "b: bad"])),
        ["the app catalog skipped 1 item(s): b: bad"]
    );
}

#[test]
fn a_problem_that_disappears_and_returns_is_reported_again() {
    let mut reports = CatalogReports::default();
    reports.report(&with_problems(&["a: gone"]));
    assert!(reports.report(&with_problems(&[])).is_empty());
    assert_eq!(
        reports.report(&with_problems(&["a: gone"])),
        ["the app catalog skipped 1 item(s): a: gone"]
    );
}

#[test]
fn identical_problems_count_as_separate_occurrences() {
    let mut reports = CatalogReports::default();
    reports.report(&with_problems(&["a: gone", "a: gone"]));
    assert_eq!(
        reports.report(&with_problems(&["a: gone", "a: gone", "a: gone"])),
        ["the app catalog skipped 1 item(s): a: gone"]
    );
}

#[test]
fn an_aborted_build_is_reported_once_and_keeps_the_items_told() {
    let mut reports = CatalogReports::default();
    reports.report(&with_problems(&["a: gone"]));
    assert_eq!(
        reports.report(&aborted("no COM apartment: x")),
        ["the app catalog could not be built: no COM apartment: x"]
    );
    assert!(reports.report(&aborted("no COM apartment: x")).is_empty());
    assert!(reports.report(&with_problems(&["a: gone"])).is_empty());
}

#[test]
fn an_aborted_build_is_reported_again_after_a_build_that_completed() {
    let mut reports = CatalogReports::default();
    reports.report(&aborted("building the catalog panicked"));
    reports.report(&with_problems(&[]));
    assert_eq!(
        reports.report(&aborted("building the catalog panicked")),
        ["the app catalog could not be built: building the catalog panicked"]
    );
}
