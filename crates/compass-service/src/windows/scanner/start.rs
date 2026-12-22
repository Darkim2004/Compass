use super::{now_unix, scope_note, Plan, Scanner, Staged, UNVERIFIED_PATIENCE};
use crate::log;
use crate::windows::drives::{Attached, Fingerprint, Found, Verdict};
use crate::windows::journal::VolumeJournal;
use crate::windows::parked;
use crate::windows::persistence::{Persistence, Saved, UnitNote};
use crate::windows::scope::{path_is_under, OwnedScope};
use crate::windows::state::{write_index, IndexCell};
use crate::windows::units::{unit_of, Unit};
use crate::windows::watch::watch_targets;
use compass_core::{Checkpoint, Condition};
use compass_windows::{
    query_usn_journal, volume_identity, volume_root, JournalState, UsnCursor, UsnJournal,
    VolumeIdentity,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct StartPlan {
    pub(super) resuming: BTreeSet<String>,
    pub(super) fingerprints: BTreeMap<String, Fingerprint>,
    pub(super) unverified: BTreeSet<String>,
    pub(super) changed: BTreeSet<String>,
    pub(super) unparked: BTreeMap<String, PathBuf>,
}

pub(super) struct StartProbe<'a> {
    pub(super) found: Box<dyn Fn(&Path) -> Found + 'a>,
    pub(super) journal: JournalProbe<'a>,
}

type JournalProbe<'a> = Box<dyn Fn(&Path) -> Option<UsnJournal> + 'a>;

