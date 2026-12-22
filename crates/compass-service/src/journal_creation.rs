use super::drives::{Fingerprint, Verdict};
use super::scope::{identity, Scope};
use super::units::Unit;
use crate::log;
use compass_core::condition::code;
use compass_core::Condition;
use compass_windows::{JournalCreation, JournalSizes, VolumeIdentity};
use std::path::Path;

pub(super) const JOURNAL_MAXIMUM: u64 = 32 << 20;
pub(super) const JOURNAL_DELTA: u64 = 8 << 20;

pub(super) type Creator<'a> =
    &'a dyn Fn(&str, u32, &dyn Fn() -> bool) -> anyhow::Result<JournalCreation>;

pub(super) struct JournalMaker<'a> {
    pub(super) mounted: &'a dyn Fn(&Path) -> Option<VolumeIdentity>,
    pub(super) final_path: &'a dyn Fn(&Path) -> Option<String>,
    pub(super) create: Creator<'a>,
}

#[derive(Debug, PartialEq)]
pub(super) enum Made {
    Created(Condition),
    Existing,
    Not(String),
    Withdrawn,
}

pub(super) fn make_journal(
    maker: Option<&JournalMaker>,
    unit: &Unit,
    expected: Option<&Fingerprint>,
    scope: &Scope,
    proceed: &dyn Fn() -> bool,
) -> Made {
    let made = match attempt(maker, unit, expected, scope, proceed) {
        Made::Not(_) if !proceed() => Made::Withdrawn,
        made => made,
    };
    match &made {
        Made::Created(condition) => log::condition(condition),
        Made::Existing => log::info(&format!(
            "{}: a change journal was found active when it was to be created; it is used",
            unit.volume.display()
        )),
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
