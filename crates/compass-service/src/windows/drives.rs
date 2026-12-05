//! Which volumes are mounted, followed from one poll to the next (issue
//! #94), so that a drive connected or removed while the service runs is
//! indexed or left out without a restart.
//!
//! The scanner polls the eligible drive letters every few seconds and hands
//! what it found to a `DriveMonitor`, which says what changed. A volume is
//! told apart by its identity (`VolumeIdentity`: its volume GUID, serial and
//! root file ID; `same_volume`), not only by its letter, since two volumes can swap letters
//! between two polls without the set of letters changing. A probe that fails
//! as a whole says nothing, and a letter has to be missing from two polls in
//! a row before its volume counts as gone.

use super::config::Roots;
use super::scope::identity;
use super::units::{units_of, Unit};
use crate::log;
use anyhow::Result;
use compass_core::condition::code;
use compass_core::Condition;
use compass_windows::{
    logical_drives, mount, volume_root, DriveKind, JournalState, Mount, VolumeIdentity,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How often the scanner probes the drive letters.
pub(super) const DRIVE_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Which drive letters are followed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Eligible {
    /// Every fixed drive: the service's roots when `config.json` lists none.
    FixedDrives,
    /// The drives of the configured roots, of whatever kind, by the
    /// identity of their roots (`c:`).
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

/// The volumes one probe found, by drive root, with their identities.
pub(super) type Mounted = Vec<(PathBuf, VolumeIdentity)>;

/// What one probe found on the eligible letters.
#[derive(Clone, Debug, Default)]
pub(super) struct Probed {
    pub(super) mounted: Mounted,
    /// Letters whose root could not be read for a reason that says nothing
    /// about whether a volume is there (access denied, a volume locked for
    /// a check): they change nothing.
    pub(super) unclear: Vec<PathBuf>,
}

/// Probe the eligible letters. A letter missing from the drives, or whose
/// root is known to hold no usable volume (no medium, no file system), is
/// not mounted as far as indexing goes. An error when the letters
/// themselves cannot be listed. `with_journal` also asks each volume for
/// its change journal, which needs administrator rights.
pub(super) fn probe(eligible: &Eligible, with_journal: bool) -> Result<Probed> {
    let mut probed = Probed::default();
    for drive in logical_drives()? {
        // A drive whose type could not be told may be a fixed one.
        if drive.kind == DriveKind::Unknown && *eligible == Eligible::FixedDrives {
            probed.unclear.push(drive.root);
            continue;
        }
        if !eligible.admits(&drive.root, drive.kind) {
            continue;
        }
        match mount(&drive.root, with_journal) {
            Mount::Mounted(found) => probed.mounted.push((drive.root, found)),
            Mount::Absent => {}
            Mount::Unknown(_) => probed.unclear.push(drive.root),
        }
    }
    Ok(probed)
}

/// What changed on a drive letter since the last poll.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Change {
    /// A volume is mounted on a letter that had none.
    Arrived(PathBuf),
    /// The volume on this letter is gone: it was missing twice in a row.
    Departed(PathBuf),
    /// Another volume is on this letter now.
    Replaced(PathBuf),
    /// The same volume, but it was missing from the last poll, or its change
    /// journal is not the one it had: whatever follows it must be checked,
    /// since changes may have gone unseen.
    Remounted(PathBuf),
}

/// The volume last seen on a letter.
#[derive(Clone, Debug)]
struct Seen {
    root: PathBuf,
    /// `None` for a volume taken to be there without a probe (the drives
    /// could not be listed at start): the first probe that finds it says
    /// who it is.
    identity: Option<VolumeIdentity>,
    /// Missing from the last poll, not yet counted as gone.
    missed: bool,
    /// The last poll positively found this volume here: its own identity
    /// read in full, not completed from what was known (`confirms`).
    confirmed: bool,
}

/// The mounted volumes as the polls have seen them, by letter.
#[derive(Debug, Default)]
pub(super) struct DriveMonitor {
    seen: BTreeMap<String, Seen>,
    /// The letters the last poll could not read, when it listed the drives:
    /// `None` when it could not, or no poll was made yet (`tells`).
    unclear: Option<BTreeSet<String>>,
}

impl DriveMonitor {
    /// Start from what is mounted now, which is what the scanner indexes.
    pub(super) fn new(mounted: Mounted) -> Self {
        let mut monitor = Self::default();
        for (root, found) in mounted {
            monitor.see(root, Some(found));
        }
        monitor
    }

    /// Start from volumes taken to be mounted at `roots` (drive roots)
    /// without a probe, when the drives could not be listed: the polls then
    /// find out whether they are, and which volumes they are.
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

    /// Take in one probe and say what changed, in letter order. A failed
    /// probe changes nothing, and neither does a letter it found unclear.
    pub(super) fn observe(&mut self, probe: Result<Probed>) -> Vec<Change> {
        let Ok(probed) = probe else {
            // Nothing is known of this poll: what an earlier one found
            // confirms nothing now (`confirms`), though it still counts
            // for telling a departure.
            for seen in self.seen.values_mut() {
                seen.confirmed = false;
            }
            self.unclear = None;
            return Vec::new();
        };
        let unclear: BTreeSet<String> = probed.unclear.iter().map(|root| identity(root)).collect();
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
                // A GUID that could not be read this time says nothing (issue
                // #39): who was seen there stays, unconfirmed, and so does a
                // miss before it, for a read in full to tell.
                Some((_, found))
                    if found.guid.is_none()
                        && seen
                            .identity
                            .as_ref()
                            .is_some_and(|known| known.guid.is_some()) =>
                {
                    seen.confirmed = false;
                }
                // Read in full, or with no GUID to read (a SUBST drive).
                Some((root, found)) => {
                    let change = match &seen.identity {
                        Some(known) if !same_volume(known, &found) => {
                            Some(Change::Replaced(root.clone()))
                        }
                        Some(known) if seen.missed || journal_changed(known, &found) => {
                            Some(Change::Remounted(root.clone()))
                        }
                        // Taken to be there without knowing who it was: what
                        // was indexed may have been another volume.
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
        changes.sort_by(|(left, _), (right, _)| left.cmp(right));
        changes.into_iter().map(|(_, change)| change).collect()
    }

    /// Whether the last poll found a volume on the letter of `root`.
    pub(super) fn mounted(&self, root: &Path) -> bool {
        compass_windows::volume_root(root)
            .ok()
            .and_then(|volume| self.seen.get(&identity(&volume)))
            .is_some_and(|seen| !seen.missed)
    }

    /// Whether the last poll missed the volume on the letter of `root`,
    /// which the next one says is gone or there.
    pub(super) fn missed(&self, root: &Path) -> bool {
        compass_windows::volume_root(root)
            .ok()
            .and_then(|volume| self.seen.get(&identity(&volume)))
            .is_some_and(|seen| seen.missed)
    }

    /// Whether the last poll positively found the volume it knows on the
    /// letter of `root`: there, and its identity read in full, not missed,
    /// unclear or with a GUID that could not be read.
    pub(super) fn confirms(&self, root: &Path) -> bool {
        compass_windows::volume_root(root)
            .ok()
            .and_then(|volume| self.seen.get(&identity(&volume)))
            .is_some_and(|seen| seen.confirmed && !seen.missed)
    }

    /// Whether the last poll positively says what is on the letter of
    /// `root`, whether or not the polls follow it: it listed the drives,
    /// and found there a volume read in full, its GUID included, or none at
    /// all. A letter it could not read, or missed only once, says nothing.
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

    /// Whether the volume on the letter of `root` is now another one than
    /// the polls saw there: two volumes swapped letters since. Unknown when
    /// the root cannot be read now, or the polls know no identity for it.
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
            // A GUID that cannot be read now is no evidence of another one.
            Mount::Mounted(now) => {
                (now.guid.is_some() || known.guid.is_none()) && !same_volume(known, &now)
            }
            Mount::Absent | Mount::Unknown(_) => false,
        }
    }

    /// Whether the letter of `root` positively still holds the volume the
    /// polls saw there: one is mounted now, and it is the same (when the
    /// polls know who it was). Gone, unreadable or another volume is not,
    /// and neither is one whose GUID cannot be read now: NTFS gives every
    /// root the same file ID, so only the GUID tells two volumes apart. A
    /// root on no drive letter (a network share) is not followed by the
    /// polls, and nothing says its volume changed: it holds.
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

    /// See `Attached::fingerprint`.
    fn fingerprint(&self, root: &Path) -> Option<Fingerprint> {
        let volume = volume_root(root).ok()?;
        Fingerprint::of(self.seen.get(&identity(&volume))?.identity.as_ref()?)
    }
}

/// What is indexed as drives come and go: which drives are followed, and
/// the units of roots listed in `config.json` that wait for their drive.
pub(super) struct Attached {
    /// The roots of `config.json`, or `None` for every fixed drive.
    listed: Option<Vec<PathBuf>>,
    eligible: Eligible,
    with_journal: bool,
    drives: DriveMonitor,
    /// Listed units whose drive is not connected.
    pub(super) missing: Vec<Unit>,
    /// Whether the drive letters could be listed at start: when they could
    /// not, no letter says what is on it (`found`).
    listed_at_start: bool,
}

/// What the last probe found on a drive letter, as far as telling a saved
/// volume from another goes (issue #39).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Found {
    /// A volume, read as `VolumeIdentity` says.
    Mounted(VolumeIdentity),
    /// Nothing usable is on the letter.
    Absent,
    /// No evidence either way: the letter could not be read, or the drives
    /// could not be listed.
    Unclear,
}

