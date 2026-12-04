//! Creating the change journal of a volume that has none (issue #95).
//!
//! A scan that finds an indexed volume's journal not active
//! (`ERROR_JOURNAL_NOT_ACTIVE`, nothing else) creates one when
//! `config.json` allows it (`create_journals`, on by default), and then
//! follows the volume through it like any journaled volume: its cursor is
//! taken before its enumeration, and the watch it had is dropped once the
//! scan is published. Creating changes the volume, so it is done only on
//! the volume the polls identified on the unit's letter, named by its GUID
//! and serial and never by the letter (`compass_windows::create_usn_journal`,
//! which also requires a fixed, writable NTFS volume), and only when every
//! root of the unit is that volume's own folder: a root that leads elsewhere
//! (a junction, a mounted folder) is followed only by its walk and its
//! watch, which a journal of this volume would not replace.

use super::drives::{Fingerprint, Verdict};
use super::scope::{identity, Scope};
use super::units::Unit;
use crate::log;
use compass_core::condition::code;
use compass_core::Condition;
use compass_windows::{JournalCreation, JournalSizes, VolumeIdentity};
use std::path::Path;

/// The size asked for a created journal, and its allocation delta: the
/// typical settings Everything's documentation gives (issue #95). On the
/// test VM a request of exactly 32 MiB got what a request of 0 gets (1 MiB on
/// 300 MB, 2 MiB on 4 GB, 4 MiB on 12 GB, 32 MiB from 64 GB up;
/// docs/BENCHMARKS.md); the sizes obtained are reported, not corrected (user
/// decision 2026-12-04).
pub(super) const JOURNAL_MAXIMUM: u64 = 32 << 20;
pub(super) const JOURNAL_DELTA: u64 = 8 << 20;

/// Create the journal of the volume with this GUID path and serial, asking
/// the permit given just before the creation.
pub(super) type Creator<'a> =
    &'a dyn Fn(&str, u32, &dyn Fn() -> bool) -> anyhow::Result<JournalCreation>;

/// How a scan creates a missing journal, given apart so that tests can say
/// what the drives hold and see what would be created.
pub(super) struct JournalMaker<'a> {
    /// The volume mounted at a drive root now, if one positively is
    /// (`compass_windows::mount`).
    pub(super) mounted: &'a dyn Fn(&Path) -> Option<VolumeIdentity>,
    /// Where a root leads, named from its volume's GUID path
    /// (`removal::final_path`).
    pub(super) final_path: &'a dyn Fn(&Path) -> Option<String>,
    /// Create the journal of the volume with this GUID path and serial
    /// (`compass_windows::create_usn_journal`, with the sizes above), asking
    /// the permit given just before the creation.
    pub(super) create: Creator<'a>,
}

/// What became of a unit whose journal was not active.
#[derive(Debug, PartialEq)]
pub(super) enum Made {
    /// Created: the condition to report.
    Created(Condition),
    /// One was active by the time it was to be created (another program
    /// made it): it is used as it is.
    Existing,
    /// None was created: why.
    Not(String),
    /// The unit may not be read any more (its drive is being removed, issue
    /// #104) or the service is stopping, as found just before the creation:
    /// nothing was created, and the unit is not read.
    Withdrawn,
}

/// Create the journal of `unit`'s volume, which has none, if `maker` (none
/// when `config.json` turns it off) may: `expected` is who the polls saw on
/// the unit's letter, and `proceed`, asked after every check and just before
/// the volume is changed, whether the unit may still be read (not stopping,
/// not being removed).
pub(super) fn make_journal(
    maker: Option<&JournalMaker>,
    unit: &Unit,
    expected: Option<&Fingerprint>,
    scope: &Scope,
    proceed: &dyn Fn() -> bool,
) -> Made {
    let made = match attempt(maker, unit, expected, scope, proceed) {
        // A probe that failed may have failed because the drive is going
        // (issue #104): the walk that would replace the journal is a read
        // like any other, so it is admitted again first.
        Made::Not(_) if !proceed() => Made::Withdrawn,
        made => made,
    };
    // Logged here, where the volume was changed: the scan that publishes the
    // condition may be stopped or withheld, and the next run finds a journal
    // and cannot tell who made it. (The scan does not log it again.)
    match &made {
        Made::Created(condition) => log::condition(condition),
        Made::Existing => log::info(&format!(
            "{}: a change journal was found active when it was to be created; it is used",
            unit.volume.display()
        )),
        // In the scan's `scan.journal_unavailable` condition, or not read.
        Made::Not(_) | Made::Withdrawn => {}
    }
    made
}

