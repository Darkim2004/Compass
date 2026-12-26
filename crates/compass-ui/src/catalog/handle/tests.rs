use super::*;
use crate::platform::watch::{self, Watched};
use std::path::PathBuf;
use std::sync::mpsc;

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

#[test]
fn a_change_made_while_the_first_build_reads_is_followed() {
    let folder = std::env::temp_dir().join(format!(
        "compass-ui-first-build-{}-{:?}",
        std::process::id(),
        thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let (sender, builds) = mpsc::channel();
    let shortcut = folder.join("app.lnk");
    let written = std::sync::atomic::AtomicBool::new(false);
    let build = move || {
        if !written.swap(true, std::sync::atomic::Ordering::Relaxed) {
            std::fs::write(&shortcut, b"x").unwrap();
        }
        let _ = sender.send(());
        Catalog::default()
    };
    let timing = watch::Timing {
        settle: Duration::from_millis(300),
        again: Duration::from_secs(60),
        retry: Duration::from_secs(60),
    };
    let watched = vec![Watched {
        folder: folder.clone(),
        subtree: true,
        writes: false,
    }];
    let _handle = CatalogHandle::start_with(build, Duration::from_secs(60), |handle| {
        let changed = handle.clone();
        let opened = handle.clone();
        watch::spawn(
            "compass-catalog-watch",
            watched,
            timing,
            move || changed.rebuild(),
            move || opened.opened(),
        )
    })
    .unwrap();
    let wait = Duration::from_secs(10);
    builds.recv_timeout(wait).expect("the first build");
    builds.recv_timeout(wait).expect("a build for the shortcut");
    assert!(
        builds.recv_timeout(Duration::from_secs(1)).is_err(),
        "and no third: the open is the first build's"
    );
    let _ = std::fs::remove_dir_all(&folder);
}

fn watched_start(
    name: &str,
    first_wait: Duration,
    open_after: Duration,
    timing: watch::Timing,
) -> (CatalogHandle, mpsc::Receiver<Duration>, PathBuf) {
    let folder = std::env::temp_dir().join(format!(
        "compass-ui-{name}-{}-{:?}",
        std::process::id(),
        thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    let start = Instant::now();
    let (sender, builds) = mpsc::channel();
    let build = move || {
        let _ = sender.send(start.elapsed());
        Catalog::default()
    };
    let watched = vec![Watched {
        folder: folder.clone(),
        subtree: true,
        writes: false,
    }];
    let handle = CatalogHandle::start_with(build, first_wait, |handle| {
        let (changed, opened) = (handle.clone(), handle.clone());
        thread::spawn(move || {
            thread::sleep(open_after);
            watch::spawn(
                "compass-catalog-watch",
                watched,
                timing,
                move || changed.rebuild(),
                move || opened.opened(),
            )
        });
        Ok(())
    })
    .unwrap();
    (handle, builds, folder)
}

#[test]
fn a_late_watcher_open_is_followed_by_a_catch_up_rebuild() {
    let timing = watch::Timing {
        settle: Duration::from_millis(300),
        again: Duration::from_millis(1000),
        retry: Duration::from_secs(60),
    };
    let (_handle, builds, folder) = watched_start(
        "late-open",
        Duration::from_millis(100),
        Duration::from_millis(400),
        timing,
    );
    let wait = Duration::from_secs(10);
    builds.recv_timeout(wait).expect("the first build");
    let opened = builds.recv_timeout(wait).expect("a build at the open");
    let caught_up = builds.recv_timeout(wait).expect("the catch-up");
    assert!(caught_up - opened >= timing.again - Duration::from_millis(50));
    assert!(
        builds.recv_timeout(timing.again * 2).is_err(),
        "and no other"
    );
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn an_open_on_time_asks_for_one_build() {
    let timing = watch::Timing {
        settle: Duration::from_millis(300),
        again: Duration::from_millis(500),
        retry: Duration::from_secs(60),
    };
    let (_handle, builds, folder) = watched_start(
        "on-time-open",
        Duration::from_secs(60),
        Duration::ZERO,
        timing,
    );
    builds
        .recv_timeout(Duration::from_secs(10))
        .expect("the first build");
    assert!(
        builds.recv_timeout(timing.again * 3).is_err(),
        "and no second"
    );
    let _ = std::fs::remove_dir_all(&folder);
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
