use super::delta::Delta;
use super::drives::Fingerprint;
use super::journal::VolumeJournal;
use super::parked::{self, Parked};
use super::scope::path_is_under;
use super::state::{IndexCell, SharedState, State, CORRUPT_ISSUE, PERSIST_ISSUE};
use super::units::{leaves_whole, unit_of, Unit};
use super::volume::VolumeTree;
use crate::log;
use anyhow::{anyhow, bail, Context, Result};
use compass_core::condition::code;
use compass_core::{
    not_as_kept, store_fault, Checkpoint, Condition, Entry, Kept, LeftOut, NameVisitor, Recovery,
    SearchIndex, Store, VolumeChange, VolumeImage,
};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const PERSIST_RETRY_FIRST: Duration = Duration::from_secs(15);
const PERSIST_RETRY_MAX: Duration = Duration::from_secs(5 * 60);
const PERSIST_ESCALATION: Duration = Duration::from_secs(10 * 60);

const UNITS: &str = "units";
const FULL_SCAN: &str = "full_scan_unix";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct UnitNote {
    pub(super) scope: String,
    pub(super) resumable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) volume: Option<Fingerprint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) scanned_unix: Option<i64>,
}

pub(super) type UnitNotes = BTreeMap<String, UnitNote>;

pub(super) struct Notes<'a> {
    pub(super) units: &'a UnitNotes,
    pub(super) full_scan_unix: Option<i64>,
    pub(super) recovery: &'a [Condition],
}

pub(super) struct Saved {
    pub(super) units: UnitNotes,
    pub(super) full_scan_unix: Option<i64>,
    pub(super) checkpoints: Vec<Checkpoint>,
    pub(super) recovery: Vec<Condition>,
}

pub(super) struct Persistence {
    path: Option<PathBuf>,
    store: Option<Store>,
    failing: Option<Failing>,
    corrupt: Option<String>,
    units: Option<UnitNotes>,
    kept: BTreeMap<String, KeptUnit>,
}

#[derive(Default)]
struct KeptPlan<'a> {
    in_sync: Vec<&'a Unit>,
    left_out: Vec<&'a Unit>,
    absent: Vec<String>,
    checkpoints: Vec<Checkpoint>,
}

#[derive(Clone, Debug)]
struct KeptUnit {
    roots: Vec<PathBuf>,
    inside: Vec<PathBuf>,
}

struct Failing {
    since: Instant,
    attempts: u32,
    retry_at: Instant,
    message: String,
}

impl Persistence {
    #[cfg(test)]
    pub(super) fn new(store: Store) -> Self {
        Self {
            path: None,
            store: Some(store),
            failing: None,
            corrupt: None,
            units: None,
            kept: BTreeMap::new(),
        }
    }

    pub(super) fn at(path: PathBuf) -> Self {
        Self {
            path: Some(path),
            store: None,
            failing: None,
            corrupt: None,
            units: None,
            kept: BTreeMap::new(),
        }
    }

    #[cfg(test)]
    pub(super) fn save_for_test(
        &mut self,
        entries: Vec<Entry>,
        checkpoints: &[Checkpoint],
        units: &UnitNotes,
    ) {
        let names = |_: &mut NameVisitor<'_>| {};
        let images: Vec<VolumeImage<'_>> = checkpoints
            .iter()
            .map(|checkpoint| VolumeImage {
                checkpoint: checkpoint.clone(),
                names: &names,
            })
            .collect();
        self.store()
            .unwrap()
            .save_index(
                &SearchIndex::new(entries),
                &images,
                &[(UNITS, &encode_units(units))],
            )
            .unwrap();
        self.units = Some(units.clone());
    }

    pub(super) fn saved_note(&self, key: &str) -> Option<&UnitNote> {
        self.units.as_ref()?.get(key)
    }

    pub(super) fn dirty(&self) -> bool {
        self.failing.is_some()
    }

    fn fail(&mut self, message: String) {
        let now = Instant::now();
        let (since, attempts) = match &self.failing {
            Some(failing) => (failing.since, failing.attempts.saturating_add(1)),
            None => (now, 1),
        };
        self.failing = Some(Failing {
            since,
            attempts,
            retry_at: now + retry_delay(attempts),
            message,
        });
    }

