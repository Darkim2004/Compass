//! Which volumes are mounted, followed from one poll to the next (issue
//! #94), so that a drive connected or removed while the service runs is
//! indexed or left out without a restart.
//!
//! The scanner polls the eligible drive letters every few seconds and hands
//! what it found to a `DriveMonitor`, which says what changed. A volume is
//! told apart by its identity (`VolumeIdentity`: its volume GUID and root
//! file ID), not only by its letter, since two volumes can swap letters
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
    logical_drives, volume_identity, volume_root, DriveKind, JournalState, VolumeIdentity,
};
use std::collections::BTreeMap;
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

/// What one probe found: each eligible letter whose root could be opened,
/// with the identity of the volume on it.
pub(super) type Mounted = Vec<(PathBuf, VolumeIdentity)>;

/// Probe the eligible letters. A letter whose root cannot be opened (no
/// medium, a locked volume) is not mounted as far as indexing goes. An
/// error when the letters themselves cannot be listed. `with_journal` also
/// asks each volume for its change journal, which needs administrator
/// rights.
pub(super) fn probe(eligible: &Eligible, with_journal: bool) -> Result<Mounted> {
    Ok(logical_drives()?
        .into_iter()
        .filter(|drive| eligible.admits(&drive.root, drive.kind))
        .filter_map(|drive| {
            let found = volume_identity(&drive.root, with_journal).ok()?;
            Some((drive.root, found))
        })
        .collect())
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
    identity: VolumeIdentity,
    /// Missing from the last poll, not yet counted as gone.
    missed: bool,
}

/// The mounted volumes as the polls have seen them, by letter.
#[derive(Debug, Default)]
pub(super) struct DriveMonitor {
    seen: BTreeMap<String, Seen>,
}

impl DriveMonitor {
    /// Start from what is mounted now, which is what the scanner indexes.
    pub(super) fn new(mounted: Mounted) -> Self {
        let mut monitor = Self::default();
        for (root, found) in mounted {
            monitor.seen.insert(
                identity(&root),
                Seen {
                    root,
                    identity: found,
                    missed: false,
                },
            );
        }
        monitor
    }

    /// Take in one probe and say what changed, in letter order. A failed
    /// probe changes nothing.
    pub(super) fn observe(&mut self, probe: Result<Mounted>) -> Vec<Change> {
        let Ok(mounted) = probe else {
            return Vec::new();
        };
        let mut now: BTreeMap<String, (PathBuf, VolumeIdentity)> = mounted
            .into_iter()
            .map(|(root, found)| (identity(&root), (root, found)))
            .collect();
        let mut changes = Vec::new();
        let mut gone = Vec::new();
        for (key, seen) in self.seen.iter_mut() {
            match now.remove(key) {
                None if seen.missed => {
                    changes.push((key.clone(), Change::Departed(seen.root.clone())));
                    gone.push(key.clone());
                }
                None => seen.missed = true,
                Some((root, found)) => {
                    let change = if !same_volume(&seen.identity, &found) {
                        Some(Change::Replaced(root.clone()))
                    } else if seen.missed || journal_changed(&seen.identity, &found) {
                        Some(Change::Remounted(root.clone()))
                    } else {
                        None
                    };
                    if let Some(change) = change {
                        changes.push((key.clone(), change));
                    }
                    *seen = Seen {
                        root,
                        identity: found,
                        missed: false,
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
                    identity: found,
                    missed: false,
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
        let failed = probed.is_err();
        if let Err(error) = &probed {
            log::warn(&format!("cannot list the drives: {error:#}"));
        }
        let drives = DriveMonitor::new(probed.unwrap_or_default());
        let (units, missing) = match &listed {
            // The drives could not be listed: every listed root is tried, as
            // before drives were followed.
            Some(roots) => units_of(roots).into_iter().partition(|unit| {
                failed || volume_root(&unit.volume).is_err() || drives.mounted(&unit.volume)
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
        };
        (attached, units)
    }

    /// Probe the drives and say what changed since the last probe.
    pub(super) fn poll(&mut self) -> Vec<Change> {
        let probed = probe(&self.eligible, self.with_journal);
        self.drives.observe(probed)
    }

    /// Whether the last probe found the volume of `root` connected.
    pub(super) fn mounted(&self, root: &Path) -> bool {
        self.drives.mounted(root)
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

/// Whether two identities are of one volume: the same volume GUID, when
/// both have one, and the same root directory. (NTFS gives every root the
/// same file ID, so the GUID is what tells two NTFS volumes apart.)
fn same_volume(before: &VolumeIdentity, now: &VolumeIdentity) -> bool {
    let guid = match (&before.guid, &now.guid) {
        (Some(before), Some(now)) => before.eq_ignore_ascii_case(now),
        (None, None) => true,
        _ => false,
    };
    guid && before.root_id == now.root_id
}

/// Whether the volume's change journal is known to be another one, or to
/// have come or gone. A query that failed is no evidence.
fn journal_changed(before: &VolumeIdentity, now: &VolumeIdentity) -> bool {
    let known = |state: &JournalState| !matches!(state, JournalState::Unknown(_));
    known(&before.journal) && known(&now.journal) && before.journal != now.journal
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;

    fn volume(guid: &str, journal: JournalState) -> VolumeIdentity {
        VolumeIdentity {
            guid: Some(format!("\\\\?\\Volume{{{guid}}}\\")),
            root_id: 0x0005_0000_0000_0005,
            journal,
        }
    }

    fn mounted(volumes: &[(&str, &VolumeIdentity)]) -> Result<Mounted> {
        Ok(volumes
            .iter()
            .map(|(root, found)| (PathBuf::from(root), (*found).clone()))
            .collect())
    }

    #[test]
    fn a_volume_counts_as_gone_only_when_missing_twice_and_a_failed_probe_says_nothing() {
        let c = volume("c", JournalState::Active(1));
        let e = volume("e", JournalState::Active(2));
        let mut monitor = DriveMonitor::new(mounted(&[("C:\\", &c), ("E:\\", &e)]).unwrap());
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
        let mut monitor = DriveMonitor::new(mounted(&[("E:\\", &e)]).unwrap());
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
        let mut monitor = DriveMonitor::new(mounted(&[("D:\\", &d), ("E:\\", &e)]).unwrap());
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
        let mut monitor =
            DriveMonitor::new(mounted(&[("E:\\", &volume("e", JournalState::Absent))]).unwrap());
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
}
