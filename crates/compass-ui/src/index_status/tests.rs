use super::*;
use compass_core::condition::code;
use compass_service::VolumeState;

fn volume(path: &str) -> VolumeStatus {
    VolumeStatus {
        path: path.to_owned(),
        state: VolumeState::Ready,
        ..VolumeStatus::default()
    }
}

fn status(volumes: &[&str], conditions: Vec<Condition>) -> Status {
    Status {
        indexed_entries: 7,
        complete: false,
        last_full_scan_unix: None,
        last_update_unix: None,
        scan_in_progress: false,
        warnings: conditions.iter().map(|at| at.message.clone()).collect(),
        last_rescan_reason: None,
        indexing: true,
        conditions,
        unopened: None,
        volumes: volumes.iter().map(|path| volume(path)).collect(),
        limited: false,
    }
}

fn denied(path: &str) -> Condition {
    Condition::warning(code::SCAN_ACCESS_DENIED, "denied").with_path(path)
}

#[cfg(not(windows))]
fn paths_by_volume(volumes: &[&str], conditions: Vec<Condition>) -> Vec<(String, Vec<String>)> {
    let IndexStatus::Up { volumes, .. } = read(Ok(Reply::Status(status(volumes, conditions))))
    else {
        panic!("a status is up");
    };
    volumes
        .into_iter()
        .map(|volume| {
            let paths = volume.conditions.into_iter().filter_map(|at| at.path);
            (volume.status.path, paths.collect())
        })
        .collect()
}

#[cfg(not(windows))]
#[test]
fn a_condition_belongs_to_the_innermost_mount_that_holds_its_path() {
    let conditions = ["/", "/root", "/home/a", "/home", "/homes", "/Home/a"].map(denied);
    let held = paths_by_volume(&["/", "/home"], conditions.into());
    assert_eq!(
        held,
        [
            (
                "/".to_owned(),
                ["/", "/root", "/homes", "/Home/a"]
                    .map(str::to_owned)
                    .into()
            ),
            (
                "/home".to_owned(),
                ["/home/a", "/home"].map(str::to_owned).into()
            ),
        ]
    );
}

#[cfg(windows)]
#[test]
fn a_condition_belongs_to_the_innermost_volume_that_holds_its_path() {
    let conditions = vec![
        denied("c:/users/me"),
        denied("C:\\Links\\Photos\\2020"),
        denied("C:\\Links\\Photos2"),
        denied("\\\\server\\share\\x"),
        denied("E:\\"),
        denied("F:\\gone"),
        Condition::error(code::STORE_WRITE_FAILED, "not saved"),
    ];
    let volumes = ["C:\\", "E:\\", "C:\\links\\photos", "\\\\Server\\Share"];
    let IndexStatus::Up {
        entries,
        complete,
        indexing,
        volumes,
        conditions,
    } = read(Ok(Reply::Status(status(&volumes, conditions))))
    else {
        panic!("a status is up");
    };
    assert_eq!((entries, complete, indexing), (7, false, true));
    let held: Vec<(&str, Vec<&str>)> = volumes
        .iter()
        .map(|volume| {
            let paths = volume.conditions.iter().filter_map(|at| at.path.as_deref());
            (volume.status.path.as_str(), paths.collect())
        })
        .collect();
    assert_eq!(
        held,
        [
            ("C:\\", vec!["c:/users/me", "C:\\Links\\Photos2"]),
            ("E:\\", vec!["E:\\"]),
            ("C:\\links\\photos", vec!["C:\\Links\\Photos\\2020"]),
            ("\\\\Server\\Share", vec!["\\\\server\\share\\x"]),
        ]
    );
    let elsewhere: Vec<&str> = conditions.iter().map(|at| at.code.as_str()).collect();
    assert_eq!(
        elsewhere,
        [code::SCAN_ACCESS_DENIED, code::STORE_WRITE_FAILED]
    );
}

#[test]
fn a_service_without_conditions_keeps_its_warnings() {
    let mut old = status(&[], Vec::new());
    old.warnings = vec!["something is wrong".into()];
    let IndexStatus::Up { conditions, .. } = read(Ok(Reply::Status(old))) else {
        panic!("a status is up");
    };
    assert_eq!(conditions, [Condition::legacy("something is wrong")]);
}

#[test]
fn only_a_status_is_up_and_only_an_unreachable_service_is_down() {
    let not_found = std::io::Error::from(std::io::ErrorKind::NotFound);
    let IndexStatus::Down { severity, code, .. } = read(Err(not_found.into())) else {
        panic!("no pipe is down");
    };
    assert_eq!(
        (severity, code),
        (Severity::Fatal, code::SERVICE_NOT_RUNNING)
    );
    for reply in [
        Ok(Reply::Error("the state is poisoned".into())),
        Ok(Reply::Ack),
        Ok(Reply::Search(compass_core::Response::new(Vec::new()))),
        Err(anyhow!("decode service reply frame")),
    ] {
        let told = format!("{reply:?}");
        assert!(
            matches!(read(reply), IndexStatus::Failed { .. }),
            "{told} is a failure of the page's question"
        );
    }
}
