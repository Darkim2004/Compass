use super::*;
use compass_windows::JournalState;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

const E: &str = "\\\\?\\volume{6c97f9a4-0000-0000-0000-100000000000}\\";
const F: &str = "\\\\?\\volume{d5aa8c76-0000-0000-0000-010000000000}\\";
const SERIAL: u32 = 0x04db_1e0a;

fn unit(roots: &[&str]) -> Unit {
    Unit {
        key: identity(Path::new("E:\\")),
        volume: PathBuf::from("E:\\"),
        roots: roots.iter().map(PathBuf::from).collect(),
    }
}

fn identity_of(guid: &str, serial: u32) -> VolumeIdentity {
    VolumeIdentity {
        guid: Some(guid.to_string()),
        serial,
        root_id: 5,
        journal: JournalState::Unknown("not queried".into()),
    }
}

fn expected() -> Fingerprint {
    Fingerprint::of(&identity_of(E, SERIAL)).unwrap()
}

/// The final path of each root as the probe says, the volume on `E:`,
/// and every creation made (the creator, like `create_usn_journal`,
/// asks the permit after its own query of the volume).
struct Drives {
    on_letter: Option<VolumeIdentity>,
    leads: Vec<(&'static str, &'static str)>,
    answer: fn() -> anyhow::Result<JournalCreation>,
    asked: RefCell<Vec<(String, u32)>>,
    /// Where the unit is withdrawn (its drive starts being removed, or
    /// the service is asked to stop), if it is.
    withdraw: Option<Withdraw>,
    withdrawn: Cell<bool>,
}

#[derive(Clone, Copy, PartialEq)]
enum Withdraw {
    /// While a root is probed, which still answers.
    OnProbe,
    /// While a root is probed, which then fails (the drive is going).
    OnFailedProbe,
    /// While the creator queries the volume, before it creates.
    InCreator,
}

impl Drives {
    fn new() -> Self {
        Self {
            on_letter: Some(identity_of(E, SERIAL)),
            leads: vec![
                (
                    "E:\\",
                    "\\\\?\\Volume{6c97f9a4-0000-0000-0000-100000000000}\\",
                ),
                (
                    "E:\\Data",
                    "\\\\?\\Volume{6c97f9a4-0000-0000-0000-100000000000}\\Data",
                ),
            ],
            answer: || {
                Ok(JournalCreation::Created(Ok(JournalSizes {
                    maximum: 2 << 20,
                    allocation_delta: 512 << 10,
                })))
            },
            asked: RefCell::new(Vec::new()),
            withdraw: None,
            withdrawn: Cell::new(false),
        }
    }

    fn make(&self, unit: &Unit, exclusions: &[PathBuf], on: bool) -> Made {
        let mounted = |_: &Path| self.on_letter.clone();
        let final_path = |root: &Path| {
            match self.withdraw {
                Some(Withdraw::OnProbe) => self.withdrawn.set(true),
                Some(Withdraw::OnFailedProbe) => {
                    self.withdrawn.set(true);
                    return None;
                }
                _ => {}
            }
            self.leads
                .iter()
                .find(|(path, _)| identity(Path::new(path)) == identity(root))
                .map(|(_, leads)| leads.to_string())
        };
        let create = |guid: &str, serial: u32, proceed: &dyn Fn() -> bool| {
            if self.withdraw == Some(Withdraw::InCreator) {
                self.withdrawn.set(true);
            }
            if !proceed() {
                return Ok(JournalCreation::Withdrawn);
            }
            self.asked.borrow_mut().push((guid.to_string(), serial));
            (self.answer)()
        };
        let maker = JournalMaker {
            mounted: &mounted,
            final_path: &final_path,
            create: &create,
        };
        let cancel = AtomicBool::new(false);
        let scope = Scope {
            roots: &unit.roots,
            exclusions,
            cancel: &cancel,
        };
        make_journal(
            on.then_some(&maker),
            unit,
            Some(&expected()),
            &scope,
            &|| !self.withdrawn.get(),
        )
    }
}

#[test]
fn a_journal_is_created_on_the_volume_the_polls_saw_named_by_its_guid() {
    let drives = Drives::new();
    let made = drives.make(&unit(&["E:\\"]), &[], true);
    let Made::Created(condition) = made else {
        panic!("{made:?}");
    };
    assert_eq!(condition.code, code::SCAN_JOURNAL_CREATED);
    assert_eq!(condition.path.as_deref(), Some("E:\\"));
    assert!(
        condition
            .message
            .contains("2 MiB, 512 KiB allocation delta (32 MiB, 8 MiB allocation delta asked)"),
        "{}",
        condition.message
    );
    // Named by the identity the polls saw, never by the letter.
    assert_eq!(*drives.asked.borrow(), [(E.to_string(), SERIAL)]);
    // A folder of the volume as a root is the volume's own folder.
    let drives = Drives::new();
    assert!(matches!(
        drives.make(&unit(&["e:\\data\\"]), &[], true),
        Made::Created(_)
    ));
}

