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
    // An ordinary update, with or without the setup's entry.
    assert!(offered(&v100, &complete(&v100), &v101));
    assert!(offered(&v100, &Recorded::default(), &v101));
    assert!(!offered(&v101, &complete(&v101), &v101));
    assert!(!offered(&v101, &Recorded::default(), &v101));
    // A setup of 1.0.1 replaced the launcher, then failed while copying
    // (both values still 1.0.0) or in its service step (DisplayVersion
    // already 1.0.1): the same release completes it.
    assert!(offered(&v101, &complete(&v100), &v101));
    assert!(offered(&v101, &recorded(Some(&v100), Some(&v101)), &v101));
    assert!(offered(&v101, &complete(&v100), &v102));
    // Never a downgrade of the launcher, nor below DisplayVersion, which
    // the setup would refuse before any hook runs.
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
        (Phase::Checking, "Checking for updates…", false),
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
        // Exactly the phases that cannot be chosen are under way.
        assert_eq!(phase.busy(), !enabled, "{phase:?}");
    }
}

fn updater_config() -> serde_json::Value {
    let config: serde_json::Value =
        serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
    config["plugins"]["updater"].clone()
}

/// A minisign key or signature as the updater stores it: base64 of the
/// minisign text.
fn decoded(base64_text: &str) -> String {
    use base64::Engine;
    String::from_utf8(
        base64::engine::general_purpose::STANDARD
            .decode(base64_text.trim())
            .unwrap(),
    )
    .unwrap()
}

/// The key every update after 1.0.0 must be signed with, and the version
/// binding. The install mode is not the plugin's: `start_setup` passes
/// the arguments.
#[test]
fn the_updater_is_configured_for_the_setup_program() {
    let updater = updater_config();
    minisign_verify::PublicKey::decode(&decoded(updater["pubkey"].as_str().unwrap())).unwrap();
    assert_eq!(updater["requireSignedVersion"], true);
    assert!(updater.get("windows").is_none());
    assert!(updater.get("dangerousInsecureTransportProtocol").is_none());
    assert!(updater.get("allowDowngrades").is_none());
}

/// The release job's check (`release.yml`): the feed it publishes
/// (`COMPASS_RELEASE_FEED`, a `latest.json`) signs the setup
/// (`COMPASS_RELEASE_SETUP`) with the key built into the launcher, for
/// the version the feed names, and names the setup's download URL.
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
    // Covered by the signature just verified.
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