fn attempt(
    maker: Option<&JournalMaker>,
    unit: &Unit,
    expected: Option<&Fingerprint>,
    scope: &Scope,
    proceed: &dyn Fn() -> bool,
) -> Made {
    let Some(maker) = maker else {
        return Made::Not("create_journals is false in config.json".into());
    };
    let Some(expected) = expected else {
        return Made::Not("the volume on its letter was not identified (no GUID read)".into());
    };
    // The letter still holds that volume: what the scan reads through the
    // letter is then the volume the journal is created on.
    let here =
        (maker.mounted)(&unit.volume).is_some_and(|now| expected.verdict(&now) == Verdict::Same);
    if !here {
        return Made::Not("its letter does not positively hold the volume the polls saw".into());
    }
    if !unit.roots.iter().any(|root| scope.contains(root)) {
        return Made::Not("every root on it is excluded".into());
    }
    if let Some(root) = unit.roots.iter().find(|root| {
        let leads = (maker.final_path)(root);
        !is_its_own_folder(root, &unit.volume, &expected.guid, leads.as_deref())
    }) {
        return Made::Not(format!(
            "{} is not that volume's own folder (a junction or a mounted folder, or it \
             cannot be opened), so its walk and its watch stay",
            root.display()
        ));
    }
    // The checks above open the volume and the roots, which takes time: a
    // removal or a stop that came meanwhile wins over the change. The
    // creator asks again after its own query of the volume, just before
    // the creation.
    if !proceed() {
        return Made::Withdrawn;
    }
    match (maker.create)(&expected.guid, expected.serial, proceed) {
        Ok(JournalCreation::Created(sizes)) => Made::Created(created(&unit.volume, sizes)),
        Ok(JournalCreation::Existing) => Made::Existing,
        Ok(JournalCreation::Withdrawn) => Made::Withdrawn,
        Ok(JournalCreation::Refused(why)) => Made::Not(why),
        Ok(JournalCreation::NotAbsent(code)) => Made::Not(format!(
            "the journal query on the volume failed with Win32 error {code}"
        )),
        Err(error) => Made::Not(format!("{error:#}")),
    }
}

/// Whether `root`, on the volume at `volume` (its drive root) whose GUID
/// path is `guid`, leads to `leads` (`final_path`) and that is the same
/// folder of that volume: the walk and the watcher see what the journal
/// records under `root`'s own path. Compared by path identity.
fn is_its_own_folder(root: &Path, volume: &Path, guid: &str, leads: Option<&str>) -> bool {
    let Some(leads) = leads else {
        return false;
    };
    let (root, volume) = (identity(root), identity(volume));
    let Some(relative) = root.strip_prefix(&volume) else {
        return false;
    };
    if !relative.is_empty() && !relative.starts_with('/') {
        return false;
    }
    identity(Path::new(leads)) == format!("{}{relative}", identity(Path::new(guid)))
}

/// The condition of a journal created on `volume`, with the sizes NTFS gave
/// it, or why they could not be read back. It says what was done; whether
/// the volume is then followed through it is the scan's to say.
fn created(volume: &Path, sizes: Result<JournalSizes, String>) -> Condition {
    let asked = format!("{} asked", sizes_text(JOURNAL_MAXIMUM, JOURNAL_DELTA));
    let message = match sizes {
        Ok(got) => format!(
            "created a change journal on {}: {} ({asked})",
            volume.display(),
            sizes_text(got.maximum, got.allocation_delta)
        ),
        Err(why) => format!(
            "created a change journal on {} ({asked}), but its sizes could not be read \
             back: {why}",
            volume.display()
        ),
    };
    Condition::info(code::SCAN_JOURNAL_CREATED, message).with_path(volume.display().to_string())
}

fn sizes_text(maximum: u64, delta: u64) -> String {
    format!("{}, {} allocation delta", bytes(maximum), bytes(delta))
}

/// A size in KiB or MiB, as journal sizes go.
fn bytes(value: u64) -> String {
    const KIB: u64 = 1 << 10;
    const MIB: u64 = 1 << 20;
    match value {
        _ if value >= MIB && value.is_multiple_of(MIB / 4) => {
            format!("{} MiB", value as f64 / MIB as f64)
        }
        _ if value >= KIB && value.is_multiple_of(KIB) => format!("{} KiB", value / KIB),
        _ => format!("{value} bytes"),
    }
}

#[cfg(test)]
mod tests {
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
}
