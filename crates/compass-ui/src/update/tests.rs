use super::*;

#[test]
fn an_automatic_check_is_due_daily_and_after_the_clock_goes_back() {
    let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    assert!(due(None, start));
    assert!(!due(Some(start), start + Duration::from_secs(23 * 60 * 60)));
    assert!(due(Some(start), start + CHECK_INTERVAL));
    assert!(due(Some(start), start - Duration::from_secs(1)));
}

#[test]
fn automatic_checks_wait_a_minute_from_each_time_they_are_switched_on() {
    let start = Instant::now();
    let on = |generation| Automatic {
        on: true,
        generation,
    };
    let mut since = None;
    let first = next_step(on(0), &mut since, start, true);
    assert_eq!(
        first,
        Step {
            check: false,
            wait: FIRST_CHECK_DELAY
        }
    );
    let later = next_step(on(0), &mut since, start + Duration::from_secs(20), true);
    assert_eq!(later.wait, Duration::from_secs(40));
    let due = next_step(on(0), &mut since, start + FIRST_CHECK_DELAY, true);
    assert_eq!(
        due,
        Step {
            check: true,
            wait: TICK
        }
    );
    let not_due = next_step(on(0), &mut since, start + 2 * FIRST_CHECK_DELAY, false);
    assert_eq!(
        not_due,
        Step {
            check: false,
            wait: TICK
        }
    );

    let switched_again = start + 3 * FIRST_CHECK_DELAY;
    let again = next_step(on(2), &mut since, switched_again, true);
    assert_eq!(
        again,
        Step {
            check: false,
            wait: FIRST_CHECK_DELAY
        },
        "off and on again between two looks starts the minute again"
    );
}

#[test]
fn switched_off_automatic_checks_only_wait() {
    let mut since = Some((0, Instant::now()));
    let off = Automatic {
        on: false,
        generation: 1,
    };
    assert_eq!(
        next_step(off, &mut since, Instant::now(), true),
        Step {
            check: false,
            wait: TICK
        }
    );
    assert_eq!(since, None);
}

#[test]
fn the_download_progress_is_a_whole_percent_and_unknown_without_a_size() {
    assert_eq!(percent(10, None), None);
    assert_eq!(percent(10, Some(0)), None);
    assert_eq!(percent(0, Some(200)), Some(0));
    assert_eq!(percent(85, Some(200)), Some(42));
    assert_eq!(percent(200, Some(200)), Some(100));
    assert_eq!(percent(250, Some(200)), Some(100));
    assert_eq!(percent(u64::MAX, Some(3)), Some(100));
}
