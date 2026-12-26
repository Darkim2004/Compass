use super::*;

#[test]
fn a_partly_installed_release_is_offered_again_and_nothing_older() {
    let version = |text: &str| semver::Version::parse(text).unwrap();
    let (v100, v101, v102) = (version("1.0.0"), version("1.0.1"), version("1.0.2"));
    let recorded =
        |completed: Option<&semver::Version>, displayed: Option<&semver::Version>| Recorded {
            completed: completed.cloned(),
            displayed: displayed.cloned(),
        };
    let complete = |at: &semver::Version| recorded(Some(at), Some(at));
    assert!(offered(&v100, &complete(&v100), &v101));
    assert!(offered(&v100, &Recorded::default(), &v101));
    assert!(!offered(&v101, &complete(&v101), &v101));
    assert!(!offered(&v101, &Recorded::default(), &v101));
    assert!(offered(&v101, &complete(&v100), &v101));
    assert!(offered(&v101, &recorded(Some(&v100), Some(&v101)), &v101));
    assert!(offered(&v101, &complete(&v100), &v102));
    assert!(!offered(&v102, &complete(&v100), &v101));
    assert!(!offered(&v101, &complete(&v101), &v100));
    assert!(!offered(&v100, &recorded(Some(&v100), Some(&v102)), &v101));
}

#[test]
fn the_setup_runs_as_a_passive_upgrade_and_restarts_the_launcher() {
    assert_eq!(setup_parameters(false), "/P /UPDATE /R");
    assert_eq!(setup_parameters(true), "/P /UPDATE /R /ARGS --hidden");
}

#[test]
fn the_tray_item_says_what_choosing_it_does() {
    let version = || "1.2.3".to_owned();
    let cases = [
        (Phase::Idle, "Check for updates", true),
        (Phase::Restoring, "Checking for updates…", false),
        (Phase::Checking, "Checking for updates…", false),
        (
            Phase::Preparing(version()),
            "Installing Compass 1.2.3…",
            false,
        ),
        (
            Phase::Downloading(version()),
            "Downloading Compass 1.2.3…",
            false,
        ),
        (
            Phase::Ready(version()),
            "Install Compass 1.2.3 and restart",
            true,
        ),
        (Phase::Available(version()), "Download Compass 1.2.3…", true),
        (
            Phase::Installing(version()),
            "Installing Compass 1.2.3…",
            false,
        ),
    ];
    for (phase, label, enabled) in cases {
        assert_eq!(phase.label(), label);
        assert_eq!(phase.enabled(), enabled, "{phase:?}");
        assert_eq!(phase.busy(), !enabled, "{phase:?}");
    }
}

fn updater_config() -> serde_json::Value {
    let config: serde_json::Value =
        serde_json::from_str(include_str!("../../../tauri.conf.json")).unwrap();
    config["plugins"]["updater"].clone()
}

fn decoded(base64_text: &str) -> String {
    use base64::Engine;
    String::from_utf8(
        base64::engine::general_purpose::STANDARD
            .decode(base64_text.trim())
            .unwrap(),
    )
    .unwrap()
}

#[test]
fn the_updater_is_configured_for_the_setup_program() {
    let updater = updater_config();
    minisign_verify::PublicKey::decode(&decoded(updater["pubkey"].as_str().unwrap())).unwrap();
    assert_eq!(updater["requireSignedVersion"], true);
    assert!(updater.get("windows").is_none());
    assert!(updater.get("dangerousInsecureTransportProtocol").is_none());
    assert!(updater.get("allowDowngrades").is_none());
}

