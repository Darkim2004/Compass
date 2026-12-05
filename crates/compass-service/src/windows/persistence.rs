//! The SQLite startup cache and how index changes reach it.
//!
//! The cache only saves a start from serving nothing until the first scan
//! finishes, so no failure here stops the host. A database file that is
//! itself unusable (corrupt, or written by a newer Compass) is set aside as
//! `index.db.bad` and a new one is built; a failure of the environment (a
//! locked file, an access check, a full disk) leaves the file alone and is
//! retried, with the index served from memory meanwhile.

//!
//! Besides the entries, the store holds what a later start needs to carry
//! on from where this run stopped instead of scanning again: each volume's
//! file names (what the index knows of its files by ID) and how far its
//! change journal has been
//! applied, saved in the same transaction as the entries they describe, and
//! notes saying whether that state can be trusted (`Notes`).

use super::delta::Delta;
use super::drives::Fingerprint;
use super::journal::VolumeJournal;
use super::parked::{self, Parked};
use super::state::{IndexCell, SharedState, State, CORRUPT_ISSUE, PERSIST_ISSUE};
use super::units::{leaves_whole, owner_of, unit_of, Unit};
use super::volume::VolumeTree;
use crate::log;
use anyhow::{anyhow, bail, Context, Result};
use compass_core::condition::code;
use compass_core::{
    store_fault, Checkpoint, Condition, Entry, Kept, NameVisitor, Recovery, SearchIndex, Store,
    VolumeChange, VolumeImage,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// After a failed write the store is rewritten from the live index, first
/// after this long, then after twice as long each time, up to
/// `PERSIST_RETRY_MAX`.
const PERSIST_RETRY_FIRST: Duration = Duration::from_secs(15);
const PERSIST_RETRY_MAX: Duration = Duration::from_secs(5 * 60);
/// A store that has kept failing this long, with changes still unsaved, is
/// an error rather than a warning: the index is not being saved.
const PERSIST_ESCALATION: Duration = Duration::from_secs(10 * 60);

// Keys of the notes saved with the index.
const UNITS: &str = "units";
const FULL_SCAN: &str = "full_scan_unix";

/// What a saved index says about one unit (one volume, see `units.rs`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct UnitNote {
    /// What was indexed on it and how (see `Scanner::scope_note`). A start
    /// with a different scope cannot resume it.
    pub(super) scope: String,
    /// Whether a later start may resume it from the saved state: it is
    /// followed through a journal and nothing is outstanding on it that only
    /// a scan settles (`State::due`).
    pub(super) resumable: bool,
    /// Who the volume whose entries are saved was (issue #39), as last
    /// verified (`State::fingerprint`). `None` in a note saved before it was
    /// kept, which keeps the checks of that time (its letter, journal ID and
    /// root ID), and for a volume without a GUID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) volume: Option<Fingerprint>,
}

/// The notes of each unit, by the unit's key.
pub(super) type UnitNotes = BTreeMap<String, UnitNote>;

/// What a saved index says about itself.
pub(super) struct Notes<'a> {
    /// Every unit of the index.
    pub(super) units: &'a UnitNotes,
    /// When the last full scan (of every unit) finished.
    pub(super) full_scan_unix: Option<i64>,
    /// The paths the index could not cover, to restore when resuming
    /// (`State::recovery`).
    pub(super) recovery: &'a [Condition],
}

/// The state an earlier run left in the store.
pub(super) struct Saved {
    pub(super) units: UnitNotes,
    pub(super) full_scan_unix: Option<i64>,
    pub(super) checkpoints: Vec<Checkpoint>,
    /// See `Notes::recovery`.
    pub(super) recovery: Vec<Condition>,
}

/// The SQLite cache plus whether it has fallen behind the live index.
pub(super) struct Persistence {
    /// Where the database lives; `None` for a store that cannot be
    /// reopened (in memory).
    path: Option<PathBuf>,
    /// `None` until opened, and again after a failure to open.
    store: Option<Store>,
    /// Set while the store has fallen behind the live index (it is
    /// "dirty"): incremental writes are skipped and the whole store is
    /// rewritten instead, on a back-off.
    failing: Option<Failing>,
    /// Why an unusable database was set aside, until a whole index has been
    /// saved to the one that replaced it.
    corrupt: Option<String>,
    /// The unit notes the store holds, once they are known (read at start,
    /// or written by a save).
    units: Option<UnitNotes>,
    /// The saved units whose fate no probe has told yet (issue #39), by
    /// key: what the store holds of them, a state a start could carry on
    /// from, stays as it is through every save (`replace_all`), though the
    /// live index does not hold it, until they are parked, forgotten or
    /// scanned (`keep`, `release`).
    kept: BTreeMap<String, KeptUnit>,
}