    pub(super) fn report(&self, state: &mut State) {
        let write = self.failing.as_ref().map(|failing| {
            if failing.since.elapsed() >= PERSIST_ESCALATION {
                Condition::error(
                    code::STORE_WRITE_FAILED,
                    format!(
                        "{}; nothing has been saved for {} minutes or more",
                        failing.message,
                        PERSIST_ESCALATION.as_secs() / 60
                    ),
                )
            } else {
                Condition::warning(code::STORE_WRITE_FAILED, failing.message.clone())
            }
        });
        state.set_issue(PERSIST_ISSUE, write);
        state.set_issue(CORRUPT_ISSUE, self.corrupt.clone().map(corrupt_condition));
    }

    pub(super) fn load_into(
        &mut self,
        shared: &SharedState,
        indexed: &[Unit],
        resuming: &mut BTreeSet<String>,
        still: impl Fn(&Unit) -> bool,
        mut keep_going: impl FnMut() -> bool,
    ) -> bool {
        let started = Instant::now();
        let roots: Vec<String> = indexed
            .iter()
            .filter(|unit| resuming.contains(&unit.key))
            .flat_map(|unit| &unit.roots)
            .map(|root| root.to_string_lossy().into_owned())
            .collect();
        let resumed = |entry: &Entry| {
            unit_of(indexed, Path::new(&entry.path))
                .is_some_and(|unit| resuming.contains(&unit.key))
        };
        let mut index = if roots.is_empty() {
            SearchIndex::default()
        } else {
            match self.load(&roots, resumed, &mut keep_going) {
                Ok(Some(index)) => index,
                Ok(None) => return false,
                Err(error) => {
                    self.fail(format!("cannot load the cached index: {error:#}"));
                    SearchIndex::default()
                }
            }
        };
        let changed: Vec<&Unit> = indexed
            .iter()
            .filter(|unit| resuming.contains(&unit.key) && !still(unit))
            .collect();
        for unit in changed {
            log::info(&format!(
                "{} changed while the cache was read; nothing saved of it is served",
                unit.volume.display()
            ));
            self.keep(unit, indexed);
            for root in &unit.roots {
                index.delete_subtree(&root.to_string_lossy());
            }
            resuming.retain(|key| {
                !unit
                    .roots
                    .iter()
                    .any(|root| crate::windows::scope::path_is_under(Path::new(key), root))
            });
            resuming.remove(&unit.key);
        }
        for unit in indexed.iter().filter(|unit| resuming.contains(&unit.key)) {
            for root in &unit.roots {
                index.hide(&root.to_string_lossy());
            }
        }
        log::info(&format!(
            "loaded {} cached entries of {} volumes resumed in {:.1?}",
            index.len(),
            resuming.len(),
            started.elapsed()
        ));
        let departed: Vec<String> = self
            .saved()
            .map(|saved| saved.units)
            .iter()
            .flat_map(|units| units.keys())
            .filter(|key| leaves_whole(key, indexed) && !self.kept.contains_key(*key))
            .cloned()
            .collect();
        for key in &departed {
            log::info(&format!(
                "{key} is not indexed any more; its saved entries are left out"
            ));
        }
        if !keep_going() {
            return false;
        }
        if let Ok(mut state) = shared.write() {
            state.publish_cached(index);
            self.report(&mut state);
        }
        if !departed.is_empty() {
            let forgetting = Instant::now();
            for key in &departed {
                if !keep_going() {
                    return false;
                }
                self.forget_unit(key, &[PathBuf::from(key)]);
            }
            log::info(&format!(
                "removed {} units not indexed any more from the store in {:.1?}",
                departed.len(),
                forgetting.elapsed()
            ));
        }
        true
    }

    fn load(
        &mut self,
        roots: &[String],
        admit: impl FnMut(&Entry) -> bool,
        keep_going: impl FnMut() -> bool,
    ) -> Result<Option<SearchIndex>> {
        let loaded = self
            .store()?
            .load_index_under_while(roots, admit, keep_going);
        match loaded {
            Err(error) if store_fault(&error).is_some() => {
                self.replace_faulty_store(&error)?;
                Ok(Some(SearchIndex::default()))
            }
            other => other,
        }
    }

    pub(super) fn store(&mut self) -> Result<&mut Store> {
        if self.store.is_none() {
            let path = self
                .path
                .as_deref()
                .ok_or_else(|| anyhow!("the index store is not available"))?;
            let (store, corrupt) = open_store(path)?;
            self.store = Some(store);
            if corrupt.is_some() {
                self.corrupt = corrupt;
            }
        }
        Ok(self.store.as_mut().expect("just opened"))
    }