#[test]
#[ignore = "needs a built release: COMPASS_RELEASE_FEED and COMPASS_RELEASE_SETUP"]
fn the_release_feed_verifies_against_the_built_in_key() {
    let feed_path = std::env::var("COMPASS_RELEASE_FEED").unwrap();
    let setup_path = std::env::var("COMPASS_RELEASE_SETUP").unwrap();
    let feed: serde_json::Value =
        serde_json::from_slice(&std::fs::read(feed_path).unwrap()).unwrap();
    let version = feed["version"].as_str().unwrap();
    assert_eq!(version, env!("CARGO_PKG_VERSION"));
    let platform = &feed["platforms"]["windows-x86_64"];
    let file_name = Path::new(&setup_path)
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        platform["url"].as_str().unwrap(),
        format!(
            "{}/releases/download/v{version}/{file_name}",
            compass_service::release::REPOSITORY_URL
        )
    );
    let key =
        minisign_verify::PublicKey::decode(&decoded(updater_config()["pubkey"].as_str().unwrap()))
            .unwrap();
    let signature =
        minisign_verify::Signature::decode(&decoded(platform["signature"].as_str().unwrap()))
            .unwrap();
    key.verify(&std::fs::read(&setup_path).unwrap(), &signature, false)
        .unwrap();
    assert!(
        signature
            .trusted_comment()
            .split('\t')
            .any(|field| field == format!("version:{version}")),
        "{}",
        signature.trusted_comment()
    );
}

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
fn the_page_reads_every_state_as_before_and_the_download_with_its_progress() {
    let json = |status: UpdateStatus| serde_json::to_value(status).unwrap();
    let version = || "1.2.3".to_owned();
    assert_eq!(
        json(UpdateStatus::Idle),
        serde_json::json!({ "state": "idle" })
    );
    assert_eq!(
        json(UpdateStatus::Ready { version: version() }),
        serde_json::json!({ "state": "ready", "version": "1.2.3" })
    );
    assert_eq!(
        json(UpdateStatus::Downloading {
            version: version(),
            progress: Some(42)
        }),
        serde_json::json!({ "state": "downloading", "version": "1.2.3", "progress": 42 })
    );
    assert_eq!(
        Phase::Restoring.status(None),
        UpdateStatus::Checking,
        "a restore is shown as a check"
    );
    assert_eq!(
        Phase::Preparing(version()).status(None),
        UpdateStatus::Installing { version: version() }
    );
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

#[test]
fn only_a_check_from_the_tray_is_notified() {
    let latest = CheckOutcome::Latest {
        version: "1.0.0".into(),
    };
    let found = CheckOutcome::Found {
        version: "1.2.3".into(),
    };
    let failed = CheckOutcome::Failed {
        message: "Cannot check for updates: offline".into(),
    };
    for outcome in [&latest, &found, &failed, &CheckOutcome::Busy] {
        assert_eq!(notice(Trigger::Page, outcome, true), None, "{outcome:?}");
        assert_eq!(
            notice(Trigger::Automatic, outcome, true),
            None,
            "{outcome:?}"
        );
    }
    assert_eq!(notice(Trigger::Tray, &CheckOutcome::Busy, true), None);
    let tray = |outcome, in_app| notice(Trigger::Tray, outcome, in_app).unwrap();
    assert_eq!(
        tray(&latest, true),
        Notice {
            severity: Severity::Info,
            code: None,
            message: "Compass 1.0.0 is the latest version.".into()
        }
    );
    let ready = tray(&found, true);
    assert_eq!(
        (ready.severity, ready.code),
        (Severity::Info, Some(code::UPDATE_AVAILABLE))
    );
    assert!(ready.message.contains("Install Compass 1.2.3 and restart"));
    assert!(tray(&found, false)
        .message
        .contains("Download Compass 1.2.3"));
    assert_eq!(
        tray(&failed, true),
        Notice {
            severity: Severity::Error,
            code: Some(code::UPDATE_FAILED),
            message: "Cannot check for updates: offline".into()
        }
    );
}

#[test]
fn a_check_starts_only_from_a_quiet_state_and_an_install_only_from_its_own_download() {
    let version = |text: &str| text.to_owned();
    for quiet in [
        Phase::Idle,
        Phase::Ready(version("1.2.3")),
        Phase::Available(version("1.2.3")),
    ] {
        assert_eq!(admit_check(&quiet), Some(Phase::Checking), "{quiet:?}");
    }
    for busy in [
        Phase::Restoring,
        Phase::Checking,
        Phase::Downloading(version("1.2.3")),
        Phase::Preparing(version("1.2.3")),
        Phase::Installing(version("1.2.3")),
    ] {
        assert_eq!(admit_check(&busy), None, "{busy:?}");
    }
    assert_eq!(
        admit_install(&Phase::Ready(version("1.2.3")), "1.2.3"),
        Some(Phase::Preparing(version("1.2.3")))
    );
    assert_eq!(
        admit_install(&Phase::Ready(version("1.2.4")), "1.2.3"),
        None
    );
    assert_eq!(admit_install(&Phase::Checking, "1.2.3"), None);
    assert_eq!(
        admit_install(&Phase::Preparing(version("1.2.3")), "1.2.3"),
        None,
        "a second click finds the first one under way"
    );
}

#[test]
fn the_tray_item_takes_only_a_newer_publication() {
    let mut applier = TrayApplier::default();
    assert!(applier.apply(2));
    assert!(!applier.apply(1), "an older label posted late");
    assert!(!applier.apply(2));
    assert!(applier.apply(3));
}

#[test]
fn a_hide_is_either_claimed_by_the_window_or_cancelled_by_the_installer() {
    let late = HideClaim::default();
    assert!(late.cancel());
    assert!(!late.claim(), "a callback after the cancel does nothing");
    let claimed = HideClaim::default();
    assert!(claimed.claim());
    assert!(!claimed.cancel(), "the hide is under way");
}

#[derive(Default)]
struct Steps {
    phase: std::cell::RefCell<Option<Phase>>,
    calls: std::cell::RefCell<Vec<String>>,
    flush_fails: bool,
    prepare_fails: bool,
    hide_fails: bool,
    launch_error: Option<LaunchFailure>,
}

impl Steps {
    fn ready(version: &str) -> Self {
        Self {
            phase: std::cell::RefCell::new(Some(Phase::Ready(version.to_owned()))),
            ..Self::default()
        }
    }

    fn note(&self, call: impl Into<String>) {
        self.calls.borrow_mut().push(call.into());
    }

    fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }

    fn phase(&self) -> Phase {
        self.phase.borrow().clone().unwrap()
    }
}