impl Attached {
    /// What to index to begin with: the units of `roots` whose drives are
    /// connected now (roots on no drive letter, a network share, always are),
    /// returned apart. `with_journal` has each probe ask for the volume's
    /// change journal too.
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
                // A letter that could not be read is tried, as before
                // drives were followed: no evidence says it is not there.
                let mut drives = DriveMonitor::new(probed.mounted);
                for root in probed.unclear {
                    drives.see(root, None);
                }
                drives
            }
            Err(error) => {
                log::warn(&format!("cannot list the drives: {error:#}"));
                // Every listed root is tried, as before drives were
                // followed, and the polls find out which drives are there.
                let volumes: Vec<PathBuf> = listed
                    .iter()
                    .flatten()
                    .filter_map(|root| volume_root(root).ok())
                    .collect();
                DriveMonitor::assumed(&volumes)
            }
        };
        let (units, missing) = match &listed {
            Some(roots) => units_of(roots).into_iter().partition(|unit| {
                volume_root(&unit.volume).is_err() || drives.mounted(&unit.volume)
            }),
            None => {
                let roots: Vec<PathBuf> =
                    drives.seen.values().map(|seen| seen.root.clone()).collect();
                (units_of(&roots), Vec::new())
            }
        };
        let attached = Self {
            listed,
            eligible,
            with_journal,
            drives,
            missing,
            listed_at_start,
        };
        (attached, units)
    }

    /// What is on the letter of `root` (a drive root): what the last probe
    /// found, for a letter the polls follow, or what reading it now finds,
    /// for one they do not (no root of `config.json` is on it any more).
    /// Nothing is known of any letter when the start could not list the
    /// drives, until a poll has.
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
                Mount::Unknown(_) => Found::Unclear,
            },
        }
    }

    /// Probe the drives and say what changed since the last probe.
    pub(super) fn poll(&mut self) -> Vec<Change> {
        let probed = probe(&self.eligible, self.with_journal);
        self.drives.observe(probed)
    }

    /// Take in `probed` in place of a probe of the drives, in tests.
    #[cfg(test)]
    pub(super) fn observe(&mut self, probed: Probed) -> Vec<Change> {
        self.drives.observe(Ok(probed))
    }

    /// Whether the last probe found the volume of `root` connected.
    pub(super) fn mounted(&self, root: &Path) -> bool {
        self.drives.mounted(root)
    }

    /// Whether the last probe missed the volume of `root`, not yet gone
    /// (see `DriveMonitor::missed`).
    pub(super) fn missed(&self, root: &Path) -> bool {
        self.drives.missed(root)
    }

    /// Whether the last probe positively found the volume of `root` (see
    /// `DriveMonitor::confirms`).
    pub(super) fn confirms(&self, root: &Path) -> bool {
        self.drives.confirms(root)
    }

    /// Whether the last poll positively says what is on `root`'s letter
    /// (see `DriveMonitor::tells`).
    pub(super) fn tells(&self, root: &Path) -> bool {
        self.drives.tells(root)
    }

    /// Whether another volume than the polls saw is on `root`'s letter now
    /// (see `DriveMonitor::replaced`).
    pub(super) fn replaced(&self, root: &Path) -> bool {
        self.drives.replaced(root)
    }

    /// Whether `root`'s letter positively still holds the volume the polls
    /// saw there (see `DriveMonitor::holds`).
    pub(super) fn holds(&self, root: &Path) -> bool {
        self.drives.holds(root)
    }

    /// The fingerprint of the volume the polls saw on `root`'s letter, if
    /// they know one with a GUID. Only what `holds` has just confirmed may
    /// be saved as the identity of what was read there.
    pub(super) fn fingerprint(&self, root: &Path) -> Option<Fingerprint> {
        self.drives.fingerprint(root)
    }

    /// The conditions of the listed roots that wait for their drive.
    pub(super) fn missing_conditions(&self) -> Vec<Condition> {
        self.missing.iter().flat_map(missing_conditions).collect()
    }

    /// `unit` left with its drive. A listed one waits for it to come back,
    /// with a condition per root, which this returns; any other is
    /// forgotten.
    pub(super) fn leave(&mut self, unit: &Unit) -> Vec<Condition> {
        if self.listed.is_none() {
            return Vec::new();
        }
        self.missing.retain(|waiting| waiting.key != unit.key);
        self.missing.push(unit.clone());
        missing_conditions(unit)
    }

    /// The unit to index now that a volume is mounted at `volume` (a drive
    /// root): the listed roots on it, or the whole drive. `None` when
    /// nothing listed is on it.
    pub(super) fn join(&mut self, volume: &Path) -> Option<Unit> {
        let key = identity(volume);
        if self.listed.is_none() {
            return units_of(&[volume.to_path_buf()]).into_iter().next();
        }
        let at = self.missing.iter().position(|unit| unit.key == key)?;
        Some(self.missing.remove(at))
    }
}