    fn replace_faulty_store(&mut self, error: &anyhow::Error) -> Result<()> {
        self.store = None;
        let path = self
            .path
            .as_deref()
            .ok_or_else(|| anyhow!("the index store is not available"))?;
        self.corrupt = Some(quarantine(path, error)?);
        self.store = Some(Store::open(path).context("create a new index database")?);
        self.kept.clear();
        Ok(())
    }

    fn release_followed(&mut self, journals: &[VolumeJournal]) {
        for journal in journals {
            self.kept
                .remove(&VolumeJournal::volume_key(journal.volume()));
        }
    }

    pub(super) fn replace_all(
        &mut self,
        index: &SearchIndex,
        journals: &mut [VolumeJournal],
        notes: &Notes<'_>,
        units: &[Unit],
    ) -> Result<()> {
        let corrupt_before = self.corrupt.is_some();
        self.release_followed(journals);
        let followed: BTreeSet<String> = journals
            .iter()
            .map(|journal| VolumeJournal::volume_key(journal.volume()))
            .collect();
        let left_out_beside = |kept: &BTreeMap<String, KeptUnit>| {
            left_out_roots(units, |key| {
                followed.contains(key) || kept.contains_key(key)
            })
        };
        let names: Vec<_> = journals
            .iter()
            .map(|journal| move |visit: &mut NameVisitor<'_>| journal.names_in(index, visit))
            .collect();
        let volumes: Vec<VolumeImage<'_>> = journals
            .iter()
            .zip(&names)
            .map(|(journal, names)| VolumeImage {
                checkpoint: journal.checkpoint(),
                names,
            })
            .collect();
        let full_scan = notes.full_scan_unix.map(|time| time.to_string());
        let save = |store: &mut Store, units: &UnitNotes, kept: &Kept<'_>, left_out: &[String]| {
            let units = encode_units(units);
            let mut meta = vec![(UNITS, units.as_str())];
            if let Some(full_scan) = &full_scan {
                meta.push((FULL_SCAN, full_scan.as_str()));
            }
            store.save_index_keeping(
                index,
                &volumes,
                &meta,
                notes.recovery,
                kept,
                &LeftOut { roots: left_out },
            )
        };
        let mut merged = self.merged_notes(notes);
        let kept_roots = texts(self.kept.values().flat_map(|kept| &kept.roots));
        let kept_inside = texts(self.kept.values().flat_map(|kept| &kept.inside));
        let kept_volumes: Vec<String> = self.kept.keys().cloned().collect();
        let kept = Kept {
            roots: &kept_roots,
            inside: &kept_inside,
            volumes: &kept_volumes,
            ..Kept::default()
        };
        let left_out = left_out_beside(&self.kept);
        let mut result = self
            .store()
            .and_then(|store| save(store, &merged, &kept, &left_out));
        if let Err(error) = &result {
            if store_fault(error).is_some() {
                merged = notes.units.clone();
                result = self.replace_faulty_store(error).and_then(|()| {
                    let left_out = left_out_beside(&self.kept);
                    self.store()
                        .and_then(|store| save(store, &merged, &Kept::default(), &left_out))
                });
            }
        }
        match &result {
            Ok(()) => {
                for journal in journals {
                    journal.saved_whole();
                }
                self.units = Some(merged);
                self.failing = None;
                if let Some(message) = self.corrupt.take() {
                    if !corrupt_before {
                        log::condition(&corrupt_condition(message));
                    }
                }
            }
            Err(error) => self.fail(format!("failed to persist index; will retry: {error:#}")),
        }
        result
    }

    fn merged_notes(&self, notes: &Notes<'_>) -> UnitNotes {
        let mut merged = notes.units.clone();
        for key in self.kept.keys() {
            match self.units.as_ref().and_then(|units| units.get(key)) {
                Some(note) => merged.insert(key.clone(), note.clone()),
                None => merged.remove(key),
            };
        }
        merged
    }

