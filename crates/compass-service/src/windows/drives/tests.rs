use super::*;
use anyhow::anyhow;

fn volume(guid: &str, journal: JournalState) -> VolumeIdentity {
    VolumeIdentity {
        guid: Some(format!("\\\\?\\Volume{{{guid}}}\\")),
        serial: 0x5e71_a100,
        root_id: 0x0005_0000_0000_0005,
        journal,
    }
}

#[test]
fn a_volume_is_its_guid_and_its_serial() {
    let e = volume("e", JournalState::Active(2));
    let saved = Fingerprint::of(&e).unwrap();
    assert_eq!(saved.verdict(&e), Verdict::Same);
    let upper = VolumeIdentity {
        guid: e.guid.as_ref().map(|guid| guid.to_uppercase()),
        ..e.clone()
    };
    assert_eq!(saved.verdict(&upper), Verdict::Same);
    let reformatted = VolumeIdentity {
        serial: 0x0bad_cafe,
        ..e.clone()
    };
    assert_eq!(saved.verdict(&reformatted), Verdict::Other);
    assert!(!same_volume(&e, &reformatted));
    let other = volume("other", JournalState::Active(2));
    assert_eq!(saved.verdict(&other), Verdict::Other);
    let unread = VolumeIdentity {
        guid: None,
        ..e.clone()
    };
    assert_eq!(saved.verdict(&unread), Verdict::Unknown);
    let unread_reformatted = VolumeIdentity {
        guid: None,
        ..reformatted.clone()
    };
    assert_eq!(saved.verdict(&unread_reformatted), Verdict::Unknown);
    let shouted = Fingerprint::of(&upper).unwrap();
    assert_eq!(shouted.guid, saved.guid, "kept in lower case");
    let saved_upper = Fingerprint {
        guid: saved.guid.to_uppercase(),
        ..saved.clone()
    };
    assert_eq!(saved_upper, saved);
    assert_eq!(saved_upper.verdict(&e), Verdict::Same);
    let recreated = volume("e", JournalState::Active(3));
    assert_eq!(saved.verdict(&recreated), Verdict::Same);
    assert_eq!(Fingerprint::of(&unread), None);
    assert!(same_volume(&unread, &unread));
    assert!(!same_volume(&unread, &unread_reformatted));
}

#[test]
fn a_volume_formatted_again_replaces_the_one_on_its_letter() {
    let e = volume("e", JournalState::Active(2));
    let mut monitor = DriveMonitor::new(mounted(&[("E:\\", &e)]).unwrap().mounted);
    let reformatted = VolumeIdentity {
        serial: 0x0bad_cafe,
        journal: JournalState::Absent,
        ..e.clone()
    };
    assert_eq!(
        monitor.observe(mounted(&[("E:\\", &reformatted)])),
        [Change::Replaced(PathBuf::from("E:\\"))]
    );
    let mut monitor = DriveMonitor::new(mounted(&[("E:\\", &e)]).unwrap().mounted);
    let unread = VolumeIdentity {
        guid: None,
        ..reformatted.clone()
    };
    assert!(monitor.observe(mounted(&[("E:\\", &unread)])).is_empty());
    assert!(!monitor.confirms(Path::new("E:\\")));
    assert_eq!(
        monitor.observe(mounted(&[("E:\\", &reformatted)])),
        [Change::Replaced(PathBuf::from("E:\\"))]
    );
}

fn mounted(volumes: &[(&str, &VolumeIdentity)]) -> Result<Probed> {
    Ok(Probed {
        mounted: volumes
            .iter()
            .map(|(root, found)| (PathBuf::from(root), (*found).clone()))
            .collect(),
        ..Probed::default()
    })
}

