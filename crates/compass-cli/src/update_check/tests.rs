use super::*;

#[test]
fn only_a_newer_release_is_announced() {
    let note = available("1.0.0", "1.0.1").unwrap();
    assert_eq!(note.code, code::UPDATE_AVAILABLE);
    assert_eq!(note.severity, compass_core::Severity::Info);
    assert_eq!(
        note.message,
        "Compass 1.0.1 is available (this is 1.0.0): https://github.com/Darkim2004/Compass/releases/tag/v1.0.1"
    );
    assert!(available("1.0.0", "v1.1.0").is_some());
    assert!(available("1.0.0", "1.0.0").is_none());
    assert!(available("1.1.0", "1.0.9").is_none());
    assert!(available("1.0.0", "1.1.0-beta.1").is_none());
    assert!(available("1.0.0", "latest").is_none());
}

#[test]
fn the_version_is_read_from_the_feed() {
    let feed = r#"{"version":"1.0.1","notes":"","pub_date":"2026-12-01T00:00:00Z","platforms":{}}"#;
    assert_eq!(version_in(feed).as_deref(), Some("1.0.1"));
    assert_eq!(version_in(r#"{"version":1}"#), None);
    assert_eq!(version_in("<html>"), None);
}

#[cfg(not(windows))]
#[test]
fn nothing_is_asked_where_there_are_no_releases() {
    let pending = start();
    assert!(pending.latest.is_none());
    assert!(pending.finish().is_none());
}

#[test]
fn the_check_can_be_turned_off() {
    std::env::set_var(DISABLE_VARIABLE, "1");
    let pending = start();
    std::env::remove_var(DISABLE_VARIABLE);
    assert!(pending.latest.is_none());
    assert!(pending.finish().is_none());
}