/// Where a kept unit's saved state is (`Persistence::kept`).
#[derive(Clone, Debug)]
struct KeptUnit {
    roots: Vec<PathBuf>,
    /// Folders under `roots` that belong to other units (volumes mounted
    /// there), which are saved as usual.
    inside: Vec<PathBuf>,
}

/// A store that keeps failing: since when, how often, why, and when to try
/// again.
struct Failing {
    since: Instant,
    attempts: u32,
    retry_at: Instant,
    message: String,
}

impl Persistence {
    /// A cache on an already open store.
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

    /// A cache in the database at `path`, opened when first used.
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

    /// Save `entries`, with a checkpoint (and no names) for each of
    /// `checkpoints` and `units` as the notes, as a run would have left
    /// them.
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

    /// The note the store holds for the unit `key`, when it is known.
    pub(super) fn saved_note(&self, key: &str) -> Option<&UnitNote> {
        self.units.as_ref()?.get(key)
    }

    /// Whether the store has fallen behind the live index.
    pub(super) fn dirty(&self) -> bool {
        self.failing.is_some()
    }

    /// Record a failed write: a warning at once, retried on a back-off.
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

    /// Show the store's conditions in `state`: a failing store (an error
    /// once it has failed for `PERSIST_ESCALATION`) and a database that was
    /// set aside. Neither makes the index incomplete: the index is right,
    /// it is only not being saved.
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

    /// Open the cache and publish what it holds of the units `resuming`
    /// (keys of units of `indexed`), whose journals carry on from where the
    /// last run stopped, so searches have their results while the journals
    /// replay. Returns false when `keep_going` ended the load or the
    /// clean-up after it (a stop request).
    ///
    /// Nothing else is published, nor even read (user decision,
    /// 2026-11-28, issue #39): what the cache holds of a unit scanned at
    /// this start may be stale, whatever its volume, since no journal says
    /// what changed while no host ran, and it waits for the scan to replace
    /// it. Entries of a volume mounted in a folder of a unit resumed are
    /// that volume's (`owner_of`). What the cache holds of a saved unit that
    /// is not among `indexed` any more (its drive is gone, or its roots are
    /// no longer listed) is then forgotten in the store (issue #97), so the
    /// start needs no rebuild to drop it; one that shares paths with a unit
    /// indexed now (`leaves_whole`) stays, for the rebuild that follows to
    /// drop. So does one a start could not tell nor park (`kept`): nothing
    /// says it is gone.
    ///
    /// `still` is asked of each unit resumed once its entries are loaded,
    /// right before they are published: one whose letter does not hold its
    /// volume any more leaves `resuming`, with any unit resumed under it,
    /// and nothing of them is published. What the store holds of it is kept
    /// as it is (`keep`) until a probe tells what happened to it.
    ///
    /// Any failure publishes an empty index instead: an unusable file is
    /// set aside, and anything else is recorded as a persistence issue
    /// and retried.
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
            owner_of(indexed, Path::new(&entry.path))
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
        // Read while the entries loaded: a drive that changed since is not
        // served (issue #39), nor is a unit resumed under it, whose entries
        // go with its subtree.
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
        // Published staged: hidden from search until their journals have
        // caught up and their letters are checked again (user decision,
        // 2026-11-28; `Scanner::reveal_staged`).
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
                // Each in a transaction of its own: a stop between two
                // leaves the others in the store, for the next start.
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