#[test]
fn an_unclear_letter_and_a_guid_that_cannot_be_read_change_nothing() {
    let e = volume("e", JournalState::Active(2));
    let mut monitor = DriveMonitor::new(mounted(&[("E:\\", &e)]).unwrap().mounted);
    let unclear = || {
        Ok(Probed {
            unclear: vec![PathBuf::from("E:\\")],
            ..Probed::default()
        })
    };
    assert!(monitor.confirms(Path::new("E:\\")));
    for _ in 0..3 {
        assert!(monitor.observe(unclear()).is_empty());
        assert!(monitor.mounted(Path::new("E:\\")));
        assert!(!monitor.confirms(Path::new("E:\\")));
    }
    let without_guid = VolumeIdentity {
        guid: None,
        ..e.clone()
    };
    assert!(monitor
        .observe(mounted(&[("E:\\", &without_guid)]))
        .is_empty());
    assert!(!monitor.confirms(Path::new("E:\\")));
    assert!(monitor.observe(mounted(&[("E:\\", &e)])).is_empty());
    assert!(monitor.confirms(Path::new("E:\\")));
    assert!(monitor
        .observe(Err(anyhow!("GetLogicalDrives failed")))
        .is_empty());
    assert!(!monitor.confirms(Path::new("E:\\")));
    assert!(monitor.observe(mounted(&[("E:\\", &e)])).is_empty());
    assert!(monitor.confirms(Path::new("E:\\")));
    assert!(monitor.observe(mounted(&[])).is_empty());
    assert!(!monitor.confirms(Path::new("E:\\")));
    let share = Path::new("\\\\server\\share\\folder");
    assert!(monitor.confirms(share) && monitor.holds(share));
}

#[derive(Clone, Copy)]
enum Poll {
    Unclear,
    KindUnknown,
    WithoutGuid,
    There,
    Nothing,
    Failed,
}

impl Poll {
    fn of_e(self) -> Result<Probed> {
        let e = volume("e", JournalState::Active(2));
        let root = vec![PathBuf::from("E:\\")];
        match self {
            Poll::Unclear => Ok(Probed {
                unclear: root,
                ..Probed::default()
            }),
            Poll::KindUnknown => Ok(Probed {
                kind_unknown: root,
                ..Probed::default()
            }),
            Poll::WithoutGuid => mounted(&[("E:\\", &VolumeIdentity { guid: None, ..e })]),
            Poll::There => mounted(&[("E:\\", &e)]),
            Poll::Nothing => mounted(&[]),
            Poll::Failed => Err(anyhow!("GetLogicalDrives failed")),
        }
    }
}

#[test]
fn a_drive_is_unreadable_from_two_polls_until_it_is_confirmed_or_leaves() {
    use Poll::*;
    type LastChange = Option<fn(PathBuf) -> Change>;
    let known: [(&[(Poll, bool)], LastChange); 7] = [
        (
            &[
                (Unclear, false),
                (Unclear, true),
                (WithoutGuid, true),
                (There, false),
            ],
            None,
        ),
        (
            &[
                (Unclear, false),
                (Unclear, true),
                (Nothing, true),
                (There, false),
            ],
            Some(Change::Remounted),
        ),
        (
            &[
                (Unclear, false),
                (Unclear, true),
                (Nothing, true),
                (Nothing, false),
            ],
            Some(Change::Departed),
        ),
        (
            &[
                (Unclear, false),
                (Unclear, true),
                (Nothing, true),
                (Unclear, true),
                (Nothing, false),
            ],
            Some(Change::Departed),
        ),
        (
            &[
                (Nothing, false),
                (Unclear, false),
                (Unclear, true),
                (Nothing, false),
            ],
            Some(Change::Departed),
        ),
        (&[(Unclear, false), (Failed, false), (Unclear, true)], None),
        (
            &[(KindUnknown, false), (KindUnknown, true), (There, false)],
            None,
        ),
    ];
    let never_seen: [(&[(Poll, bool)], LastChange); 5] = [
        (
            &[
                (Unclear, false),
                (Unclear, true),
                (Nothing, true),
                (Nothing, false),
            ],
            None,
        ),
        (
            &[
                (Unclear, false),
                (Unclear, true),
                (Nothing, true),
                (There, false),
            ],
            Some(Change::Arrived),
        ),
        (
            &[(Unclear, false), (Nothing, false), (Unclear, false)],
            None,
        ),
        (&[(KindUnknown, false), (KindUnknown, false)], None),
        (&[(Unclear, false), (KindUnknown, true)], None),
    ];
    let e = Path::new("E:\\");
    let there = || DriveMonitor::new(There.of_e().unwrap().mounted);
    let cases = known
        .into_iter()
        .map(|case| (there(), case))
        .chain(never_seen.map(|case| (DriveMonitor::default(), case)));
    for (case, (mut monitor, (polls, last_change))) in cases.enumerate() {
        for (at, (poll, unreadable)) in polls.iter().enumerate() {
            let changes = monitor.observe(poll.of_e());
            let expected = last_change.filter(|_| at + 1 == polls.len());
            let expected: Vec<Change> = expected
                .map(|change| change(e.into()))
                .into_iter()
                .collect();
            assert_eq!(changes, expected, "case {case}, poll {at}");
            let reported: Vec<&Path> = monitor.unreadable().collect();
            assert_eq!(!reported.is_empty(), *unreadable, "case {case}, poll {at}");
            assert_eq!(monitor.is_unreadable(&e.join("data")), *unreadable);
        }
    }

    let mut assumed = DriveMonitor::assumed(&[e.to_path_buf()]);
    for _ in 0..3 {
        assert!(assumed.observe(KindUnknown.of_e()).is_empty());
        assert!(!assumed.is_unreadable(e), "never known to be a fixed drive");
    }
}

