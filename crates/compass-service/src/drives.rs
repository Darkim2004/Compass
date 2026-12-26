use super::config::Roots;
use super::scope::identity;
use super::units::{units_of, Unit};
use crate::log;
use crate::platform::Mounts;
use anyhow::Result;
use compass_core::condition::code;
use compass_core::{Condition, UnopenedDrive};
use compass_windows::{
    dos_device, logical_drives, mount, volume_root, DriveKind, JournalState, Mount, VolumeIdentity,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(super) const DRIVE_POLL_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Eligible {
    FixedDrives,
    Letters(Vec<String>),
}

impl Eligible {
    fn admits(&self, root: &Path, kind: DriveKind) -> bool {
        match self {
            Eligible::FixedDrives => kind == DriveKind::Fixed,
            Eligible::Letters(keys) => keys.contains(&identity(root)),
        }
    }
}

pub(super) type Mounted = Vec<(PathBuf, VolumeIdentity)>;

#[derive(Clone, Debug, Default)]
pub(super) struct Probed {
    pub(super) mounted: Mounted,
    pub(super) unclear: Vec<PathBuf>,
    pub(super) devices: BTreeMap<String, String>,
    pub(super) kind_unknown: Vec<PathBuf>,
}

pub(super) fn probe(eligible: &Eligible, with_journal: bool) -> Result<Probed> {
    let mut probed = Probed::default();
    for drive in logical_drives()? {
        if drive.kind == DriveKind::Unknown && *eligible == Eligible::FixedDrives {
            probed.kind_unknown.push(drive.root);
            continue;
        }
        if !eligible.admits(&drive.root, drive.kind) {
            continue;
        }
        let (found, device) = opened(
            || dos_device(&drive.root),
            || mount(&drive.root, with_journal),
        );
        if let Some(device) = device {
            probed.devices.insert(identity(&drive.root), device);
        }
        match found {
            Mount::Mounted(found) => probed.mounted.push((drive.root, found)),
            Mount::Absent => {}
            Mount::Unknown { .. } => probed.unclear.push(drive.root),
        }
    }
    Ok(probed)
}

fn opened(
    device: impl Fn() -> Option<String>,
    mount: impl FnOnce() -> Mount,
) -> (Mount, Option<String>) {
    let before = device();
    let found = mount();
    let denied = matches!(found, Mount::Unknown { denied: true, .. });
    let device = before.filter(|before| denied && device().as_ref() == Some(before));
    (found, device)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Change {
    Arrived(PathBuf),
    Departed(PathBuf),
    Replaced(PathBuf),
    Remounted(PathBuf),
}

#[derive(Clone, Debug)]
struct Seen {
    root: PathBuf,
    identity: Option<VolumeIdentity>,
    missed: bool,
    confirmed: bool,
}

#[derive(Clone, Debug)]
struct Unread {
    root: PathBuf,
    device: Option<String>,
    lasting: bool,
    missed: bool,
}

#[derive(Debug, Default)]
pub(super) struct DriveMonitor {
    seen: BTreeMap<String, Seen>,
    unclear: Option<BTreeSet<String>>,
    unread: BTreeMap<String, Unread>,
}

impl DriveMonitor {
    pub(super) fn new(mounted: Mounted) -> Self {
        let mut monitor = Self::default();
        for (root, found) in mounted {
            monitor.see(root, Some(found));
        }
        monitor
    }

    pub(super) fn assumed(roots: &[PathBuf]) -> Self {
        let mut monitor = Self::default();
        for root in roots {
            monitor.see(root.clone(), None);
        }
        monitor
    }

    fn see(&mut self, root: PathBuf, identity: Option<VolumeIdentity>) {
        self.seen.insert(
            super::scope::identity(&root),
            Seen {
                confirmed: identity.is_some(),
                root,
                identity,
                missed: false,
            },
        );
    }

    pub(super) fn observe(&mut self, probe: Result<Probed>) -> Vec<Change> {
        let Ok(probed) = probe else {
            for seen in self.seen.values_mut() {
                seen.confirmed = false;
            }
            for unread in self.unread.values_mut() {
                unread.device = None;
            }
            self.unclear = None;
            return Vec::new();
        };
        let unclear: BTreeSet<String> = probed
            .unclear
            .iter()
            .chain(&probed.kind_unknown)
            .map(|root| identity(root))
            .collect();
        self.unclear = Some(unclear.clone());
        let mut now: BTreeMap<String, (PathBuf, VolumeIdentity)> = probed
            .mounted
            .into_iter()
            .map(|(root, found)| (identity(&root), (root, found)))
            .collect();
        let mut changes = Vec::new();
        let mut gone = Vec::new();
        for (key, seen) in self.seen.iter_mut() {
            match now.remove(key) {
                None if unclear.contains(key) => seen.confirmed = false,
                None if seen.missed => {
                    changes.push((key.clone(), Change::Departed(seen.root.clone())));
                    gone.push(key.clone());
                }
                None => {
                    seen.missed = true;
                    seen.confirmed = false;
                }
                Some((_, found))
                    if found.guid.is_none()
                        && seen
                            .identity
                            .as_ref()
                            .is_some_and(|known| known.guid.is_some()) =>
                {
                    seen.confirmed = false;
                }
                Some((root, found)) => {
                    let change = match &seen.identity {
                        Some(known) if !same_volume(known, &found) => {
                            Some(Change::Replaced(root.clone()))
                        }
                        Some(known) if seen.missed || journal_changed(known, &found) => {
                            Some(Change::Remounted(root.clone()))
                        }
                        None => Some(Change::Remounted(root.clone())),
                        _ => None,
                    };
                    if let Some(change) = change {
                        changes.push((key.clone(), change));
                    }
                    *seen = Seen {
                        root,
                        identity: Some(found),
                        missed: false,
                        confirmed: true,
                    };
                }
            }
        }
        for key in gone {
            self.seen.remove(&key);
            self.unread.remove(&key);
        }
        for (key, (root, found)) in now {
            changes.push((key.clone(), Change::Arrived(root.clone())));
            self.seen.insert(
                key,
                Seen {
                    root,
                    identity: Some(found),
                    missed: false,
                    confirmed: true,
                },
            );
        }
        self.note_unread(probed.unclear, probed.kind_unknown);
        for (key, unread) in &mut self.unread {
            unread.device = probed.devices.get(key).cloned();
        }
        changes.sort_by(|(left, _), (right, _)| left.cmp(right));
        changes.into_iter().map(|(_, change)| change).collect()
    }

    fn note_unread(&mut self, unclear: Vec<PathBuf>, kind_unknown: Vec<PathBuf>) {
        let was_eligible = |key: &String| {
            let identified = |seen: &Seen| seen.identity.is_some();
            self.unread.contains_key(key) || self.seen.get(key).is_some_and(identified)
        };
        let mut unread: BTreeMap<String, PathBuf> = kind_unknown
            .into_iter()
            .map(|root| (identity(&root), root))
            .filter(|(key, _)| was_eligible(key))
            .collect();
        unread.extend(unclear.into_iter().map(|root| (identity(&root), root)));
        let seen = &self.seen;
        self.unread.retain(|key, known| {
            if unread.contains_key(key) {
                return true;
            }
            if !known.lasting {
                return false;
            }
            match seen.get(key) {
                Some(seen) => !seen.confirmed,
                None => !std::mem::replace(&mut known.missed, true),
            }
        });
        for (key, root) in unread {
            self.unread
                .entry(key)
                .and_modify(|known| {
                    known.lasting = true;
                    known.missed = false;
                })
                .or_insert(Unread {
                    root,
                    device: None,
                    lasting: false,
                    missed: false,
                });
        }
    }

    pub(super) fn unreadable(&self) -> impl Iterator<Item = &Path> {
        self.unread
            .values()
            .filter(|unread| unread.lasting)
            .map(|unread| unread.root.as_path())
    }

    fn unopened(&self) -> Vec<UnopenedDrive> {
        self.unread
            .values()
            .filter(|unread| unread.lasting)
            .filter_map(|unread| {
                Some(UnopenedDrive {
                    path: unread.root.display().to_string(),
                    device: unread.device.clone()?,
                })
            })
            .collect()
    }

    pub(super) fn is_unreadable(&self, root: &Path) -> bool {
        volume_root(root)
            .ok()
            .and_then(|volume| self.unread.get(&identity(&volume)))
            .is_some_and(|unread| unread.lasting)
    }

    pub(super) fn mounted(&self, root: &Path) -> bool {
        compass_windows::volume_root(root)
            .ok()
            .and_then(|volume| self.seen.get(&identity(&volume)))
            .is_some_and(|seen| !seen.missed)
    }

    pub(super) fn missed(&self, root: &Path) -> bool {
        compass_windows::volume_root(root)
            .ok()
            .and_then(|volume| self.seen.get(&identity(&volume)))
            .is_some_and(|seen| seen.missed)
    }

    pub(super) fn confirms(&self, root: &Path) -> bool {
        let Ok(volume) = volume_root(root) else {
            return true;
        };
        self.seen
            .get(&identity(&volume))
            .is_some_and(|seen| seen.confirmed && !seen.missed)
    }

    fn tells(&self, root: &Path) -> bool {
        let (Ok(volume), Some(unclear)) = (volume_root(root), &self.unclear) else {
            return false;
        };
        let key = identity(&volume);
        match self.seen.get(&key) {
            Some(seen) => {
                seen.confirmed
                    && !seen.missed
                    && seen
                        .identity
                        .as_ref()
                        .is_some_and(|found| found.guid.is_some())
            }
            None => !unclear.contains(&key),
        }
    }

    pub(super) fn replaced(&self, root: &Path) -> bool {
        let Ok(volume) = volume_root(root) else {
            return false;
        };
        let Some(known) = self
            .seen
            .get(&identity(&volume))
            .and_then(|seen| seen.identity.as_ref())
        else {
            return false;
        };
        match mount(&volume, false) {
            Mount::Mounted(now) => {
                (now.guid.is_some() || known.guid.is_none()) && !same_volume(known, &now)
            }
            Mount::Absent | Mount::Unknown { .. } => false,
        }
    }

    pub(super) fn holds(&self, root: &Path) -> bool {
        let Ok(volume) = volume_root(root) else {
            return true;
        };
        let Some(seen) = self.seen.get(&identity(&volume)) else {
            return false;
        };
        match (mount(&volume, false), &seen.identity) {
            (Mount::Mounted(now), Some(known)) => same_volume(known, &now),
            (Mount::Mounted(_), None) => true,
            _ => false,
        }
    }

    fn fingerprint(&self, root: &Path) -> Option<Fingerprint> {
        let volume = volume_root(root).ok()?;
        Fingerprint::of(self.seen.get(&identity(&volume))?.identity.as_ref()?)
    }
}

pub(super) struct Attached {
    listed: Option<Vec<PathBuf>>,
    eligible: Eligible,
    with_journal: bool,
    drives: DriveMonitor,
    mounts: Mounts,
    disks: Vec<PathBuf>,
    pub(super) missing: Vec<Unit>,
    listed_at_start: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Found {
    Mounted(VolumeIdentity),
    Absent,
    Unclear,
}

impl Attached {
    pub(super) fn start(roots: Roots, with_journal: bool) -> (Self, Vec<Unit>) {
        let (listed, eligible) = match roots {
            Roots::Listed(roots) => {
                let letters = roots
                    .iter()
                    .filter_map(|root| volume_root(root).ok())
                    .map(|volume| identity(&volume))
                    .collect();
                (Some(roots), Eligible::Letters(letters))
            }
            Roots::FixedDrives => (None, Eligible::FixedDrives),
        };
        let probed = probe(&eligible, with_journal);
        let listed_at_start = probed.is_ok();
        let drives = match probed {
            Ok(probed) => {
                let mut drives = DriveMonitor::new(probed.mounted);
                for root in probed.unclear.into_iter().chain(probed.kind_unknown) {
                    drives.see(root, None);
                }
                drives
            }
            Err(error) => {
                log::warn(&format!("cannot list the drives: {error:#}"));
                let volumes: Vec<PathBuf> = listed
                    .iter()
                    .flatten()
                    .filter_map(|root| volume_root(root).ok())
                    .collect();
                DriveMonitor::assumed(&volumes)
            }
        };
        let mounts = Mounts::now().unwrap_or_else(|error| {
            log::warn(&format!("cannot tell what is mounted: {error:#}"));
            Mounts::default()
        });
        let disks = match &listed {
            Some(_) => Vec::new(),
            None => mounts.disks(),
        };
        let (units, missing) = match &listed {
            Some(roots) => units_of(roots).into_iter().partition(|unit| {
                volume_root(&unit.volume).is_err() || drives.mounted(&unit.volume)
            }),
            None => {
                let mut roots: Vec<PathBuf> =
                    drives.seen.values().map(|seen| seen.root.clone()).collect();
                roots.extend(disks.iter().cloned());
                (units_of(&roots), Vec::new())
            }
        };
        let attached = Self {
            listed,
            eligible,
            with_journal,
            drives,
            mounts,
            disks,
            missing,
            listed_at_start,
        };
        (attached, units)
    }

    pub(super) fn found(&self, root: &Path) -> Found {
        let Ok(volume) = volume_root(root) else {
            return Found::Unclear;
        };
        match self.drives.seen.get(&identity(&volume)) {
            Some(seen) if seen.missed => Found::Absent,
            Some(seen) => match &seen.identity {
                Some(found) => Found::Mounted(found.clone()),
                None => Found::Unclear,
            },
            None if !self.listed_at_start => Found::Unclear,
            None => match mount(&volume, self.with_journal) {
                Mount::Mounted(found) => Found::Mounted(found),
                Mount::Absent => Found::Absent,
                Mount::Unknown { .. } => Found::Unclear,
            },
        }
    }

    pub(super) fn poll(&mut self) -> Vec<Change> {
        let probed = probe(&self.eligible, self.with_journal);
        self.drives.observe(probed)
    }

    pub(super) fn poll_mounts(&mut self) -> Vec<PathBuf> {
        let Ok(now) = Mounts::now() else {
            return Vec::new();
        };
        let changed = now.changed_since(&self.mounts);
        self.mounts = now;
        if self.listed.is_none() && !changed.is_empty() {
            self.disks = self.mounts.disks();
        }
        changed
    }

    pub(super) fn default_disks(&self) -> Option<Vec<PathBuf>> {
        // None on Windows, whose drives are told by their letters.
        let are_followed = self.listed.is_none() && !self.disks.is_empty();
        are_followed.then(|| self.mounts.still_there(&self.disks))
    }

    #[cfg(test)]
    pub(super) fn observe(&mut self, probed: Probed) -> Vec<Change> {
        self.drives.observe(Ok(probed))
    }

    pub(super) fn mounted(&self, root: &Path) -> bool {
        self.drives.mounted(root)
    }

    pub(super) fn missed(&self, root: &Path) -> bool {
        self.drives.missed(root)
    }

    pub(super) fn confirms(&self, root: &Path) -> bool {
        self.drives.confirms(root)
    }

    pub(super) fn tells(&self, root: &Path) -> bool {
        self.drives.tells(root)
    }

    pub(super) fn replaced(&self, root: &Path) -> bool {
        self.drives.replaced(root)
    }

    pub(super) fn holds(&self, root: &Path) -> bool {
        self.drives.holds(root)
    }

    pub(super) fn fingerprint(&self, root: &Path) -> Option<Fingerprint> {
        self.drives.fingerprint(root)
    }

    pub(super) fn is_unreadable(&self, root: &Path) -> bool {
        self.drives.is_unreadable(root)
    }

    pub(super) fn unreadable_conditions(&self) -> Vec<Condition> {
        self.drives
            .unreadable()
            .map(|drive| {
                let drive = drive.display();
                Condition::warning(
                    code::SCAN_DRIVE_UNREADABLE,
                    format!(
                        "the service cannot read the drive {drive}; \
                         what is on it may be missing or out of date"
                    ),
                )
                .with_path(drive.to_string())
            })
            .collect()
    }

    pub(super) fn unopened(&self) -> Vec<UnopenedDrive> {
        match self.listed {
            Some(_) => Vec::new(),
            None => self.drives.unopened(),
        }
    }

    #[cfg(test)]
    pub(super) fn found_automatically(&mut self) {
        self.listed = None;
    }

    #[cfg(all(test, not(windows)))]
    pub(super) fn last_disks(&mut self, disks: Vec<PathBuf>) {
        self.disks = disks;
    }

    #[cfg(all(test, not(windows)))]
    pub(super) fn last_mounts(&mut self, mounts: Mounts) {
        self.mounts = mounts;
    }

    pub(super) fn missing_conditions(&self) -> Vec<Condition> {
        self.missing.iter().flat_map(missing_conditions).collect()
    }

    pub(super) fn leave(&mut self, unit: &Unit) -> Vec<Condition> {
        if self.listed.is_none() {
            return Vec::new();
        }
        self.missing.retain(|waiting| waiting.key != unit.key);
        self.missing.push(unit.clone());
        missing_conditions(unit)
    }

    pub(super) fn join(&mut self, volume: &Path) -> Vec<Unit> {
        if self.listed.is_none() {
            return units_of(&[volume.to_path_buf()]);
        }
        let (here, away): (Vec<Unit>, Vec<Unit>) = std::mem::take(&mut self.missing)
            .into_iter()
            .partition(|unit| unit.is_on(volume));
        self.missing = away;
        let roots: Vec<PathBuf> = here.into_iter().flat_map(|unit| unit.roots).collect();
        // Which roots are links could not be told while the drive was away.
        units_of(&roots)
    }
}

fn missing_conditions(unit: &Unit) -> Vec<Condition> {
    let drive = volume_root(&unit.volume).unwrap_or_else(|_| unit.volume.clone());
    unit.roots
        .iter()
        .map(|root| {
            Condition::warning(
                code::SCAN_DRIVE_MISSING,
                format!(
                    "{} is not indexed: its drive {} is not connected",
                    root.display(),
                    drive.display()
                ),
            )
            .with_path(root.display().to_string())
        })
        .collect()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Fingerprint {
    pub(super) guid: String,
    pub(super) serial: u32,
}

impl PartialEq for Fingerprint {
    fn eq(&self, other: &Self) -> bool {
        self.serial == other.serial && self.guid.eq_ignore_ascii_case(&other.guid)
    }
}

impl Eq for Fingerprint {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    Same,
    Other,
    Unknown,
}

impl Fingerprint {
    pub(super) fn of(found: &VolumeIdentity) -> Option<Self> {
        Some(Self {
            guid: found.guid.as_ref()?.to_ascii_lowercase(),
            serial: found.serial,
        })
    }

    pub(super) fn verdict(&self, now: &VolumeIdentity) -> Verdict {
        match &now.guid {
            Some(guid) if guid.eq_ignore_ascii_case(&self.guid) && now.serial == self.serial => {
                Verdict::Same
            }
            Some(_) => Verdict::Other,
            None => Verdict::Unknown,
        }
    }
}

fn same_volume(before: &VolumeIdentity, now: &VolumeIdentity) -> bool {
    let volume = match Fingerprint::of(before) {
        Some(known) => known.verdict(now) == Verdict::Same,
        None => now.guid.is_none() && now.serial == before.serial,
    };
    volume && before.root_id == now.root_id
}

fn journal_changed(before: &VolumeIdentity, now: &VolumeIdentity) -> bool {
    let known = |state: &JournalState| !matches!(state, JournalState::Unknown(_));
    known(&before.journal) && known(&now.journal) && before.journal != now.journal
}

#[cfg(test)]
mod tests;