impl StartProbe<'_> {
    pub(super) fn of(attached: &Attached) -> StartProbe<'_> {
        StartProbe {
            found: Box::new(|root| attached.found(root)),
            journal: Box::new(|root| query_usn_journal(root).ok()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Standing {
    Here,
    Replaced,
    Gone,
    Unknown,
}

pub(super) fn standing(
    note: &UnitNote,
    checkpoint: Option<&Checkpoint>,
    found: &Found,
) -> Standing {
    let now = match found {
        Found::Mounted(now) => now,
        Found::Absent => return Standing::Gone,
        Found::Unclear => return Standing::Unknown,
    };
    match &note.volume {
        Some(saved) => match saved.verdict(now) {
            Verdict::Same => Standing::Here,
            Verdict::Other => Standing::Replaced,
            Verdict::Unknown => Standing::Unknown,
        },
        None => match (checkpoint, &now.journal) {
            (_, JournalState::Unknown(_)) => Standing::Unknown,
            (Some(saved), JournalState::Active(journal))
                if *journal == saved.journal_id && now.root_id == saved.root_id =>
            {
                Standing::Here
            }
            _ => Standing::Replaced,
        },
    }
}

pub(super) fn plan_start(
    persistence: &mut Persistence,
    units: &[Unit],
    exclusions: &[PathBuf],
    ntfs_enabled: bool,
    probe: &StartProbe<'_>,
    stop: &AtomicBool,
) -> Option<StartPlan> {
    let stopping = || stop.load(Ordering::SeqCst);
    let now = now_unix();
    let mut plan = StartPlan::default();
    if ntfs_enabled {
        persistence.prune_parked(now);
    }
    let mut here = BTreeSet::new();
    if let Some(saved) = persistence.saved() {
        for (key, note) in &saved.units {
            if stopping() {
                return None;
            }
            if !parked::is_drive_key(key) {
                here.insert(key.clone());
                continue;
            }
            let volume = parked::volume_of(key);
            let checkpoint = saved.checkpoints.iter().find(|saved| saved.volume == *key);
            let standing = standing(note, checkpoint, &(probe.found)(&volume));
            if standing == Standing::Here {
                here.insert(key.clone());
                continue;
            }
            let parks = ntfs_enabled && note.resumable && checkpoint.is_some();
            let roots = std::slice::from_ref(&volume);
            let parked = parks
                && match standing {
                    Standing::Unknown => {
                        persistence.park_unit_keeping(key, roots, note, now, units)
                    }
                    _ => persistence.park_unit(key, roots, note, now),
                };
            if parks && standing == Standing::Unknown && units.iter().any(|unit| unit.key == *key) {
                plan.unverified.insert(key.clone());
            }
            if parked {
                log::info(&format!(
                    "{}: {}; what was saved of it is kept to resume from",
                    volume.display(),
                    match standing {
                        Standing::Replaced => "another volume is on its letter",
                        Standing::Gone => "it is not here",
                        _ => "who is on its letter cannot be told now",
                    }
                ));
            } else if standing == Standing::Replaced {
                persistence.forget_unit(key, std::slice::from_ref(&volume));
                log::info(&format!(
                    "another volume is on {}; what was saved of the one before is dropped",
                    volume.display()
                ));
            }
        }
    }
    for unit in units {
        if stopping() {
            return None;
        }
        if !ntfs_enabled
            || !unit.is_drive()
            || here.contains(&unit.key)
            || plan.unverified.contains(&unit.key)
        {
            continue;
        }
        let Found::Mounted(found) = (probe.found)(&unit.volume) else {
            continue;
        };
        let (Some(journal), Ok(volume)) =
            ((probe.journal)(&unit.volume), volume_root(&unit.volume))
        else {
            continue;
        };
        let fingerprint = Fingerprint::of(&found);
        let Some(parked) =
            persistence.find_parked(&unit.key, journal.journal_id, fingerprint.as_ref(), now)
        else {
            continue;
        };
        let scope = scope_note(unit, units, exclusions, true);
        if let Some(why) = parked_refusal(unit, &parked, &journal, &found, &scope) {
            log::info(&format!(
                "{} is back, but not resumed from where it was parked: {why}",
                unit.volume.display()
            ));
            continue;
        }
        let note = parked_note_on(&parked, unit);
        match persistence.unpark(&parked, std::slice::from_ref(&volume), &unit.key, &note) {
            Ok(()) => {
                log::info(&format!(
                    "{} is back{}; what was parked of it is resumed from",
                    unit.volume.display(),
                    moved_from(&parked, unit)
                ));
                here.insert(unit.key.clone());
                plan.unparked.insert(unit.key.clone(), parked.path.clone());
            }
            Err(error) => log::info(&format!(
                "{} is back, but what was parked of it cannot be read back: {error:#}",
                unit.volume.display()
            )),
        }
    }
    if ntfs_enabled {
        persistence.prune_parked(now);
    }
    let saved = persistence.saved();
    for unit in units {
        if stopping() {
            return None;
        }
        let found = (probe.found)(&unit.volume);
        let resumable = match &saved {
            _ if !ntfs_enabled => Err("the foreground host does not resume"),
            _ if !unit.is_drive() => Err("it is not followed through a change journal"),
            None => Err("nothing was saved that a start can carry on from"),
            _ if !here.contains(&unit.key) => {
                Err("its volume could not be told to be the one saved")
            }
            Some(saved) => {
                let scope = scope_note(unit, units, exclusions, true);
                start_resumable(saved, unit, &scope, probe)
            }
        };
        match resumable {
            Ok(()) => {
                plan.resuming.insert(unit.key.clone());
                let fingerprint = saved
                    .as_ref()
                    .and_then(|saved| saved.units.get(&unit.key)?.volume.clone())
                    .or_else(|| match &found {
                        Found::Mounted(now) => Fingerprint::of(now),
                        _ => None,
                    });
                if let Some(fingerprint) = fingerprint {
                    plan.fingerprints.insert(unit.key.clone(), fingerprint);
                }
            }
            Err(why) if !plan.unverified.contains(&unit.key) => log::info(&format!(
                "not resuming {} from the saved index: {why}; it is scanned, and nothing saved of it is served meanwhile",
                unit.volume.display()
            )),
            Err(_) => {}
        }
    }
    Some(plan)
}

fn start_resumable(
    saved: &Saved,
    unit: &Unit,
    scope: &str,
    probe: &StartProbe<'_>,
) -> std::result::Result<(), &'static str> {
    let note = saved
        .units
        .get(&unit.key)
        .ok_or("it was not indexed before")?;
    if note.scope != scope {
        return Err("its roots, its exclusions or the version changed");
    }
    if !note.resumable {
        return Err("it was not left complete, or is not followed through a change journal");
    }
    let checkpoint = saved
        .checkpoints
        .iter()
        .find(|saved| saved.volume == unit.key)
        .ok_or("it has no saved journal position")?;
    let journal = (probe.journal)(&unit.volume).ok_or("its change journal cannot be read")?;
    let cursor = UsnCursor {
        journal_id: checkpoint.journal_id,
        next_usn: checkpoint.next_usn,
    };
    if !journal.continues(&cursor) {
        return Err(
            "its change journal was replaced, or no longer holds every change since the save",
        );
    }
    Ok(())
}

pub(super) fn still_its_volume(unit: &Unit, fingerprint: Option<&Fingerprint>) -> bool {
    fingerprint.is_none_or(|fingerprint| {
        volume_identity(&unit.volume, false)
            .is_ok_and(|now| fingerprint.verdict(&now) == Verdict::Same)
    })
}

fn moved_from(parked: &parked::Parked, unit: &Unit) -> String {
    if parked.checkpoint.volume == unit.key {
        String::new()
    } else {
        format!(
            ", moved from {}",
            parked::volume_of(&parked.checkpoint.volume).display()
        )
    }
}

pub(super) fn parked_note_on(parked: &parked::Parked, unit: &Unit) -> UnitNote {
    UnitNote {
        scope: parked::scope_on(&parked.note.scope, &parked.checkpoint.volume, &unit.key),
        ..parked.note.clone()
    }
}

pub(super) fn saved_volume_is(
    fingerprint: Option<&Fingerprint>,
    root_id: u64,
    now: &VolumeIdentity,
) -> Verdict {
    match fingerprint {
        Some(saved) => saved.verdict(now),
        None if now.root_id == root_id => Verdict::Same,
        None => Verdict::Other,
    }
}

pub(super) fn parked_refusal(
    unit: &Unit,
    parked: &parked::Parked,
    journal: &UsnJournal,
    now: &VolumeIdentity,
    scope: &str,
) -> Option<&'static str> {
    let cursor = UsnCursor {
        journal_id: parked.checkpoint.journal_id,
        next_usn: parked.checkpoint.next_usn,
    };
    if parked_note_on(parked, unit).scope != scope {
        Some(if parked.checkpoint.volume == unit.key {
            "its roots, its exclusions or the version changed"
        } else {
            "what is configured on its new letter is not what was on its old one"
        })
    } else if !parked.note.resumable {
        Some("it was not left complete")
    } else if !journal.continues(&cursor) {
        Some("its change journal no longer holds every change since it was parked")
    } else {
        match saved_volume_is(parked.note.volume.as_ref(), parked.checkpoint.root_id, now) {
            Verdict::Same => None,
            Verdict::Other => Some("it is not the volume that was parked"),
            Verdict::Unknown => Some("its volume GUID cannot be read now"),
        }
    }
}

