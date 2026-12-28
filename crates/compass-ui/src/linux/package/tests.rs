use super::*;

const RELEASE: Version = Version::new(1, 5, 0);

fn ended(code: i32, installed: Option<Version>, said: &str) -> Outcome {
    outcome(Some(code), installed.as_ref(), &RELEASE, said)
}

#[test]
fn only_a_package_that_is_installed_whole_has_a_version() {
    assert_eq!(installed_version("installed 1.5.0"), Some(RELEASE));
    let beta = Version::parse("1.5.0-beta.1").ok();
    assert_eq!(installed_version("installed 1.5.0~beta.1"), beta);
    for not in [
        "",
        "installed",
        "installed next",
        "half-configured 1.5.0",
        "config-files 1.5.0",
    ] {
        assert_eq!(installed_version(not), None, "{not}");
    }
}

#[test]
fn a_question_that_got_no_password_is_no_failure() {
    let before = || Some(Version::new(1, 4, 0));
    assert_eq!(ended(126, before(), ""), Outcome::Declined);
    let plasma = "Error executing command as another user: Not authorized\n\nThis incident has been reported.\n";
    assert_eq!(ended(127, before(), plasma), Outcome::Declined);
    let nobody_asks = "Error executing command as another user: No authentication agent found.";
    let failed = Outcome::Failed(nobody_asks.into());
    assert_eq!(ended(127, before(), nobody_asks), failed);
}

#[test]
fn what_is_installed_afterwards_decides_and_not_the_exit_code() {
    assert_eq!(ended(0, Some(RELEASE), ""), Outcome::Installed);
    assert_eq!(ended(107, Some(RELEASE), ""), Outcome::Installed);
    let newer = Some(Version::new(1, 6, 0));
    assert_eq!(ended(0, newer, "Nothing to do."), Outcome::Installed);
    let left_out = ended(0, Some(Version::new(1, 4, 0)), "Nothing to do.");
    assert_eq!(left_out, Outcome::Failed("Nothing to do.".into()));
    let interrupted = ended(100, None, "E: dpkg was interrupted");
    assert_eq!(
        interrupted,
        Outcome::Failed("E: dpkg was interrupted".into())
    );
}

#[test]
fn a_killed_package_manager_has_no_exit_code() {
    let killed = outcome(None, None, &RELEASE, "");
    let reason = "the package manager gave no reason".to_owned();
    assert_eq!(killed, Outcome::Failed(reason));
}

#[test]
fn the_reason_is_what_was_said_last() {
    let zypper = "Reading installed packages...\n\nSystem management is locked by the application with pid 42 (zypper).\nClose this application before trying again.\n\n";
    assert_eq!(
        reason(zypper),
        "System management is locked by the application with pid 42 (zypper). Close this application before trying again."
    );
    let progress = "Reading... 0%\rReading... 100%\r\nE: Unable to locate it\n";
    assert_eq!(reason(progress), "Reading... 100% E: Unable to locate it");
}

#[test]
fn every_manager_has_the_kind_of_package_that_it_installs() {
    let kinds = MANAGERS.map(|manager| (manager.install[0], manager.extension()));
    assert_eq!(
        kinds,
        [
            ("/usr/bin/apt-get", "deb"),
            ("/usr/bin/dnf", "rpm"),
            ("/usr/bin/zypper", "rpm"),
        ]
    );
    for manager in MANAGERS {
        let target = feed_target(Some(manager));
        assert_eq!(target, format!("linux-x86_64-{}", manager.extension()));
    }
}
