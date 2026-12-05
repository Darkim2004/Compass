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
mod tests;