    /// The stored entries at or under `roots` that `admit` accepts.
    /// `Ok(None)` when cancelled.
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
                // The file opened, but its rows cannot be read.
                self.replace_faulty_store(&error)?;
                Ok(Some(SearchIndex::default()))
            }
            other => other,
        }
    }

    /// The open store, opening it first if needed.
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

    /// Set the database aside after `error` showed it to be unusable and
    /// open a new, empty one, which holds nothing to keep (`kept`).
    fn replace_faulty_store(&mut self, error: &anyhow::Error) -> Result<()> {
        // Closed first: an open file cannot be renamed.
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

    /// Stop keeping the units that `journals` follow: what the store holds
    /// of them is the live state's now (issue #39).
    fn release_followed(&mut self, journals: &[VolumeJournal]) {
        for journal in journals {
            self.kept
                .remove(&VolumeJournal::volume_key(journal.volume()));
        }
    }

    /// Make the store hold `index` (the index the journals follow their
    /// volumes in) and each journal's volume as it is now,
    /// writing only what differs from what it holds. The save is repeated
    /// against a new database if the old one turns out to be unusable.
    ///
    /// What the store holds of the `kept` units stays as it is, with their
    /// saved notes, whatever `index` and `notes` say of them (issue #39),
    /// but for one that a journal of `journals` follows: the live state is
    /// its own then.
    pub(super) fn replace_all(
        &mut self,
        index: &SearchIndex,
        journals: &mut [VolumeJournal],
        notes: &Notes<'_>,
    ) -> Result<()> {
        let corrupt_before = self.corrupt.is_some();
        self.release_followed(journals);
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
        // The save of `units` with `kept` left as stored.
        let save = |store: &mut Store, units: &UnitNotes, kept: &Kept<'_>| {
            let units = encode_units(units);
            let mut meta = vec![(UNITS, units.as_str())];
            if let Some(full_scan) = &full_scan {
                meta.push((FULL_SCAN, full_scan.as_str()));
            }
            store.save_index_keeping(index, &volumes, &meta, notes.recovery, kept)
        };
        let mut merged = notes.units.clone();
        for key in self.kept.keys() {
            match self.units.as_ref().and_then(|units| units.get(key)) {
                Some(note) => merged.insert(key.clone(), note.clone()),
                None => merged.remove(key),
            };
        }
        let text = |paths: &mut dyn Iterator<Item = &PathBuf>| -> Vec<String> {
            paths
                .map(|path| path.to_string_lossy().into_owned())
                .collect()
        };
        let kept_roots = text(&mut self.kept.values().flat_map(|kept| &kept.roots));
        let kept_inside = text(&mut self.kept.values().flat_map(|kept| &kept.inside));
        let kept_volumes: Vec<String> = self.kept.keys().cloned().collect();
        let kept = Kept {
            roots: &kept_roots,
            inside: &kept_inside,
            volumes: &kept_volumes,
        };
        let mut result = self.store().and_then(|store| save(store, &merged, &kept));
        if let Err(error) = &result {
            if store_fault(error).is_some() {
                // A new database holds nothing to keep
                // (`replace_faulty_store`).
                merged = notes.units.clone();
                result = self
                    .replace_faulty_store(error)
                    .and_then(|()| self.store())
                    .and_then(|store| save(store, &merged, &Kept::default()));
            }
        }
        match &result {
            Ok(()) => {
                for journal in journals {
                    journal.saved_whole();
                }
                self.units = Some(merged);
                self.failing = None;
                // The replacement now holds the whole index: rebuilt.
                if let Some(message) = self.corrupt.take() {
                    if !corrupt_before {
                        // Set aside and rebuilt within this save, so the
                        // state never showed it: this is its only record.
                        log::condition(&corrupt_condition(message));
                    }
                }
            }
            Err(error) => self.fail(format!("failed to persist index; will retry: {error:#}")),
        }
        result
    }

    /// Forget the unit `key`, whose volume went away (issue #94): its
    /// entries and denied paths under `roots`, its volume's names and
    /// journal position, and its note, in one write. A store that is
    /// failing is left alone: it is rewritten from the live index, which no
    /// longer holds the unit, once it works again. Either way it is not kept
    /// any more.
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

    /// The folder of the parked volumes (`parked.rs`), for a store in a
    /// file.
    pub(super) fn parked_folder(&self) -> Option<PathBuf> {
        self.path.as_deref().and_then(parked::folder)
    }

    /// Park the unit `key`, a volume that went away, whose `note` says it
    /// may be resumed: what the store holds of it (entries and denied paths
    /// under `roots`, names, journal position) goes to a file of its own,
    /// with the note and `departed_unix`, and then leaves the store
    /// (`forget_unit`). Nothing is parked while the store is failing (it
    /// does not hold what the live index does), or when the volume has no
    /// saved journal position. Returns whether it was parked; either way
    /// the unit has left the store.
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

    /// `park_unit` for a unit whose volume could not be told at start
    /// (issue #39): nothing says it is gone or another, so when it cannot be
    /// parked it stays in the store as it is, not served, instead of being
    /// forgotten (`keep_roots`, with `units` the units indexed now). Returns
    /// whether it was parked.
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

    /// Keep what the store holds of `unit`, a state a start could carry on
    /// from, as it is through every save (`replace_all`) until it is parked,
    /// forgotten or released (issue #39): a probe has yet to tell whether its
    /// volume is gone, there, or another. `units` are the units indexed now,
    /// whose roots under `unit`'s are saved as usual.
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

    /// Stop keeping the unit `key` (`keep`): its scan is about to replace
    /// what the store holds of it.
    pub(super) fn release(&mut self, key: &str) {
        self.kept.remove(key);
    }

    /// Whether what the store holds of the unit `key` is kept (`keep`).
    pub(super) fn is_kept(&self, key: &str) -> bool {
        self.kept.contains_key(key)
    }

    /// The units kept (`keep`).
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
        // Written under another name and renamed when whole, so a parked
        // file is either complete or not there.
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
        // Parked anew: what was parked of it before (from another letter,
        // or with another journal) goes, now that this is in place.
        if let (Ok(()), Some(fingerprint)) = (&exported, &note.volume) {
            parked::remove_others(&folder, fingerprint, &path);
        }
        exported
    }

    /// What was parked of the volume now mounted for the unit `key` with
    /// the journal `journal_id`: the parked volume that is `fingerprint`,
    /// from whatever letter (issue #39), or else one parked from this
    /// letter with this journal before fingerprints were kept. One gone for
    /// 30 days or more at `now_unix` is not found, and its file is deleted.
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

    /// Copy `parked` back into the store as the unit `key`, in place of
    /// whatever it holds under `roots`, with `note`, in one write. Its file
    /// is kept: the caller deletes it once the resume is accepted. A volume parked from another drive letter (issue
    /// #39) has every path moved to the letter of `key` as it is read back,
    /// and `note` is its note with the scope moved there too.
    /// Nothing is moved while the store is failing: it does not hold what
    /// the live index does, and resuming from it could bring back what is
    /// not there. A failure leaves the file (a busy database may let it be
    /// read back later; past its age it is deleted) and the store as they
    /// were, and is not taken for a fault of `index.db`, since it may be the
    /// parked file's: the unit is then scanned.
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
        // The file stays until the resume is accepted (`parked::remove`):
        // until then it is what a later try resumes from (issue #39).
        self.units = Some(notes);
        Ok(())
    }

    /// Hand the store's entries at or under `roots` to `visit` until it
    /// returns false.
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

    /// The store's recovery state (its denied paths), for a resumed unit.
    pub(super) fn recovery(&mut self) -> Result<Vec<Condition>> {
        self.store()?.recovery()
    }

    /// Delete the parked volumes that are too old or past the budget at
    /// `now_unix` (`parked::prune`).
    pub(super) fn prune_parked(&self, now_unix: i64) {
        if let Some(folder) = self.parked_folder() {
            parked::prune(&folder, now_unix);
        }
    }

    /// What an earlier run left in the store, if it can be read and the
    /// store is in step with the index just loaded from it.
    pub(super) fn saved(&mut self) -> Option<Saved> {
        if self.dirty() {
            return None;
        }
        let store = self.store().ok()?;
        // An index saved before the notes were kept by unit has none: it is
        // not resumed (its scope note says an older format anyway).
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

    /// Rebuild the saved tree of the volume at `root` in `index`, which
    /// holds the entries loaded from the same store. `Ok(None)` when
    /// `keep_going` ended the load.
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

    /// After a failed write the store no longer mirrors memory, so later
    /// deltas cannot be applied to it incrementally. Rewrite it from the
    /// live index once the back-off since the last attempt has passed.
    /// `units` gives each unit's notes as the live state stands.
    pub(super) fn retry_snapshot(
        &mut self,
        shared: &SharedState,
        journals: &mut [VolumeJournal],
        units: impl FnOnce(&State, &[VolumeJournal]) -> UnitNotes,
    ) {
        match &self.failing {
            Some(failing) if Instant::now() >= failing.retry_at => {}
            _ => return,
        }
        // Written under the read lock rather than from a copy: searches
        // still run, and only this (scanner) thread ever takes the write lock.
        match shared.read() {
            Ok(state) => {
                let recovery = state.recovery();
                let units = units(&state, journals);
                let notes = Notes {
                    units: &units,
                    full_scan_unix: state.status().last_full_scan_unix,
                    recovery: &recovery,
                };
                let index = state.index();
                // A failure is recorded by `replace_all`.
                let _ = self.replace_all(&index, journals, &notes);
            }
            Err(_) => return,
        }
        if let Ok(mut state) = shared.write() {
            self.report(&mut state);
        }
    }
}