/// The conditions saying that `unit`'s roots wait for its drive.
fn missing_conditions(unit: &Unit) -> Vec<Condition> {
    unit.roots
        .iter()
        .map(|root| {
            Condition::warning(
                code::SCAN_DRIVE_MISSING,
                format!(
                    "{} is not indexed: its drive {} is not connected",
                    root.display(),
                    unit.volume.display()
                ),
            )
            .with_path(root.display().to_string())
        })
        .collect()
}

/// Who a volume is, as saved with what was indexed on it (issue #39): its
/// volume GUID, which the Mount Manager keeps for the same partition, and
/// its serial, which every format writes anew. Neither alone is enough: a
/// reformat may keep the GUID, and two volumes may share a serial. The
/// journal ID is not part of it: a journal can be deleted and created again
/// on the same volume, and it only says whether a replay can carry on.
/// Volumes without a GUID (a SUBST drive) have none.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Fingerprint {
    pub(super) guid: String,
    pub(super) serial: u32,
}

/// GUIDs compare without case, however one was saved.
impl PartialEq for Fingerprint {
    fn eq(&self, other: &Self) -> bool {
        self.serial == other.serial && self.guid.eq_ignore_ascii_case(&other.guid)
    }
}

impl Eq for Fingerprint {}

/// What comparing a saved `Fingerprint` with a volume read now says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    /// The same volume.
    Same,
    /// Positively another volume: its serial differs, or its GUID, read
    /// now, differs.
    Other,
    /// Nothing either way: the GUID could not be read now.
    Unknown,
}