impl InstallSteps for Steps {
    fn claim(&self, version: &str) -> bool {
        let mut phase = self.phase.borrow_mut();
        let next = admit_install(phase.as_ref().unwrap(), version);
        self.note(format!("claim {}", next.is_some()));
        match next {
            Some(next) => {
                *phase = Some(next);
                true
            }
            None => false,
        }
    }

    fn put_back(&self, phase: Phase) {
        self.note(format!("put back {phase:?}"));
        *self.phase.borrow_mut() = Some(phase);
    }

    fn flush(&self, attempt: u64) -> Result<(), String> {
        self.note(format!("flush {attempt}"));
        if self.flush_fails {
            Err("disk full".into())
        } else {
            Ok(())
        }
    }

    fn unseal(&self, attempt: u64) {
        self.note(format!("unseal {attempt}"));
    }

    fn prepare(&self, _version: &str) -> Result<Vec<u8>, String> {
        self.note("prepare");
        if self.prepare_fails {
            Err("the signature does not match".into())
        } else {
            Ok(b"setup".to_vec())
        }
    }

    fn hide(&self) -> Result<(), String> {
        self.note("hide");
        if self.hide_fails {
            Err("the window did not respond".into())
        } else {
            Ok(())
        }
    }

    fn launching(&self, version: &str) {
        self.note("launching");
        *self.phase.borrow_mut() = Some(Phase::Installing(version.to_owned()));
    }

    fn launch(&self, _version: &str, setup: &[u8]) -> Result<(), LaunchFailure> {
        self.note(format!("launch {}", setup.len()));
        match &self.launch_error {
            Some(failure) => Err(failure.clone()),
            None => Ok(()),
        }
    }
}

#[test]
fn an_install_saves_the_settings_then_checks_hides_and_starts_the_setup() {
    let steps = Steps::ready("1.2.3");
    assert_eq!(run_install(&steps, "1.2.3", 1), InstallEnd::Launched);
    assert_eq!(
        steps.calls(),
        [
            "claim true",
            "flush 1",
            "prepare",
            "hide",
            "launching",
            "launch 5"
        ]
    );
    assert_eq!(steps.phase(), Phase::Installing("1.2.3".into()));
}

#[test]
fn a_second_install_or_one_of_another_version_starts_nothing() {
    let steps = Steps::ready("1.2.3");
    *steps.phase.borrow_mut() = Some(Phase::Preparing("1.2.3".into()));
    assert_eq!(run_install(&steps, "1.2.3", 2), InstallEnd::Busy);
    let replaced = Steps::ready("1.2.4");
    assert_eq!(run_install(&replaced, "1.2.3", 1), InstallEnd::Busy);
    assert_eq!(steps.calls(), ["claim false"]);
    assert_eq!(replaced.phase(), Phase::Ready("1.2.4".into()));
}

#[test]
fn a_window_that_does_not_hide_in_time_unseals_before_the_install_is_offered_again() {
    let steps = Steps {
        hide_fails: true,
        ..Steps::ready("1.2.3")
    };
    assert_eq!(
        run_install(&steps, "1.2.3", 1),
        InstallEnd::Before("The update could not start: the window did not respond.".into())
    );
    assert_eq!(
        steps.calls(),
        [
            "claim true",
            "flush 1",
            "prepare",
            "hide",
            "unseal 1",
            "put back Ready(\"1.2.3\")"
        ],
        "no setup started"
    );
}

#[test]
fn settings_that_cannot_be_saved_stop_the_install_with_the_window_shown() {
    let steps = Steps {
        flush_fails: true,
        ..Steps::ready("1.2.3")
    };
    let InstallEnd::Before(message) = run_install(&steps, "1.2.3", 4) else {
        panic!("stopped before the hide");
    };
    assert!(message.contains("couldn't be saved") && message.contains("disk full"));
    assert_eq!(
        steps.calls(),
        [
            "claim true",
            "flush 4",
            "unseal 4",
            "put back Ready(\"1.2.3\")"
        ]
    );
}

