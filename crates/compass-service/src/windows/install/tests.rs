use super::*;
use crate::windows::test_support::TempDir;
use std::fs;

fn tree(root: &Path) {
    fs::create_dir_all(root.join("logs")).unwrap();
    fs::write(root.join("index.db"), "db").unwrap();
    fs::write(root.join("config.json"), "{}").unwrap();
    fs::write(root.join("logs").join("service.log"), "log").unwrap();
}

#[test]
fn management_without_administrator_rights_says_how_to_get_them() {
    let commands = [
        (ServiceCommand::Install { start: true }, "install"),
        (ServiceCommand::Start, "start"),
        (ServiceCommand::Stop, "stop"),
        (ServiceCommand::Uninstall { purge: true }, "uninstall"),
        (ServiceCommand::InstallerPrepare, "prepare an upgrade of"),
        (ServiceCommand::InstallerSetup, "set up"),
        (ServiceCommand::InstallerRemove { purge: false }, "remove"),
    ];
    for (command, action) in commands {
        let message = require_administrator(command, false)
            .unwrap_err()
            .to_string();
        assert_eq!(
            message,
            format!(
                "administrator rights are required to {action} the Compass service; open the terminal with \"Run as administrator\" and try again"
            )
        );
        require_administrator(command, true).unwrap();
    }
}

#[test]
fn the_setup_owns_only_the_install_directory_its_entry_names() {
    let dir = Path::new(r"C:\Program Files\Compass");
    assert!(names_install_dir(
        Some(r#""C:\Program Files\Compass""#),
        dir
    ));
    assert!(names_install_dir(Some(r"c:\program files\compass\"), dir));
    assert!(!names_install_dir(Some(r#""D:\Apps\Compass""#), dir));
    assert!(!names_install_dir(Some(r#""""#), dir));
    assert!(!names_install_dir(None, dir));
}

#[test]
fn a_setup_owned_installation_refuses_only_install_and_uninstall() {
    let install = ServiceCommand::Install { start: true };
    let message = refuse_if_setup_owned(install, true)
        .unwrap_err()
        .to_string();
    assert!(
        message.contains("run a newer setup to upgrade it"),
        "{message}"
    );
    for purge in [false, true] {
        let uninstall = ServiceCommand::Uninstall { purge };
        let message = refuse_if_setup_owned(uninstall, true)
            .unwrap_err()
            .to_string();
        assert!(
            message.contains("Settings > Apps > Installed apps"),
            "{message}"
        );
        refuse_if_setup_owned(uninstall, false).unwrap();
    }
    refuse_if_setup_owned(install, false).unwrap();
    for command in [
        ServiceCommand::Start,
        ServiceCommand::Stop,
        ServiceCommand::InstallerPrepare,
        ServiceCommand::InstallerSetup,
        ServiceCommand::InstallerRemove { purge: true },
    ] {
        refuse_if_setup_owned(command, true).unwrap();
    }
}

#[test]
fn only_a_missing_service_counts_as_not_installed() {
    let os_error =
        |code: u32| windows_service::Error::Winapi(std::io::Error::from_raw_os_error(code as i32));
    assert_eq!(installed(Ok(7)).unwrap(), Some(7));
    assert_eq!(
        installed::<()>(Err(os_error(ERROR_SERVICE_DOES_NOT_EXIST))).unwrap(),
        None
    );
    // Uninstall used to take any failure to open the service, such as
    // access denied, for "not installed" and report success.
    let denied = installed::<()>(Err(os_error(
        windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED,
    )))
    .unwrap_err();
    assert!(
        format!("{denied:#}").starts_with("open Compass service: "),
        "{denied:#}"
    );
}

#[test]
fn administrator_rights_are_read_from_the_process_token() {
    // Either answer is right, depending on how the tests were started.
    is_administrator().unwrap();
}

#[test]
fn purge_removes_the_whole_directory() {
    let temp = TempDir::new();
    let dir = temp.0.join("Compass");
    tree(&dir);
    let message = purge_directory(&dir, None).unwrap().unwrap();
    assert!(message.starts_with("removed "));
    assert!(!dir.exists());
    // Purging what is already gone is not an error.
    assert_eq!(purge_directory(&dir, None).unwrap(), None);
}

#[test]
fn purge_ignores_a_running_executable_elsewhere() {
    let temp = TempDir::new();
    let dir = temp.0.join("Compass");
    tree(&dir);
    let elsewhere = temp.0.join("dist").join("compass.exe");
    purge_directory(&dir, Some(&elsewhere)).unwrap();
    assert!(!dir.exists());
}

#[test]
fn removing_contents_keeps_only_the_running_executable() {
    let temp = TempDir::new();
    let dir = temp.0.join("Compass");
    tree(&dir);
    let exe = dir.join("compass.exe");
    fs::write(&exe, "exe").unwrap();
    // Identity comparison: a differently cased path still names it.
    let keep = PathBuf::from(exe.to_string_lossy().to_uppercase());
    remove_contents(&dir, Some(&keep)).unwrap();
    let left: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(left, vec![exe]);
}

#[test]
fn purge_does_not_follow_junctions_out_of_the_directory() {
    let temp = TempDir::new();
    let dir = temp.0.join("Compass");
    tree(&dir);
    let outside = temp.0.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep.txt"), "keep").unwrap();
    let junction = dir.join("logs").join("link");
    let output = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&outside)
        .output()
        .expect("run mklink to create a test junction");
    assert!(
        output.status.success(),
        "could not create test junction: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // Also a junction directly in the purged directory.
    let top_junction = dir.join("top-link");
    let output = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&top_junction)
        .arg(&outside)
        .output()
        .unwrap();
    assert!(output.status.success());

    purge_directory(&dir, None).unwrap();
    assert!(!dir.exists());
    assert!(outside.join("keep.txt").is_file());
}

/// A purged directory that is itself a junction (a user's
/// `%LOCALAPPDATA%\Compass` pointing elsewhere): only the junction goes.
#[test]
fn purge_of_a_junction_removes_only_the_junction() {
    let temp = TempDir::new();
    let outside = temp.0.join("outside");
    tree(&outside);
    let dir = temp.0.join("Compass");
    let output = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&dir)
        .arg(&outside)
        .output()
        .expect("run mklink to create a test junction");
    assert!(
        output.status.success(),
        "could not create test junction: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let message = purge_directory(&dir, None).unwrap().unwrap();
    assert!(message.contains("not what it points to"), "{message}");
    assert!(fs::symlink_metadata(&dir).is_err());
    assert!(outside.join("logs").is_dir());
    assert!(outside.join("index.db").is_file());
    // A dangling junction is removed as well.
    let dangling = temp.0.join("dangling");
    let gone = temp.0.join("gone");
    fs::create_dir_all(&gone).unwrap();
    let output = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&dangling)
        .arg(&gone)
        .output()
        .unwrap();
    assert!(output.status.success());
    fs::remove_dir(&gone).unwrap();
    purge_directory(&dangling, None).unwrap();
    assert!(fs::symlink_metadata(&dangling).is_err());
}