#[test]
fn a_letter_holds_its_volume_only_when_it_is_positively_there() {
    let system = PathBuf::from(format!(
        "{}\\",
        std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into())
    ));
    let real = compass_windows::volume_identity(&system, false).unwrap();
    let monitor = DriveMonitor::new(vec![(system.clone(), real)]);
    assert!(monitor.holds(&system.join("Windows")));
    assert!(!monitor.replaced(&system));

    let other = DriveMonitor::new(vec![(
        system.clone(),
        volume("other", JournalState::Absent),
    )]);
    assert!(!other.holds(&system));
    assert!(other.replaced(&system));

    assert!(DriveMonitor::assumed(std::slice::from_ref(&system)).holds(&system));
    let free = ('D'..='Z')
        .rev()
        .map(|letter| PathBuf::from(format!("{letter}:\\")))
        .find(|root| !root.exists())
        .expect("a free drive letter");
    let gone = DriveMonitor::assumed(std::slice::from_ref(&free));
    assert!(!gone.holds(&free) && !gone.replaced(&free));
    assert!(gone.holds(Path::new(r"\\server\share\data")));
}

#[test]
fn a_guid_that_cannot_be_read_is_no_positive_match() {
    let e = volume("e", JournalState::Active(2));
    let unread = VolumeIdentity {
        guid: None,
        ..e.clone()
    };
    assert!(same_volume(&e, &e));
    assert!(!same_volume(&e, &unread));
}

#[test]
fn volumes_assumed_at_start_are_found_out_by_the_first_probes() {
    let e = volume("e", JournalState::Active(2));
    let mut monitor = DriveMonitor::assumed(&[PathBuf::from("E:\\"), PathBuf::from("F:\\")]);
    assert_eq!(
        monitor.observe(mounted(&[("E:\\", &e)])),
        [Change::Remounted(PathBuf::from("E:\\"))]
    );
    assert_eq!(
        monitor.observe(mounted(&[("E:\\", &e)])),
        [Change::Departed(PathBuf::from("F:\\"))]
    );
    let other = volume("other", JournalState::Active(3));
    assert_eq!(
        monitor.observe(mounted(&[("E:\\", &other)])),
        [Change::Replaced(PathBuf::from("E:\\"))]
    );
}

