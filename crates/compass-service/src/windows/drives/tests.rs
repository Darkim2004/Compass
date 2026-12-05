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

/// The GUID and the serial each tell two volumes apart (issue #39): a
/// reformat may keep the GUID, and only an unreadable GUID with the
/// same serial says nothing.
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
    // Only both values read say anything (user decision, 2026-11-28).
    let unread_reformatted = VolumeIdentity {
        guid: None,
        ..reformatted.clone()
    };
    assert_eq!(saved.verdict(&unread_reformatted), Verdict::Unknown);
    let shouted = Fingerprint::of(&upper).unwrap();
    assert_eq!(shouted.guid, saved.guid, "kept in lower case");
    // One saved in another case is the same all the same.
    let saved_upper = Fingerprint {
        guid: saved.guid.to_uppercase(),
        ..saved.clone()
    };
    assert_eq!(saved_upper, saved);
    assert_eq!(saved_upper.verdict(&e), Verdict::Same);
    // The journal is not the identity: one created again on the same
    // volume leaves it the same.
    let recreated = volume("e", JournalState::Active(3));
    assert_eq!(saved.verdict(&recreated), Verdict::Same);
    // Without a GUID (a SUBST drive) nothing is saved, and the polls
    // compare serials.
    assert_eq!(Fingerprint::of(&unread), None);
    assert!(same_volume(&unread, &unread));
    assert!(!same_volume(&unread, &unread_reformatted));
}

/// A reformat while running is another volume on the letter, not the
/// same one with a new journal.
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
    // Not while its GUID cannot be read: that says nothing, and who was
    // seen there stays until a read in full tells.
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
        unclear: Vec::new(),
    })
}

#[test]
fn an_unclear_letter_and_a_guid_that_cannot_be_read_change_nothing() {
    let e = volume("e", JournalState::Active(2));
    let mut monitor = DriveMonitor::new(mounted(&[("E:\\", &e)]).unwrap().mounted);
    let unclear = || {
        Ok(Probed {
            mounted: Vec::new(),
            unclear: vec![PathBuf::from("E:\\")],
        })
    };
    assert!(monitor.confirms(Path::new("E:\\")));
    // Access denied, say, three times: no evidence that it is gone, nor
    // that it is still the same volume.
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
    // The GUID known before is kept for the next comparison.
    assert!(monitor.observe(mounted(&[("E:\\", &e)])).is_empty());
    assert!(monitor.confirms(Path::new("E:\\")));
    // A poll that could not list the drives confirms nothing either.
    assert!(monitor
        .observe(Err(anyhow!("GetLogicalDrives failed")))
        .is_empty());
    assert!(!monitor.confirms(Path::new("E:\\")));
    assert!(monitor.observe(mounted(&[("E:\\", &e)])).is_empty());
    assert!(monitor.confirms(Path::new("E:\\")));
    // Missed: not confirmed either.
    assert!(monitor.observe(mounted(&[])).is_empty());
    assert!(!monitor.confirms(Path::new("E:\\")));
}

/// Only a letter that positively holds the volume the polls saw there
/// holds it: another volume does not, and neither does a letter with
/// nothing on it.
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

    // Taken to be there without an identity: being there is enough.
    assert!(DriveMonitor::assumed(std::slice::from_ref(&system)).holds(&system));
    let free = ('D'..='Z')
        .rev()
        .map(|letter| PathBuf::from(format!("{letter}:\\")))
        .find(|root| !root.exists())
        .expect("a free drive letter");
    let gone = DriveMonitor::assumed(std::slice::from_ref(&free));
    assert!(!gone.holds(&free) && !gone.replaced(&free));
    // A network share is not followed by the polls: nothing says it
    // changed.
    assert!(gone.holds(Path::new(r"\\server\share\data")));
}

/// What `holds` compares, for a journal batch to be committed: a GUID
/// that cannot be read now is no match, since every NTFS root has the
/// same file ID (issue #94). The monitor alone fills it in, as no
/// evidence of another volume.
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
    // E: is there: who it is is learnt, and what was indexed there is
    // checked, since it may have been another volume. F: is not: it
    // departs like any volume, after two probes.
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

    // Missing once: not gone yet, but not mounted either.
    assert!(monitor.observe(mounted(&[("C:\\", &c)])).is_empty());
    assert!(!monitor.mounted(Path::new("E:\\")));
    // A probe that fails neither confirms nor clears the absence.
    assert!(monitor
        .observe(Err(anyhow!("GetLogicalDrives failed")))
        .is_empty());
    assert_eq!(
        monitor.observe(mounted(&[("C:\\", &c)])),
        [Change::Departed(PathBuf::from("E:\\"))]
    );
    assert!(monitor.observe(mounted(&[("C:\\", &c)])).is_empty());

    // Back: an arrival, as any volume on a letter that had none.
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

    // Another volume on the letter, missed or not, replaces it.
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
    // The same letters, so the same `GetLogicalDrives` mask.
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
    // Created (issue #95), then recreated.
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
    // Not compared with the last known one either.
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