/// How long to wait after the `attempts`-th failed write in a row.
fn retry_delay(attempts: u32) -> Duration {
    let doublings = attempts.saturating_sub(1).min(16);
    PERSIST_RETRY_FIRST
        .saturating_mul(1 << doublings)
        .min(PERSIST_RETRY_MAX)
}

fn corrupt_condition(message: String) -> Condition {
    Condition::warning(code::STORE_CORRUPT, message)
}

/// Open the database at `path`, with why it had to be replaced if it did.
/// One that is unusable is set aside first, so this only fails for reasons
/// that may pass.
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

/// Move an unusable database out of the way as `<name>.bad`, replacing any
/// earlier one, so a new database can take its place. Its write-ahead log
/// and rollback journal describe the old file and must not meet the new
/// one, so they are removed. Returns what happened, for the `store.corrupt`
/// condition (which is what logs it).
fn quarantine(path: &Path, error: &anyhow::Error) -> Result<String> {
    let bad = with_suffix(path, ".bad");
    let message = format!(
        "the index database {} is unusable ({error:#}); keeping it as {} and rebuilding the \
         cache from a scan",
        path.display(),
        bad.display()
    );
    if let Err(renamed) = std::fs::rename(path, &bad) {
        // No copy can be kept; a new database is still worth more.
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

/// Persist a delta, then apply it to the live index. The live index is
/// updated even when persistence fails; the store is then rewritten from
/// it by `Persistence::retry_snapshot`.
///
/// `journals` are the journals the delta was read from (none for changes
/// from the watcher). What their records changed in each volume's names,
/// and the position each has reached, are saved in the same transaction as
/// the entries, so the store always holds a state some journal position
/// produced, and a later start can resume from it.
///
/// A delta that leaves something outstanding on a unit (an unreadable path,
/// a record that could not be placed) marks that unit's saved state, in that
/// same transaction, as not to be resumed from: the index may be missing a
/// change that only a scan would find. Once nothing is outstanding on it any
/// more (the path was indexed or removed after all) the mark is lifted
/// again, by a delta from the unit's journal. Lifting it is a separate,
/// later write: an interruption in between only costs the next start a scan
/// of that unit. `units` tells which unit a path belongs to.
pub(super) fn commit_delta(
    shared: &SharedState,
    persistence: &mut Persistence,
    delta: Delta,
    journals: &mut [VolumeJournal],
    units: &[Unit],
) {
    let unchanged = delta.is_empty();
    if unchanged && !journals.iter().any(|journal| journal.unsaved()) {
        return;
    }
    let delta = delta.finish();
    // A unit a journal follows is the live state's, not kept as saved.
    persistence.release_followed(journals);
    if !persistence.dirty() {
        // Paths denied to the service are saved as recovery state instead:
        // they do not keep the saved index from being resumed (issue #49).
        let (recovery, others): (Vec<&Condition>, Vec<&Condition>) =
            delta.path_issues.values().partition(|condition| {
                condition.code == code::SCAN_ACCESS_DENIED && condition.path.is_some()
            });
        let recovery: Vec<Condition> = recovery.into_iter().cloned().collect();
        // The units left with something outstanding; `None` for all of them.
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
        // Notes the store holds but this run does not know are not to be
        // trusted either: none is resumable then. A kept unit's are not this
        // delta's: what the store holds of it stays as it was (issue #39).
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
        let applied = persistence.store().and_then(|store| {
            store.apply_checkpointed_with_recovery(
                &delta.upserts,
                &delta.removals,
                &volumes,
                meta,
                &Recovery {
                    add: &recovery,
                    rescanned: &delta.rescanned,
                },
            )
        });
        if applied.is_ok() && changed {
            persistence.units = Some(marked);
        }
        if let Err(err) = applied {
            persistence.fail(format!("cannot persist index updates; will retry: {err:#}"));
            if store_fault(&err).is_some() {
                // A new database cannot take a delta: it gets the whole
                // index, and without waiting for the back-off.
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
        }
        persistence.report(&mut state);
    }
    // A journal's unit with nothing outstanding any more may be resumed.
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

/// The unit notes as the store keeps them: one JSON object by unit key.
fn encode_units(units: &UnitNotes) -> String {
    serde_json::to_string(units).expect("unit notes are plain strings and flags")
}

#[cfg(test)]
mod tests;