    pub(super) fn admits_scanned(
        &mut self,
        kept: &[VolumeJournal],
        units: &[Unit],
        scan: &[Unit],
    ) -> bool {
        if self.dirty() {
            return false;
        }
        let Some(plan) = self.kept_plan(kept, units, scan, |_| true) else {
            return false;
        };
        let Ok(stored) = self.store().and_then(|store| store.checkpoints()) else {
            return false;
        };
        plan.checkpoints
            .iter()
            .all(|checkpoint| stored.contains(checkpoint))
            && stored
                .iter()
                .all(|checkpoint| !plan.absent.contains(&checkpoint.volume))
    }

    fn kept_plan<'u>(
        &self,
        kept: &[VolumeJournal],
        units: &'u [Unit],
        scan: &[Unit],
        left_out_scanned: impl Fn(&Unit) -> bool,
    ) -> Option<KeptPlan<'u>> {
        let mut plan = KeptPlan::default();
        for unit in units {
            let followed = kept
                .iter()
                .find(|journal| VolumeJournal::volume_key(journal.volume()) == unit.key);
            if self.kept.contains_key(&unit.key) {
                if followed.is_some() {
                    return None;
                }
            } else if scan.iter().any(|scanned| scanned.key == unit.key) {
                if left_out_scanned(unit) {
                    plan.left_out.push(unit);
                }
            } else {
                match followed {
                    Some(journal) if journal.unsaved() => return None,
                    Some(journal) => {
                        plan.in_sync.push(unit);
                        plan.checkpoints.push(journal.checkpoint());
                    }
                    None => {
                        plan.absent.push(unit.key.clone());
                        plan.left_out.push(unit);
                    }
                }
            }
        }
        let kept_roots = self.kept_roots(&plan);
        let left_out = texts(plan.left_out.iter().flat_map(|unit| &unit.roots));
        let over_kept = left_out.iter().any(|left| {
            kept_roots
                .iter()
                .any(|kept| path_is_under(Path::new(kept), Path::new(left)))
        });
        (!over_kept).then_some(plan)
    }

    fn kept_roots(&self, plan: &KeptPlan<'_>) -> Vec<String> {
        texts(
            self.kept
                .values()
                .flat_map(|kept| &kept.roots)
                .chain(plan.in_sync.iter().flat_map(|unit| &unit.roots)),
        )
    }

    pub(super) fn save_scanned(
        &mut self,
        index: &SearchIndex,
        scanned: &mut [VolumeJournal],
        kept: &[VolumeJournal],
        notes: &Notes<'_>,
        units: &[Unit],
        scan: &[Unit],
    ) -> bool {
        self.release_followed(scanned);
        let unfollowed = |unit: &Unit| {
            !scanned
                .iter()
                .any(|journal| VolumeJournal::volume_key(journal.volume()) == unit.key)
        };
        let Some(plan) = self.kept_plan(kept, units, scan, unfollowed) else {
            self.fail_now("the scanned volumes could not be saved alone".to_owned());
            return false;
        };
        let kept_roots = self.kept_roots(&plan);
        let left_out = texts(plan.left_out.iter().flat_map(|unit| &unit.roots));
        let mut kept_inside = texts(self.kept.values().flat_map(|kept| &kept.inside));
        kept_inside.extend(left_out.iter().cloned());
        let kept_volumes: Vec<String> = self
            .kept
            .keys()
            .cloned()
            .chain(plan.in_sync.iter().map(|unit| unit.key.clone()))
            .collect();
        let names: Vec<_> = scanned
            .iter()
            .map(|journal| move |visit: &mut NameVisitor<'_>| journal.names_in(index, visit))
            .collect();
        let volumes: Vec<VolumeImage<'_>> = scanned
            .iter()
            .zip(&names)
            .map(|(journal, names)| VolumeImage {
                checkpoint: journal.checkpoint(),
                names,
            })
            .collect();
        let merged = self.merged_notes(notes);
        let encoded = encode_units(&merged);
        let full_scan = notes.full_scan_unix.map(|time| time.to_string());
        let mut meta = vec![(UNITS, encoded.as_str())];
        if let Some(full_scan) = &full_scan {
            meta.push((FULL_SCAN, full_scan.as_str()));
        }
        let result = self.store().and_then(|store| {
            store.save_index_keeping(
                index,
                &volumes,
                &meta,
                notes.recovery,
                &Kept {
                    roots: &kept_roots,
                    inside: &kept_inside,
                    volumes: &kept_volumes,
                    checkpoints: &plan.checkpoints,
                    absent: &plan.absent,
                },
                &LeftOut { roots: &left_out },
            )
        });
        match result {
            Ok(()) => {
                for journal in scanned {
                    journal.saved_whole();
                }
                self.units = Some(merged);
                true
            }
            Err(error) => {
                if store_fault(&error).is_some() {
                    let _ = self.replace_faulty_store(&error);
                }
                match not_as_kept(&error) || store_fault(&error).is_some() {
                    true => {
                        self.fail_now(format!("failed to persist index; will retry: {error:#}"))
                    }
                    false => self.fail(format!("failed to persist index; will retry: {error:#}")),
                }
                false
            }
        }
    }

    fn fail_now(&mut self, message: String) {
        self.fail(message);
        if let Some(failing) = &mut self.failing {
            failing.retry_at = Instant::now();
        }
    }

    pub(super) fn forget_unit(&mut self, key: &str, roots: &[PathBuf]) {
        self.kept.remove(key);
        if self.dirty() {
            return;
        }
        let notes = self.units.clone().map(|mut notes| {
            notes.remove(key);
            notes
        });
        let encoded = notes.as_ref().map(encode_units);
        let meta: Vec<(&str, &str)> = encoded
            .iter()
            .map(|encoded| (UNITS, encoded.as_str()))
            .collect();
        let roots: Vec<String> = roots
            .iter()
            .map(|root| root.to_string_lossy().into_owned())
            .collect();
        match self
            .store()
            .and_then(|store| store.forget_volume(key, &roots, &meta))
        {
            Ok(()) => {
                if notes.is_some() {
                    self.units = notes;
                }
            }
            Err(error) => self.fail(format!(
                "cannot remove {key} from the store; will retry: {error:#}"
            )),
        }
    }

    fn left_out_units<'a>(
        &mut self,
        units: &'a [Unit],
        volumes: &[VolumeChange],
    ) -> Result<Vec<&'a Unit>> {
        let followed = self.store()?.volume_keys()?;
        Ok(units
            .iter()
            .filter(|unit| {
                !followed.contains(&unit.key)
                    && !volumes
                        .iter()
                        .any(|volume| volume.checkpoint.volume == unit.key)
                    && !self.kept.contains_key(&unit.key)
            })
            .collect())
    }

    pub(super) fn parked_folder(&self) -> Option<PathBuf> {
        self.path.as_deref().and_then(parked::folder)
    }

    pub(super) fn park_unit(
        &mut self,
        key: &str,
        roots: &[PathBuf],
        note: &UnitNote,
        departed_unix: i64,
    ) -> bool {
        let parked = self.export_unit(key, roots, note, departed_unix);
        if let Err(error) = &parked {
            log::info(&format!("{key} is not kept to resume from: {error:#}"));
        }
        self.forget_unit(key, roots);
        parked.is_ok()
    }

    pub(super) fn park_unit_keeping(
        &mut self,
        key: &str,
        roots: &[PathBuf],
        note: &UnitNote,
        departed_unix: i64,
        units: &[Unit],
    ) -> bool {
        match self.export_unit(key, roots, note, departed_unix) {
            Ok(()) => {
                self.forget_unit(key, roots);
                true
            }
            Err(error) => {
                log::info(&format!(
                    "{key} cannot be parked, and stays in the store unserved: {error:#}"
                ));
                self.keep_roots(key, roots, units);
                false
            }
        }
    }

    pub(super) fn keep(&mut self, unit: &Unit, units: &[Unit]) {
        self.keep_roots(&unit.key, &unit.roots, units);
    }

    fn keep_roots(&mut self, key: &str, roots: &[PathBuf], units: &[Unit]) {
        let inside = units
            .iter()
            .filter(|other| other.key != key)
            .flat_map(|other| &other.roots)
            .filter(|root| {
                roots.iter().any(|kept| {
                    !crate::windows::scope::path_eq(root, kept)
                        && crate::windows::scope::path_is_under(root, kept)
                })
            })
            .cloned()
            .collect();
        self.kept.insert(
            key.to_owned(),
            KeptUnit {
                roots: roots.to_vec(),
                inside,
            },
        );
    }

    pub(super) fn release(&mut self, key: &str) {
        self.kept.remove(key);
    }

    pub(super) fn is_kept(&self, key: &str) -> bool {
        self.kept.contains_key(key)
    }

    pub(super) fn kept(&self) -> impl Iterator<Item = &String> {
        self.kept.keys()
    }

    fn export_unit(
        &mut self,
        key: &str,
        roots: &[PathBuf],
        note: &UnitNote,
        departed_unix: i64,
    ) -> Result<()> {
        if self.dirty() {
            bail!("the store is behind the live index");
        }
        let folder = self
            .parked_folder()
            .ok_or_else(|| anyhow!("the store is not in a file"))?;
        let store = self.store()?;
        let checkpoint = store
            .checkpoints()?
            .into_iter()
            .find(|checkpoint| checkpoint.volume == key)
            .ok_or_else(|| anyhow!("no journal position is saved"))?;
        std::fs::create_dir_all(&folder).with_context(|| format!("create {}", folder.display()))?;
        let path = folder.join(parked::file_name(key, checkpoint.journal_id));
        let partial = with_suffix(&path, ".partial");
        parked::remove(&partial);
        let notes = parked::notes(note, departed_unix);
        let meta: Vec<(&str, &str)> = notes
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        let roots: Vec<String> = roots
            .iter()
            .map(|root| root.to_string_lossy().into_owned())
            .collect();
        let exported = store
            .export_volume(key, &roots, &meta, &partial)
            .and_then(|()| {
                parked::remove(&path);
                std::fs::rename(&partial, &path).context("rename the parked volume")
            });
        if exported.is_err() {
            parked::remove(&partial);
        }
        if let (Ok(()), Some(fingerprint)) = (&exported, &note.volume) {
            parked::remove_others(&folder, fingerprint, &path);
        }
        exported
    }

    pub(super) fn find_parked(
        &self,
        key: &str,
        journal_id: u64,
        fingerprint: Option<&Fingerprint>,
        now_unix: i64,
    ) -> Option<Parked> {
        let folder = self.parked_folder()?;
        let parked = fingerprint
            .and_then(|fingerprint| parked::find_volume(&folder, fingerprint))
            .or_else(|| {
                parked::find(&folder, key, journal_id).filter(|parked| parked.note.volume.is_none())
            })?;
        if now_unix - parked.departed_unix.min(now_unix) >= parked::MAX_AGE_SECS {
            parked::remove(&parked.path);
            return None;
        }
        Some(parked)
    }

    pub(super) fn unpark(
        &mut self,
        parked: &Parked,
        roots: &[PathBuf],
        key: &str,
        note: &UnitNote,
    ) -> Result<()> {
        if self.dirty() {
            bail!("the store is behind the live index");
        }
        let mut notes = self.units.clone().unwrap_or_default();
        notes.insert(key.to_owned(), note.clone());
        let encoded = encode_units(&notes);
        let roots: Vec<String> = roots
            .iter()
            .map(|root| root.to_string_lossy().into_owned())
            .collect();
        let meta = [(UNITS, encoded.as_str())];
        let store = self.store()?;
        if parked.checkpoint.volume == key {
            store.import_volume(&parked.path, &roots, &meta)?;
        } else {
            let letter = parked::letter_of(key)
                .ok_or_else(|| anyhow!("{key} is not a drive letter's unit"))?;
            store.import_volume_as(&parked.path, &roots, &meta, letter)?;
        }
        self.units = Some(notes);
        Ok(())
    }

    pub(super) fn entries_under(
        &mut self,
        roots: &[PathBuf],
        visit: impl FnMut(Entry) -> bool,
    ) -> Result<bool> {
        let roots: Vec<String> = roots
            .iter()
            .map(|root| root.to_string_lossy().into_owned())
            .collect();
        self.store()?.for_each_entry_under(&roots, visit)
    }

    pub(super) fn recovery(&mut self) -> Result<Vec<Condition>> {
        self.store()?.recovery()
    }

    pub(super) fn prune_parked(&self, now_unix: i64) {
        if let Some(folder) = self.parked_folder() {
            parked::prune(&folder, now_unix);
        }
    }

    pub(super) fn saved(&mut self) -> Option<Saved> {
        if self.dirty() {
            return None;
        }
        let store = self.store().ok()?;
        let units = serde_json::from_str(&store.meta(UNITS).ok()??).ok()?;
        let saved = Saved {
            units,
            full_scan_unix: store
                .meta(FULL_SCAN)
                .ok()?
                .and_then(|time| time.parse().ok()),
            checkpoints: store.checkpoints().ok()?,
            recovery: store.recovery().ok()?,
        };
        self.units = Some(saved.units.clone());
        Some(saved)
    }

    pub(super) fn load_tree(
        &mut self,
        checkpoint: &Checkpoint,
        index: IndexCell,
        root: PathBuf,
        mut keep_going: impl FnMut() -> bool,
    ) -> Result<Option<VolumeTree>> {
        let store = self.store()?;
        let mut loaded = 0usize;
        VolumeTree::restore(index, root, checkpoint.root_id, |restore| {
            store.for_each_name(&checkpoint.volume, |id, name| {
                restore(id, name);
                loaded += 1;
                !loaded.is_multiple_of(4096) || keep_going()
            })
        })
    }

    pub(super) fn retry_snapshot(
        &mut self,
        shared: &SharedState,
        journals: &mut [VolumeJournal],
        units: &[Unit],
        notes_of: impl FnOnce(&State, &[VolumeJournal]) -> UnitNotes,
    ) {
        match &self.failing {
            Some(failing) if Instant::now() >= failing.retry_at => {}
            _ => return,
        }
        match shared.read() {
            Ok(state) => {
                let recovery = state.recovery();
                let unit_notes = notes_of(&state, journals);
                let notes = Notes {
                    units: &unit_notes,
                    full_scan_unix: state.last_full_scan_unix(),
                    recovery: &recovery,
                };
                let index = state.index();
                let _ = self.replace_all(&index, journals, &notes, units);
            }
            Err(_) => return,
        }
        if let Ok(mut state) = shared.write() {
            self.report(&mut state);
        }
    }
}