#[test]
fn a_bad_download_is_no_longer_offered() {
    let steps = Steps {
        prepare_fails: true,
        ..Steps::ready("1.2.3")
    };
    assert!(matches!(
        run_install(&steps, "1.2.3", 1),
        InstallEnd::Before(message) if message.contains("signature")
    ));
    assert_eq!(steps.phase(), Phase::Idle, "Check now, not Install");
    assert!(!steps.calls().contains(&"hide".to_owned()));
    let calls = steps.calls();
    assert_eq!(&calls[calls.len() - 2..], ["unseal 1", "put back Idle"]);
}

#[test]
fn a_declined_prompt_says_nothing_and_another_failure_is_reported_after_the_hide() {
    let declined = Steps {
        launch_error: Some(LaunchFailure::Declined),
        ..Steps::ready("1.2.3")
    };
    assert_eq!(run_install(&declined, "1.2.3", 1), InstallEnd::Declined);
    assert_eq!(declined.phase(), Phase::Ready("1.2.3".into()));
    let calls = declined.calls();
    assert_eq!(
        &calls[calls.len() - 2..],
        ["unseal 1", "put back Ready(\"1.2.3\")"]
    );
    let failed = Steps {
        launch_error: Some(LaunchFailure::Failed("access is denied".into())),
        ..Steps::ready("1.2.3")
    };
    assert!(matches!(
        run_install(&failed, "1.2.3", 1),
        InstallEnd::After(message) if message == "Cannot install Compass 1.2.3: access is denied"
    ));
    assert_eq!(failed.phase(), Phase::Ready("1.2.3".into()));
}

#[test]
fn only_a_cancelled_prompt_counts_as_declined() {
    let code = |raw: u32| launch_failure(std::io::Error::from_raw_os_error(raw as i32));
    assert_eq!(
        code(windows_sys::Win32::Foundation::ERROR_CANCELLED),
        LaunchFailure::Declined
    );
    assert!(matches!(
        code(windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED),
        LaunchFailure::Failed(_)
    ));
    assert!(matches!(
        code(windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND),
        LaunchFailure::Failed(_)
    ));
}

#[test]
fn a_setup_that_cannot_be_written_is_a_failure_not_a_declined_prompt() {
    let root = std::env::temp_dir().join(format!("compass-stage-test-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let blocker = root.join("blocker");
    std::fs::write(&blocker, b"a file where the folder would go").unwrap();
    let staged = stage(&blocker.join("folder"), "1.2.3", b"setup");
    assert!(staged.is_err(), "a folder under a file cannot be made");
    let written = stage(&root.join("folder"), "1.2.3", b"setup").unwrap();
    assert_eq!(std::fs::read(&written).unwrap(), b"setup");
    assert!(written.ends_with("Compass_1.2.3_x64-setup.exe"));
    std::fs::remove_dir_all(&root).unwrap();
}

const PATIENCE: Option<Duration> = Some(Duration::from_millis(50));

#[test]
fn a_hide_that_failed_is_not_taken_for_one_that_happened() {
    let claim = HideClaim::default();
    let (done, hidden) = mpsc::sync_channel(1);
    assert!(claim.claim());
    done.send(Err("the window is gone".into())).unwrap();
    assert_eq!(
        await_hide(&claim, &hidden, PATIENCE),
        Err("the window is gone".into())
    );
    let (done, hidden) = mpsc::sync_channel(1);
    done.send(Ok(())).unwrap();
    assert_eq!(await_hide(&HideClaim::default(), &hidden, PATIENCE), Ok(()));
}

#[test]
fn a_hide_that_never_ran_is_cancelled_so_it_cannot_run_later() {
    let claim = HideClaim::default();
    let (_done, hidden) = mpsc::sync_channel::<Result<(), String>>(1);
    assert_eq!(
        await_hide(&claim, &hidden, PATIENCE),
        Err("the window did not respond".into())
    );
    assert!(!claim.claim(), "a late callback finds it cancelled");
    let (_done, hidden) = mpsc::sync_channel::<Result<(), String>>(1);
    assert_eq!(
        await_hide(&HideClaim::default(), &hidden, None),
        Err("the window did not respond".into()),
        "a callback that could not be posted"
    );
}

#[test]
fn a_claimed_hide_whose_answer_is_lost_does_not_count_as_hidden() {
    let claim = HideClaim::default();
    let (done, hidden) = mpsc::sync_channel::<Result<(), String>>(1);
    assert!(claim.claim());
    drop(done);
    assert_eq!(
        await_hide(&claim, &hidden, PATIENCE),
        Err("the window did not confirm the hide".into())
    );
}