#[test]
fn a_volume_counts_as_gone_only_when_missing_twice_and_a_failed_probe_says_nothing() {
    let c = volume("c", JournalState::Active(1));
    let e = volume("e", JournalState::Active(2));
    let mut monitor = DriveMonitor::new(mounted(&[("C:\\", &c), ("E:\\", &e)]).unwrap().mounted);
    assert!(monitor.mounted(Path::new("e:\\data")));

    assert!(monitor.observe(mounted(&[("C:\\", &c)])).is_empty());
    assert!(!monitor.mounted(Path::new("E:\\")));
    assert!(monitor
        .observe(Err(anyhow!("GetLogicalDrives failed")))
        .is_empty());
    assert_eq!(
        monitor.observe(mounted(&[("C:\\", &c)])),
        [Change::Departed(PathBuf::from("E:\\"))]
    );
    assert!(monitor.observe(mounted(&[("C:\\", &c)])).is_empty());

    assert_eq!(
        monitor.observe(mounted(&[("C:\\", &c), ("E:\\", &e)])),
        [Change::Arrived(PathBuf::from("E:\\"))]
    );
    assert!(monitor.mounted(Path::new("E:\\")));
}

#[test]
fn a_volume_back_after_one_poll_is_remounted_and_another_one_replaces_it() {
    let e = volume("e", JournalState::Absent);
    let other = volume("other", JournalState::Absent);
    let mut monitor = DriveMonitor::new(mounted(&[("E:\\", &e)]).unwrap().mounted);
    assert!(monitor.observe(mounted(&[])).is_empty());
    assert_eq!(
        monitor.observe(mounted(&[("E:\\", &e)])),
        [Change::Remounted(PathBuf::from("E:\\"))]
    );
    assert!(monitor.observe(mounted(&[("E:\\", &e)])).is_empty());

    assert_eq!(
        monitor.observe(mounted(&[("E:\\", &other)])),
        [Change::Replaced(PathBuf::from("E:\\"))]
    );
    assert!(monitor.observe(mounted(&[])).is_empty());
    assert_eq!(
        monitor.observe(mounted(&[("E:\\", &e)])),
        [Change::Replaced(PathBuf::from("E:\\"))]
    );
}

#[test]
fn volumes_that_swap_letters_replace_each_other() {
    let (d, e) = (
        volume("d", JournalState::Active(1)),
        volume("e", JournalState::Active(2)),
    );
    let mut monitor = DriveMonitor::new(mounted(&[("D:\\", &d), ("E:\\", &e)]).unwrap().mounted);
    assert_eq!(
        monitor.observe(mounted(&[("D:\\", &e), ("E:\\", &d)])),
        [
            Change::Replaced(PathBuf::from("D:\\")),
            Change::Replaced(PathBuf::from("E:\\"))
        ]
    );
}

#[test]
fn a_journal_that_changes_is_a_remount_and_one_that_cannot_be_read_is_not() {
    let mut monitor = DriveMonitor::new(
        mounted(&[("E:\\", &volume("e", JournalState::Absent))])
            .unwrap()
            .mounted,
    );
    for journal in [JournalState::Active(1), JournalState::Active(2)] {
        assert_eq!(
            monitor.observe(mounted(&[("E:\\", &volume("e", journal))])),
            [Change::Remounted(PathBuf::from("E:\\"))]
        );
    }
    let unknown = JournalState::Unknown("access denied".into());
    assert!(monitor
        .observe(mounted(&[("E:\\", &volume("e", unknown))]))
        .is_empty());
    assert!(monitor
        .observe(mounted(&[("E:\\", &volume("e", JournalState::Active(2)))]))
        .is_empty());
}

#[test]
fn eligible_letters_are_the_fixed_drives_or_the_configured_ones() {
    let fixed = Eligible::FixedDrives;
    assert!(fixed.admits(Path::new("E:\\"), DriveKind::Fixed));
    assert!(!fixed.admits(Path::new("F:\\"), DriveKind::Removable));
    let configured = Eligible::Letters(vec![identity(Path::new("F:\\"))]);
    assert!(configured.admits(Path::new("f:\\"), DriveKind::Removable));
    assert!(!configured.admits(Path::new("E:\\"), DriveKind::Fixed));
}