pub(super) fn resume_unit(
    persistence: &mut Persistence,
    saved: &Saved,
    index: &IndexCell,
    unit: &Unit,
    note: &str,
    coverage: &OwnedScope,
) -> std::result::Result<VolumeJournal, Option<&'static str>> {
    let saved_note = saved
        .units
        .get(&unit.key)
        .ok_or(Some("it was not indexed before"))?;
    if saved_note.scope != note {
        return Err(Some("its roots, its exclusions or the version changed"));
    }
    if !saved_note.resumable {
        return Err(Some(
            "it was not left complete, or is not followed through a change journal",
        ));
    }
    let volume = volume_root(&unit.volume).map_err(|_| Some("it is not a local volume"))?;
    let checkpoint = saved
        .checkpoints
        .iter()
        .find(|saved| saved.volume == unit.key)
        .ok_or(Some("it has no saved journal position"))?;
    let cursor = UsnCursor {
        journal_id: checkpoint.journal_id,
        next_usn: checkpoint.next_usn,
    };
    let journal =
        query_usn_journal(&volume).map_err(|_| Some("its change journal cannot be read"))?;
    if !journal.continues(&cursor) {
        return Err(Some(
            "its change journal was replaced, or no longer holds every change since the save",
        ));
    }
    let now = volume_identity(&volume, false).map_err(|_| Some("its root cannot be read"))?;
    if saved_volume_is(saved_note.volume.as_ref(), checkpoint.root_id, &now) != Verdict::Same {
        return Err(Some("it is not the volume that was indexed"));
    }
    let tree = persistence
        .load_tree(checkpoint, Arc::clone(index), volume.clone(), || {
            !coverage.scope().cancelled()
        })
        .map_err(|_| Some("its saved file names cannot be read"))?
        .ok_or(None)?;
    Ok(VolumeJournal::resumed(volume, checkpoint, tree))
}

