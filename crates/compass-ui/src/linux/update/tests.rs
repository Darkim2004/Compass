use super::*;

fn ready(version: &str) -> UpdateStatus {
    UpdateStatus::Ready {
        version: version.into(),
    }
}

fn busy() -> [UpdateStatus; 3] {
    let version = || "1.5.0".to_owned();
    [
        UpdateStatus::Checking,
        UpdateStatus::Downloading {
            version: version(),
            progress: Some(40),
        },
        UpdateStatus::Installing { version: version() },
    ]
}

#[test]
fn only_a_newer_finished_release_is_offered() {
    let offered = |release: &str| {
        is_offered(
            &Version::new(1, 4, 0),
            &Version::parse(release).expect("a version"),
        )
    };
    assert!(offered("1.4.1"));
    assert!(offered("2.0.0"));
    for not in ["1.4.0", "1.3.9", "1.5.0-beta.1"] {
        assert!(!offered(not), "{not}");
    }
}

#[test]
fn a_check_waits_for_what_is_under_way() {
    for status in busy() {
        assert!(!may_check(&status), "{status:?}");
    }
    let available = UpdateStatus::Available {
        version: "1.5.0".into(),
    };
    for status in [UpdateStatus::Idle, ready("1.5.0"), available] {
        assert!(may_check(&status), "{status:?}");
    }
}

#[test]
fn only_the_downloaded_version_that_the_page_showed_is_installed() {
    assert!(may_install(&ready("1.5.0"), "1.5.0"));
    assert!(!may_install(&ready("1.6.0"), "1.5.0"));
    assert!(!may_install(&UpdateStatus::Idle, "1.5.0"));
    for status in busy() {
        assert!(!may_install(&status, "1.5.0"), "{status:?}");
    }
}