fn retry_delay(attempts: u32) -> Duration {
    let doublings = attempts.saturating_sub(1).min(16);
    PERSIST_RETRY_FIRST
        .saturating_mul(1 << doublings)
        .min(PERSIST_RETRY_MAX)
}

fn corrupt_condition(message: String) -> Condition {
    Condition::warning(code::STORE_CORRUPT, message)
}

fn open_store(path: &Path) -> Result<(Store, Option<String>)> {
    match Store::open(path) {
        Err(error) if store_fault(&error).is_some() => {
            let corrupt = quarantine(path, &error)?;
            let store = Store::open(path).context("create a new index database")?;
            Ok((store, Some(corrupt)))
        }
        other => Ok((other.context("open the index database")?, None)),
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn quarantine(path: &Path, error: &anyhow::Error) -> Result<String> {
    let bad = with_suffix(path, ".bad");
    let message = format!(
        "the index database {} is unusable ({error:#}); keeping it as {} and rebuilding the \
         cache from a scan",
        path.display(),
        bad.display()
    );
    if let Err(renamed) = std::fs::rename(path, &bad) {
        std::fs::remove_file(path).with_context(|| {
            format!(
                "set aside the unusable database {} (rename failed: {renamed})",
                path.display()
            )
        })?;
    }
    for suffix in ["-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(with_suffix(path, suffix));
    }
    Ok(message)
}

pub(super) fn commit_delta(
    shared: &SharedState,
    persistence: &mut Persistence,
    delta: Delta,
    journals: &mut [VolumeJournal],
    units: &[Unit],
    of: &str,
) {
    let unchanged = delta.is_empty();
    if unchanged && !journals.iter().any(|journal| journal.unsaved()) {
        return;
    }
    let delta = delta.finish();
    persistence.release_followed(journals);
    if !persistence.dirty() {
        let (recovery, others): (Vec<&Condition>, Vec<&Condition>) =
            delta.path_issues.values().partition(|condition| {
                condition.code == code::SCAN_ACCESS_DENIED && condition.path.is_some()
            });
        let recovery: Vec<Condition> = recovery.into_iter().cloned().collect();
        let mut outstanding: Option<BTreeSet<String>> = Some(
            journals
                .iter()
                .filter(|journal| journal.has_unresolved())
                .map(|journal| VolumeJournal::volume_key(journal.volume()))
                .collect(),
        );
        for condition in others {
            let unit = condition
                .path
                .as_deref()
                .and_then(|path| unit_of(units, Path::new(path)));
            match (unit, &mut outstanding) {
                (Some(unit), Some(keys)) => {
                    keys.insert(unit.key.clone());
                }
                _ => outstanding = None,
            }
        }
        let nothing_outstanding = outstanding.as_ref().is_some_and(BTreeSet::is_empty);
        let kept = &persistence.kept;
        let marked = persistence
            .units
            .as_ref()
            .map_or_else(UnitNotes::new, |notes| {
                let mut notes = notes.clone();
                for (key, note) in notes.iter_mut() {
                    if !kept.contains_key(key)
                        && outstanding.as_ref().is_none_or(|keys| keys.contains(key))
                    {
                        note.resumable = false;
                    }
                }
                notes
            });
        let changed = !nothing_outstanding && persistence.units.as_ref() != Some(&marked);
        let encoded = encode_units(&marked);
        let meta: &[(&str, &str)] = if changed {
            &[(UNITS, encoded.as_str())]
        } else {
            &[]
        };
        let volumes: Vec<VolumeChange> = journals
            .iter_mut()
            .map(VolumeJournal::take_change)
            .collect();
        let applied = persistence
            .left_out_units(units, &volumes)
            .and_then(|left_out| {
                let stored =
                    |path: &str| !left_out.iter().any(|unit| unit.contains(Path::new(path)));
                let upserts = retained(&delta.upserts, |entry| stored(&entry.path));
                let removals = retained(&delta.removals, |path| stored(path));
                let rescanned = retained(&delta.rescanned, |path| stored(path));
                let recovery = retained(&recovery, |condition| {
                    condition.path.as_deref().is_none_or(stored)
                });
                let nothing_to_store = upserts.is_empty()
                    && removals.is_empty()
                    && rescanned.is_empty()
                    && recovery.is_empty()
                    && volumes.is_empty()
                    && meta.is_empty();
                if nothing_to_store {
                    return Ok(());
                }
                persistence.store()?.apply_checkpointed_with_recovery(
                    &upserts,
                    &removals,
                    &volumes,
                    meta,
                    &Recovery {
                        add: &recovery,
                        rescanned: &rescanned,
                    },
                )
            });
        if applied.is_ok() && changed {
            persistence.units = Some(marked);
        }
        if let Err(err) = applied {
            persistence.fail(format!("cannot persist index updates; will retry: {err:#}"));
            if store_fault(&err).is_some() {
                let _ = persistence.replace_faulty_store(&err);
                if let Some(failing) = &mut persistence.failing {
                    failing.retry_at = Instant::now();
                }
            }
        }
    }
    if let Ok(mut state) = shared.write() {
        if !unchanged {
            state.apply_delta(delta);
            state.note_update(of);
        }
        persistence.report(&mut state);
    }
    if persistence.dirty() || journals.is_empty() {
        return;
    }
    let Some(notes) = persistence.units.as_ref() else {
        return;
    };
    let Ok(due) = shared.read().map(|state| state.due()) else {
        return;
    };
    let mut lifted = notes.clone();
    for journal in journals.iter() {
        let key = VolumeJournal::volume_key(journal.volume());
        if let Some(note) = lifted.get_mut(&key) {
            if !journal.has_unresolved() && !due.covers(&key) {
                note.resumable = true;
            }
        }
    }
    if Some(&lifted) != persistence.units.as_ref()
        && persistence
            .store()
            .and_then(|store| store.set_meta(UNITS, &encode_units(&lifted)))
            .is_ok()
    {
        persistence.units = Some(lifted);
    }
}

fn retained<T: Clone>(items: &[T], keep: impl Fn(&T) -> bool) -> Cow<'_, [T]> {
    if items.iter().all(&keep) {
        Cow::Borrowed(items)
    } else {
        Cow::Owned(items.iter().filter(|item| keep(item)).cloned().collect())
    }
}

fn left_out_roots(units: &[Unit], stored: impl Fn(&str) -> bool) -> Vec<String> {
    units
        .iter()
        .filter(|unit| !stored(&unit.key))
        .flat_map(|unit| &unit.roots)
        .map(|root| root.to_string_lossy().into_owned())
        .collect()
}

fn texts<'a>(paths: impl Iterator<Item = &'a PathBuf>) -> Vec<String> {
    paths
        .map(|path| path.to_string_lossy().into_owned())
        .collect()
}

fn encode_units(units: &UnitNotes) -> String {
    serde_json::to_string(units).expect("unit notes are plain strings and flags")
}

#[cfg(test)]
mod tests;