impl Fingerprint {
    /// The identity of `found`, or `None` when it has no GUID read. The
    /// GUID is kept in lower case, so fingerprints compare as they are.
    pub(super) fn of(found: &VolumeIdentity) -> Option<Self> {
        Some(Self {
            guid: found.guid.as_ref()?.to_ascii_lowercase(),
            serial: found.serial,
        })
    }

    /// Whether `now` is this volume: only both values read now say so, or
    /// say it is another (user decision, 2026-11-28).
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

/// Whether two identities are of one volume: the same `Fingerprint` (or, for
/// volumes without a GUID, none on either and the same serial) and the
/// same root directory. A GUID that cannot be read now is no match here,
/// and no evidence of another volume either: the monitor keeps the identity
/// it knew (`observe`), and `replaced` says nothing.
fn same_volume(before: &VolumeIdentity, now: &VolumeIdentity) -> bool {
    let volume = match Fingerprint::of(before) {
        Some(known) => known.verdict(now) == Verdict::Same,
        None => now.guid.is_none() && now.serial == before.serial,
    };
    volume && before.root_id == now.root_id
}

/// Whether the volume's change journal is known to be another one, or to
/// have come or gone. A query that failed is no evidence.
fn journal_changed(before: &VolumeIdentity, now: &VolumeIdentity) -> bool {
    let known = |state: &JournalState| !matches!(state, JournalState::Unknown(_));
    known(&before.journal) && known(&now.journal) && before.journal != now.journal
}

#[cfg(test)]
mod tests;