impl Scanner {
    pub(super) fn resume(&mut self, plan: StartPlan) -> (Vec<VolumeJournal>, Option<Plan>) {
        let until = Instant::now() + UNVERIFIED_PATIENCE;
        self.unverified = plan
            .unverified
            .iter()
            .map(|key| (key.clone(), until))
            .collect();
        if !self.unverified.is_empty() {
            self.next_drive_poll = Instant::now();
            if let Ok(mut state) = self.shared.write() {
                for key in self.unverified.keys() {
                    state.await_probe(key);
                }
            }
        }
        let (indexed, undecided): (BTreeSet<String>, BTreeSet<String>) = self
            .persistence
            .kept()
            .cloned()
            .partition(|key| self.units.iter().any(|unit| unit.key == *key));
        self.unloaded = indexed;
        self.undecided = undecided;
        if !self.undecided.is_empty() {
            self.next_drive_poll = Instant::now();
        }
        for key in &plan.changed {
            self.hold_changed(key, plan.fingerprints.get(key));
        }
        if !self.ntfs_enabled {
            return (Vec::new(), Some(Plan::All));
        }
        let started = Instant::now();
        let Ok(index) = self.shared.read().map(|state| state.index_cell()) else {
            return (Vec::new(), Some(Plan::All));
        };
        let Some(saved) = self.persistence.saved() else {
            return (Vec::new(), Some(Plan::All));
        };
        let mut journals = Vec::new();
        let mut rest = BTreeSet::new();
        let mut failed = Vec::new();
        let mut changed = Vec::new();
        for unit in &self.units {
            if !plan.resuming.contains(&unit.key) {
                if !self.unverified.contains_key(&unit.key) && !self.held.contains(&unit.key) {
                    rest.insert(unit.key.clone());
                }
                continue;
            }
            let note = scope_note(unit, &self.units, &self.coverage.exclusions, true);
            match resume_unit(
                &mut self.persistence,
                &saved,
                &index,
                unit,
                &note,
                &self.coverage,
            ) {
                Ok(journal) => journals.push(journal),
                Err(Some(_)) if !still_its_volume(unit, plan.fingerprints.get(&unit.key)) => {
                    log::info(&format!(
                        "{} changed while it was resumed; nothing saved of it is served",
                        unit.volume.display()
                    ));
                    changed.push(unit.key.clone());
                    failed.push(unit.clone());
                }
                Err(Some(reason)) => {
                    log::info(&format!(
                        "not resuming {} from the saved index: {reason}",
                        unit.volume.display()
                    ));
                    rest.insert(unit.key.clone());
                    failed.push(unit.clone());
                }
                Err(None) => return (Vec::new(), None),
            }
        }
        if !failed.is_empty() {
            let mut index = write_index(&index);
            let under_failed = |key: &str| {
                failed.iter().any(|unit| {
                    unit.roots
                        .iter()
                        .any(|root| path_is_under(Path::new(key), root))
                })
            };
            journals.retain(|journal| {
                let key = VolumeJournal::volume_key(journal.volume());
                if !under_failed(&key) {
                    return true;
                }
                index.forget_volume(journal.volume_id());
                rest.insert(key);
                false
            });
            for unit in &failed {
                for root in &unit.roots {
                    index.delete_subtree(&root.to_string_lossy());
                    index.reveal(&root.to_string_lossy());
                }
            }
        }
        for key in &changed {
            if let Some(unit) = self.units.iter().find(|unit| unit.key == *key) {
                self.persistence.keep(unit, &self.units);
            }
            self.hold_changed(key, plan.fingerprints.get(key));
        }
        let departed: Vec<&String> = saved
            .units
            .keys()
            .filter(|key| {
                !self.units.iter().any(|unit| unit.key == **key) && !self.undecided.contains(*key)
            })
            .collect();
        for key in &departed {
            log::info(&format!(
                "{key} is not indexed any more; its saved entries are dropped"
            ));
        }
        if journals.is_empty() {
            return (journals, Some(Plan::All));
        }
        let resumed: Vec<String> = journals
            .iter()
            .map(|journal| VolumeJournal::volume_key(journal.volume()))
            .collect();
        let recovery: Vec<Condition> = saved
            .recovery
            .into_iter()
            .filter(|condition| {
                condition.path.as_deref().is_some_and(|path| {
                    unit_of(&self.units, Path::new(path))
                        .is_some_and(|unit| resumed.contains(&unit.key))
                })
            })
            .collect();
        log::info(&format!(
            "resumed {} of {} volumes from the saved index in {:.1?}; replaying the changes since",
            journals.len(),
            self.units.len(),
            started.elapsed()
        ));
        let targets = watch_targets(&self.units, &journals, self.ntfs_enabled);
        self.watches.sync(&targets, &self.shared);
        if let Ok(mut state) = self.shared.write() {
            state.resume(saved.full_scan_unix, recovery, &resumed);
            for key in &resumed {
                state.set_fingerprint(key, plan.fingerprints.get(key).cloned());
                let note = saved.units.get(key);
                state.set_scanned(key, note.and_then(|note| note.scanned_unix));
            }
        }
        for key in &resumed {
            let root_id = saved
                .checkpoints
                .iter()
                .find(|checkpoint| checkpoint.volume == *key)
                .map_or(0, |checkpoint| checkpoint.root_id);
            self.staged.insert(
                key.clone(),
                Staged {
                    fingerprint: plan.fingerprints.get(key).cloned(),
                    saved_root_id: root_id,
                    parked: plan.unparked.get(key).cloned(),
                },
            );
        }
        let scan = (!rest.is_empty() || !departed.is_empty()).then_some(Plan::Units(rest));
        (journals, scan)
    }

    fn hold_changed(&mut self, key: &str, fingerprint: Option<&Fingerprint>) {
        if !self.units.iter().any(|unit| unit.key == key) {
            return;
        }
        self.unloaded.insert(key.to_owned());
        self.held.insert(key.to_owned());
        if let Ok(mut state) = self.shared.write() {
            state.await_probe(key);
            state.set_fingerprint(key, fingerprint.cloned());
        }
        self.next_drive_poll = Instant::now();
    }
}