/// The letter changed hands between the poll and the creation (issue
/// #95 review): the volume now there is not touched, and neither is the
/// one the polls saw, which the scan would not read.
#[test]
fn nothing_is_created_when_the_letter_does_not_hold_the_volume_the_polls_saw() {
    for on_letter in [
        Some(identity_of(F, 0x7645_f4d9)),
        Some(identity_of(E, 1)),
        None,
    ] {
        let mut drives = Drives::new();
        drives.on_letter = on_letter.clone();
        assert!(
            matches!(drives.make(&unit(&["E:\\"]), &[], true), Made::Not(_)),
            "{on_letter:?}"
        );
        assert!(drives.asked.borrow().is_empty(), "{on_letter:?}");
    }
    // No GUID read for it: nothing to bind the creation to.
    let drives = Drives::new();
    let cancel = AtomicBool::new(false);
    let unit = unit(&["E:\\"]);
    let scope = Scope {
        roots: &unit.roots,
        exclusions: &[],
        cancel: &cancel,
    };
    let maker = JournalMaker {
        mounted: &|_| drives.on_letter.clone(),
        final_path: &|_| Some(E.to_string()),
        create: &|_, _, _| panic!("nothing is created"),
    };
    assert!(matches!(
        make_journal(Some(&maker), &unit, None, &scope, &|| true),
        Made::Not(_)
    ));
}

/// A removal (issue #104) or a stop that comes while the roots are
/// probed, or while the creator queries the volume, wins (issue #95
/// review): the volume is not changed, and the unit is not read, not
/// even walked when the probe failed because the drive is going.
#[test]
fn nothing_is_created_or_read_when_the_unit_is_withdrawn_during_the_checks() {
    for withdraw in [
        Withdraw::OnProbe,
        Withdraw::OnFailedProbe,
        Withdraw::InCreator,
    ] {
        let mut drives = Drives::new();
        drives.withdraw = Some(withdraw);
        assert_eq!(
            drives.make(&unit(&["E:\\", "E:\\Data"]), &[], true),
            Made::Withdrawn
        );
        assert!(drives.asked.borrow().is_empty());
        assert!(drives.withdrawn.get());
    }
    // A probe that fails with the unit still admitted is a refusal: the
    // unit is walked.
    let mut drives = Drives::new();
    drives.leads.clear();
    assert!(matches!(
        drives.make(&unit(&["E:\\"]), &[], true),
        Made::Not(_)
    ));
}

/// A root that leads elsewhere keeps the whole unit walked and watched
/// (issue #95 review): a journal of this volume would record changes
/// under the folder it leads to, not under the root.
#[test]
fn nothing_is_created_when_a_root_is_not_the_volumes_own_folder() {
    for (root, leads) in [
        // A junction to another folder of the same volume.
        (
            "E:\\Alias",
            "\\\\?\\Volume{6c97f9a4-0000-0000-0000-100000000000}\\Data",
        ),
        // Under a junction.
        (
            "E:\\Alias\\Sub",
            "\\\\?\\Volume{6c97f9a4-0000-0000-0000-100000000000}\\Data\\Sub",
        ),
        // A mounted folder, or a junction to another volume.
        (
            "E:\\Mount",
            "\\\\?\\Volume{d5aa8c76-0000-0000-0000-010000000000}\\",
        ),
    ] {
        let mut drives = Drives::new();
        drives.leads.push((root, leads));
        let made = drives.make(&unit(&["E:\\Data", root]), &[], true);
        assert!(matches!(made, Made::Not(_)), "{root}: {made:?}");
        assert!(drives.asked.borrow().is_empty(), "{root}");
    }
    // A root that cannot be opened says nothing of where it leads.
    let drives = Drives::new();
    assert!(matches!(
        drives.make(&unit(&["E:\\Data", "E:\\Gone"]), &[], true),
        Made::Not(_)
    ));
    assert!(drives.asked.borrow().is_empty());
}

#[test]
fn nothing_is_created_when_it_is_turned_off_or_every_root_is_excluded() {
    let drives = Drives::new();
    assert_eq!(
        drives.make(&unit(&["E:\\"]), &[], false),
        Made::Not("create_journals is false in config.json".into())
    );
    let excluded = [PathBuf::from("e:\\data")];
    assert!(matches!(
        drives.make(&unit(&["E:\\Data"]), &excluded, true),
        Made::Not(_)
    ));
    assert!(drives.asked.borrow().is_empty());
}

#[test]
fn what_the_volume_answers_is_reported_as_it_is() {
    let mut drives = Drives::new();
    drives.answer = || Ok(JournalCreation::Existing);
    assert_eq!(drives.make(&unit(&["E:\\"]), &[], true), Made::Existing);
    drives.answer = || Ok(JournalCreation::Refused("it is read-only".into()));
    assert_eq!(
        drives.make(&unit(&["E:\\"]), &[], true),
        Made::Not("it is read-only".into())
    );
    drives.answer = || Ok(JournalCreation::NotAbsent(1178));
    assert!(matches!(
        drives.make(&unit(&["E:\\"]), &[], true),
        Made::Not(_)
    ));
    drives.answer = || anyhow::bail!("FSCTL_CREATE_USN_JOURNAL failed with Win32 error 19");
    assert!(matches!(
        drives.make(&unit(&["E:\\"]), &[], true),
        Made::Not(_)
    ));
    // Created, then deleted by someone before it was read back: still
    // reported as created.
    drives.answer = || {
        Ok(JournalCreation::Created(Err(
            "FSCTL_QUERY_USN_JOURNAL failed with Win32 error 1178".into(),
        )))
    };
    let made = drives.make(&unit(&["E:\\"]), &[], true);
    let Made::Created(condition) = made else {
        panic!("{made:?}");
    };
    assert!(
        condition.message.contains("could not be read back"),
        "{}",
        condition.message
    );
}

#[test]
fn sizes_read_as_journal_sizes_go() {
    assert_eq!(bytes(32 << 20), "32 MiB");
    assert_eq!(bytes(31 << 20), "31 MiB");
    assert_eq!(bytes(8_126_464), "7.75 MiB");
    assert_eq!(bytes(512 << 10), "512 KiB");
    assert_eq!(bytes(1000), "1000 bytes");
}
