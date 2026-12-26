use super::*;

#[test]
fn only_a_newer_finished_release_is_announced() {
    let newer = |version: &str| newer_than("1.3.0", &format!(r#"{{"version": "{version}"}}"#));
    assert_eq!(newer("1.4.0"), Ok(Some("1.4.0".into())));
    assert_eq!(newer("v1.4.0"), Ok(Some("1.4.0".into())));
    for not in ["1.3.0", "1.2.9", "1.4.0-beta.1"] {
        assert_eq!(newer(not), Ok(None), "{not}");
    }
}

#[test]
fn a_feed_that_cannot_be_read_is_a_failed_check() {
    for feed in ["", "{}", r#"{"version": 4}"#, r#"{"version": "next"}"#] {
        assert!(newer_than("1.3.0", feed).is_err(), "{feed}");
    }
}
