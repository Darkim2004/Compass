use super::*;
use crate::VolumeStatus;
use compass_core::UnopenedDrive;

const G: &str = "G:\\";

fn warning(code: &str, path: &str) -> Condition {
    Condition::warning(code, format!("{code} {path}")).with_path(path)
}

fn unopened(drives: &[&str], complete_without: bool) -> Option<Unopened> {
    let drive = |path: &&str| UnopenedDrive {
        path: (*path).into(),
        device: format!("device of {path}"),
    };
    Some(Unopened {
        drives: drives.iter().map(drive).collect(),
        complete_without,
    })
}

fn search(conditions: Vec<Condition>, unopened: Option<Unopened>) -> Response {
    Response {
        complete: false,
        warnings: messages(&conditions),
        conditions,
        unopened,
        ..Response::new(Vec::new())
    }
}

fn status(conditions: Vec<Condition>, unopened: Option<Unopened>) -> Status {
    Status {
        indexed_entries: 1,
        complete: false,
        last_full_scan_unix: None,
        last_update_unix: None,
        scan_in_progress: false,
        warnings: messages(&conditions),
        last_rescan_reason: None,
        indexing: false,
        conditions,
        unopened,
        volumes: ["C:\\", G]
            .map(|path| VolumeStatus {
                path: path.into(),
                state: VolumeState::Unreadable,
                ..VolumeStatus::default()
            })
            .into(),
        limited: false,
    }
}

fn states(status: &Status) -> Vec<VolumeState> {
    status.volumes.iter().map(|volume| volume.state).collect()
}

fn drive_and_watch(path: &str) -> Vec<Condition> {
    vec![
        warning(code::SCAN_DRIVE_UNREADABLE, path),
        warning(code::WATCH_UNAVAILABLE, path),
    ]
}

fn yes(devices: Vec<String>) -> Vec<bool> {
    vec![true; devices.len()]
}

#[test]
fn a_recognised_drive_is_no_gap_and_only_a_status_mentions_it() {
    let mut found = search(drive_and_watch(G), unopened(&[G], true));
    settle_search_with(&mut found, |devices| {
        assert_eq!(devices, ["device of G:\\"]);
        vec![true]
    });
    assert_eq!(found, Response::new(Vec::new()));

    let mut known = status(drive_and_watch(G), unopened(&[G], true));
    settle_status_with(&mut known, yes);
    assert!(known.complete && known.unopened.is_none());
    let [note] = &known.conditions[..] else {
        panic!("{:?}", known.conditions);
    };
    assert_eq!(
        (note.severity, note.code.as_str(), note.path.as_deref()),
        (
            compass_core::Severity::Info,
            code::SCAN_DRIVE_UNSUPPORTED,
            Some(G)
        )
    );
    assert_eq!(known.warnings, [note.message.as_str()]);
    assert_eq!(
        states(&known),
        [VolumeState::Unreadable, VolumeState::Unsupported]
    );
}

#[test]
fn a_drive_not_recognised_and_one_that_gets_no_answer_stay_as_they_were_sent() {
    for answer in [vec![false], Vec::new()] {
        let sent = search(drive_and_watch(G), unopened(&[G], true));
        let mut found = sent.clone();
        settle_search_with(&mut found, |_| answer.clone());
        let unsettled = Response {
            unopened: None,
            ..sent
        };
        assert_eq!(found, unsettled);

        let mut known = status(drive_and_watch(G), unopened(&[G], true));
        settle_status_with(&mut known, |_| answer);
        assert!(!known.complete && known.unopened.is_none());
        assert_eq!(known.conditions, drive_and_watch(G));
        assert_eq!(states(&known), [VolumeState::Unreadable; 2]);
        assert_eq!(known.warnings, messages(&drive_and_watch(G)));
    }
}

#[cfg(windows)]
#[test]
fn the_index_is_complete_only_if_every_drive_offered_is_recognised_and_nothing_else_is_wrong() {
    let both = || [drive_and_watch(G), drive_and_watch("H:\\")].concat();
    let mut found = search(both(), unopened(&[G, "H:\\"], true));
    settle_search_with(&mut found, |_| vec![true, false]);
    assert!(!found.complete);
    assert_eq!(found.conditions, drive_and_watch("H:\\"));
    assert_eq!(found.warnings, messages(&found.conditions));

    let other = || warning(code::WATCH_UNAVAILABLE, "G:\\x");
    let conditions = [drive_and_watch("g:/"), vec![other()]].concat();
    let mut found = search(conditions, unopened(&[G], false));
    settle_search_with(&mut found, yes);
    assert!(!found.complete);
    assert_eq!(found.conditions, [other()]);
}

#[test]
fn a_reply_that_offers_no_drive_asks_nothing() {
    let sent = search(drive_and_watch(G), None);
    let mut found = sent.clone();
    settle_search_with(&mut found, |_| panic!("nothing to ask about"));
    assert_eq!(found, sent);
}
