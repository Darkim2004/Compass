use super::{alpha, exit, fades_in, Exit};
use std::time::Duration;

#[test]
fn the_fade_starts_transparent_ends_opaque_and_never_goes_back() {
    assert_eq!(alpha(-0.5), 0);
    assert_eq!(alpha(0.0), 0);
    assert_eq!(alpha(1.0), u8::MAX);
    assert_eq!(alpha(3.0), u8::MAX);
    let mut last = 0;
    for i in 1..=100 {
        let value = alpha(f64::from(i) / 100.0);
        assert!(value >= last, "{i}: {value} after {last}");
        last = value;
    }
}

#[test]
fn the_fade_eases_out() {
    assert!(alpha(0.25) > 85, "a third by a quarter of the time");
    assert!(alpha(0.5) > 153, "60% by half of it");
    assert!(alpha(0.9) < u8::MAX, "still easing at 90%");
}

#[test]
fn a_show_during_the_native_exit_comes_back_at_once() {
    assert!(fades_in(None), "no native exit recorded");
    assert!(!fades_in(Some(Duration::ZERO)));
    assert!(!fades_in(Some(Duration::from_millis(149))));
    assert!(
        fades_in(Some(Duration::from_millis(150))),
        "the exit is over"
    );
    assert!(fades_in(Some(Duration::from_secs(60))));
}

#[test]
fn a_hide_gets_the_native_exit_only_from_a_settled_window_windows_animates() {
    assert_eq!(exit(true, false, true), Exit::Native, "settled");
    assert_eq!(exit(true, true, true), Exit::Instant, "during the opening");
    assert_eq!(
        exit(true, false, false),
        Exit::Instant,
        "window animations off"
    );
    assert_eq!(
        exit(false, false, true),
        Exit::AlreadyHidden,
        "a second hide keeps what the first recorded"
    );
    assert_eq!(exit(false, true, true), Exit::AlreadyHidden);
}
