#[cfg(windows)]
#[test]
fn the_shared_names_are_the_launchers() {
    // The service, the installer's shortcut and the CLI find the launcher by these names.
    let config: serde_json::Value =
        serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
    assert_eq!(
        config["productName"].as_str(),
        Some(compass_service::SETUP_PRODUCT_NAME)
    );
    assert_eq!(
        config["identifier"].as_str(),
        Some(compass_service::startup::LAUNCHER_ID)
    );
    assert_eq!(
        config["mainBinaryName"]
            .as_str()
            .map(|name| format!("{name}.exe")),
        Some(compass_service::startup::LAUNCHER_EXECUTABLE.to_owned())
    );
}
