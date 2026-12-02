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
mod tests {
    use super::*;
    use crate::test_support::entry;
    use crate::windows::state::{read_index, State};
    use crate::windows::test_support::TempDir;
    use compass_core::Entry;
    use std::sync::{Arc, RwLock};

    static NO_UNITS: UnitNotes = BTreeMap::new();

    fn notes() -> Notes<'static> {
        Notes {
            units: &NO_UNITS,
            full_scan_unix: None,
            recovery: &[],
        }
    }

    /// A unit whose volume could not be told, and that cannot be parked,
    /// stays in the store (issue #39): nothing says it is gone. It stays
    /// through every save of the whole index, a scan's or a retry's after a
    /// failed write, though the live index does not hold it, with its
    /// entries, checkpoint and note, until it departs, which forgets it as
    /// before.
    #[test]
    fn a_unit_that_cannot_be_parked_is_kept_unless_it_departed() {
        let note = UnitNote {
            scope: "e".into(),
            resumable: true,
            volume: None,
        };
        let checkpoint = Checkpoint {
            volume: "e:".into(),
            root_id: 5,
            journal_id: 2,
            next_usn: 64,
            renames: Vec::new(),
        };
        // In memory: there is no folder to park in.
        let mut persistence = Persistence::new(Store::in_memory().unwrap());
        let units = UnitNotes::from([("e:".to_owned(), note.clone())]);
        persistence.save_for_test(
            vec![entry("E:\\a.txt")],
            std::slice::from_ref(&checkpoint),
            &units,
        );
        let roots = [PathBuf::from("E:\\")];
        assert!(!persistence.park_unit_keeping("e:", &roots, &note, 1_800_000_000, &[]));
        assert!(persistence.is_kept("e:"));
        let as_saved = |persistence: &mut Persistence| {
            let saved = persistence.saved().unwrap();
            assert_eq!(saved.units.get("e:"), Some(&note));
            assert_eq!(saved.checkpoints, std::slice::from_ref(&checkpoint));
            let mut paths: Vec<String> = persistence
                .store()
                .unwrap()
                .load_entries()
                .unwrap()
                .into_iter()
                .map(|entry| entry.path)
                .collect();
            paths.sort();
            paths
        };
        assert_eq!(as_saved(&mut persistence), ["E:\\a.txt"]);

        // A scan of another volume saves the whole index, without it.
        let other = UnitNotes::from([(
            "c:".to_owned(),
            UnitNote {
                scope: "c".into(),
                resumable: false,
                volume: None,
            },
        )]);
        persistence
            .replace_all(
                &SearchIndex::new(vec![entry("C:\\b.txt")]),
                &mut [],
                &Notes {
                    units: &other,
                    ..notes()
                },
            )
            .unwrap();
        assert_eq!(as_saved(&mut persistence), ["C:\\b.txt", "E:\\a.txt"]);
        assert!(persistence.saved().unwrap().units.contains_key("c:"));

        // So does the retry after a failed write, from the live index.
        persistence.fail("cannot persist index updates; will retry: test".into());
        persistence.failing.as_mut().unwrap().retry_at = Instant::now();
        persistence.retry_snapshot(&loading(), &mut [], |_, _| UnitNotes::new());
        assert!(!persistence.dirty());
        assert_eq!(as_saved(&mut persistence), ["E:\\a.txt"]);

        // Gone: forgotten, and the next save does not bring it back.
        assert!(!persistence.park_unit("e:", &roots, &note, 1_800_000_000));
        assert!(!persistence.is_kept("e:"));
        assert!(persistence.saved().unwrap().units.is_empty());
        persistence
            .replace_all(&SearchIndex::default(), &mut [], &notes())
            .unwrap();
        assert!(persistence.saved().unwrap().checkpoints.is_empty());
        assert!(persistence
            .store()
            .unwrap()
            .load_entries()
            .unwrap()
            .is_empty());
    }

    /// A kept unit that a journal follows again (resumed from where it was
    /// parked) is the live state's (issue #39): the next save, a retry
    /// after a failed write included, writes its live entries, names and
    /// position instead of leaving what was kept, so the saved position never
    /// runs ahead of what the store holds.
    #[test]
    fn a_kept_unit_followed_by_a_journal_is_saved_live() {
        let note = UnitNote {
            scope: "e".into(),
            resumable: true,
            volume: None,
        };
        let mut persistence = Persistence::new(Store::in_memory().unwrap());
        let units = UnitNotes::from([("e:".to_owned(), note.clone())]);
        persistence.save_for_test(
            vec![entry("E:\\old.txt")],
            &[Checkpoint {
                volume: "e:".into(),
                root_id: 5,
                journal_id: 2,
                next_usn: 64,
                renames: Vec::new(),
            }],
            &units,
        );
        let unit = Unit {
            key: "e:".into(),
            volume: PathBuf::from("E:\\"),
            roots: vec![PathBuf::from("E:\\")],
        };
        persistence.keep(&unit, &[]);
        let mut journals = vec![VolumeJournal::new(
            PathBuf::from("E:\\"),
            compass_windows::UsnCursor {
                journal_id: 2,
                next_usn: 512,
            },
            crate::windows::volume::VolumeTree::new(PathBuf::from("E:\\"), 5),
        )];
        persistence.fail("cannot persist index updates; will retry: test".into());
        persistence.failing.as_mut().unwrap().retry_at = Instant::now();
        let shared = loading();
        shared
            .write()
            .unwrap()
            .publish_cached(SearchIndex::new(vec![entry("E:\\new.txt")]));
        persistence.retry_snapshot(&shared, &mut journals, |_, _| units.clone());
        assert!(!persistence.dirty());
        assert!(!persistence.is_kept("e:"));
        let saved = persistence.saved().unwrap();
        assert_eq!(saved.checkpoints[0].next_usn, 512);
        let paths: Vec<String> = persistence
            .store()
            .unwrap()
            .load_entries()
            .unwrap()
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        assert_eq!(paths, ["E:\\new.txt"]);
    }

    /// Notes saved before the volume's identity was kept (issue #39) read as
    /// "not known", so an upgrade needs no rebuild; one with it keeps it,
    /// and none is written for a volume that has none.
    #[test]
    fn a_unit_note_without_a_volume_identity_reads_as_unknown() {
        let old: UnitNotes =
            serde_json::from_str(r#"{"e:":{"scope":"format 3","resumable":true}}"#).unwrap();
        assert_eq!(
            old["e:"],
            UnitNote {
                scope: "format 3".into(),
                resumable: true,
                volume: None,
            }
        );
        assert_eq!(
            encode_units(&old),
            r#"{"e:":{"scope":"format 3","resumable":true}}"#
        );
        let mut known = old.clone();
        known.get_mut("e:").unwrap().volume = Some(Fingerprint {
            guid: "\\\\?\\Volume{e}\\".into(),
            serial: 7,
        });
        let back: UnitNotes = serde_json::from_str(&encode_units(&known)).unwrap();
        assert_eq!(back, known);
    }

    /// A volume parked when it goes away leaves the store for a file of its
    /// own, is found again by its unit and journal, and comes back whole,
    /// with its note, when it is unparked; the file is then gone.
    #[test]
    fn a_parked_unit_leaves_the_store_and_comes_back_with_its_note() {
        let temp = TempDir::new();
        let mut persistence = Persistence::at(temp.0.join("index.db"));
        let index = SearchIndex::new(vec![entry("C:\\a.txt"), entry("D:\\w\\b.txt")]);
        let names = |visit: &mut NameVisitor<'_>| visit(10, 5, "w", true);
        let image = |volume: &str, journal_id| VolumeImage {
            checkpoint: Checkpoint {
                volume: volume.into(),
                root_id: 5,
                journal_id,
                next_usn: 64,
                renames: Vec::new(),
            },
            names: &names,
        };
        // Who the volume was goes with it (issue #39).
        let note = UnitNote {
            scope: "d".into(),
            resumable: true,
            volume: Some(Fingerprint {
                guid: "\\\\?\\Volume{0000000d-0000-0000-0000-000000000000}\\".into(),
                serial: 0xd,
            }),
        };
        let units = UnitNotes::from([
            ("c:".to_owned(), note.clone()),
            ("d:".to_owned(), note.clone()),
        ]);
        persistence
            .store()
            .unwrap()
            .save_index(
                &index,
                &[image("c:", 1), image("d:", 2)],
                &[(UNITS, &encode_units(&units))],
            )
            .unwrap();
        assert!(persistence.saved().is_some());

        let roots = [PathBuf::from("D:\\")];
        assert!(persistence.park_unit("d:", &roots, &note, 1_800_000_000));
        let stored = |persistence: &mut Persistence| -> Vec<String> {
            let store = persistence.store().unwrap();
            store
                .load_entries()
                .unwrap()
                .into_iter()
                .map(|e| e.path)
                .collect()
        };
        assert_eq!(stored(&mut persistence), ["C:\\a.txt"]);
        assert_eq!(persistence.saved().unwrap().units.len(), 1);
        let fingerprint = note.volume.as_ref();
        let now = 1_800_000_000;
        let other = Fingerprint {
            guid: "\\\\?\\Volume{0000000e-0000-0000-0000-000000000000}\\".into(),
            serial: 0xe,
        };
        // Found by its fingerprint from any letter (issue #39); not by its
        // letter and journal alone, which only a file parked before
        // fingerprints were kept is found by.
        assert!(persistence.find_parked("d:", 2, None, now).is_none());
        assert!(persistence
            .find_parked("d:", 2, Some(&other), now)
            .is_none());
        assert!(persistence.find_parked("f:", 9, fingerprint, now).is_some());
        let parked = persistence
            .find_parked("d:", 2, fingerprint, now)
            .expect("parked");
        assert_eq!(parked.note, note);
        assert_eq!(parked.departed_unix, 1_800_000_000);
        assert_eq!(parked.checkpoint.next_usn, 64);

        persistence.unpark(&parked, &roots, "d:", &note).unwrap();
        // Kept until the resume is accepted, which deletes it.
        assert!(parked.path.exists());
        parked::remove(&parked.path);
        assert_eq!(stored(&mut persistence), ["C:\\a.txt", "D:\\w\\b.txt"]);
        let saved = persistence.saved().unwrap();
        assert_eq!(saved.units.get("d:"), Some(&note));
        assert!(saved.checkpoints.iter().any(|saved| saved.volume == "d:"));
        let mut back = Vec::new();
        persistence
            .entries_under(&roots, |entry| {
                back.push(entry.path);
                true
            })
            .unwrap();
        assert_eq!(back, ["D:\\w\\b.txt"]);

        // Parked again, then back on F: (issue #39): under F:'s paths and
        // key, with the note given, in place of what F: held.
        assert!(persistence.park_unit("d:", &roots, &note, now));
        let parked = persistence.find_parked("f:", 9, fingerprint, now).unwrap();
        let on_f = UnitNote {
            scope: "f".into(),
            ..note.clone()
        };
        persistence
            .unpark(&parked, &[PathBuf::from("F:\\")], "f:", &on_f)
            .unwrap();
        assert_eq!(stored(&mut persistence), ["C:\\a.txt", "F:\\w\\b.txt"]);
        let saved = persistence.saved().unwrap();
        assert_eq!(saved.units.get("f:"), Some(&on_f));
        assert!(!saved.units.contains_key("d:"));
        let volumes: Vec<&str> = saved
            .checkpoints
            .iter()
            .map(|c| c.volume.as_str())
            .collect();
        assert_eq!(volumes, ["c:", "f:"]);

        // Two files of one volume (one left from when it was parked from
        // D:, say) say nothing: neither is found.
        assert!(persistence.park_unit("f:", &[PathBuf::from("F:\\")], &on_f, now));
        let folder = persistence.parked_folder().unwrap();
        let first = persistence.find_parked("f:", 7, fingerprint, now).unwrap();
        let older = folder.join(parked::file_name("d:", 2));
        std::fs::copy(&first.path, &older).unwrap();
        assert!(persistence.find_parked("f:", 7, fingerprint, now).is_none());
        // Parked anew, it replaces what was parked of it before.
        persistence
            .unpark(&first, &[PathBuf::from("F:\\")], "f:", &on_f)
            .unwrap();
        assert!(persistence.park_unit("f:", &[PathBuf::from("F:\\")], &on_f, now));
        let left = parked::list(&folder);
        assert_eq!(left.len(), 1);
        assert_ne!(left[0].path, older);

        // A failing store parks nothing, but still forgets the unit.
        assert!(persistence
            .unpark(&left[0], &[PathBuf::from("F:\\")], "f:", &on_f)
            .is_ok());
        parked::remove(&left[0].path);
        persistence.fail("test".into());
        assert!(!persistence.park_unit("f:", &roots, &note, now));
        assert!(persistence.find_parked("f:", 7, fingerprint, now).is_none());
    }

    /// A saved unit that is not indexed any more is not in the index the
    /// start publishes, and leaves the store, so no rebuild is needed to
    /// drop it (issue #97). Here it could not be parked: it may not be
    /// resumed. One sharing paths with a unit indexed now waits for the
    /// rebuild.
    #[test]
    fn a_unit_not_indexed_any_more_is_never_published() {
        let temp = TempDir::new();
        let path = temp.0.join("index.db");
        let index = SearchIndex::new(vec![
            entry("C:\\a.txt"),
            entry("C:\\mnt\\vol\\c.txt"),
            entry("Z:\\w\\b.txt"),
        ]);
        let names = |visit: &mut NameVisitor<'_>| visit(10, 5, "w", true);
        let image = |volume: &str| VolumeImage {
            checkpoint: Checkpoint {
                volume: volume.into(),
                root_id: 5,
                journal_id: 1,
                next_usn: 64,
                renames: Vec::new(),
            },
            names: &names,
        };
        let note = |resumable| UnitNote {
            scope: "test".into(),
            resumable,
            volume: None,
        };
        let units = UnitNotes::from([
            ("c:".to_owned(), note(true)),
            ("c:/mnt/vol".to_owned(), note(false)),
            ("z:".to_owned(), note(false)),
        ]);
        Persistence::at(path.clone())
            .store()
            .unwrap()
            .save_index(
                &index,
                &[image("c:"), image("z:")],
                &[(UNITS, &encode_units(&units))],
            )
            .unwrap();
        let indexed = [Unit {
            key: "c:".into(),
            volume: PathBuf::from("C:\\"),
            roots: vec![PathBuf::from("C:\\")],
        }];

        let shared = loading();
        let mut persistence = Persistence::at(path.clone());
        let resuming = BTreeSet::from(["c:".to_owned()]);
        assert!(persistence.load_into(&shared, &indexed, &mut resuming.clone(), |_| true, || true));
        let published = |shared: &SharedState| -> Vec<String> {
            let state = shared.read().unwrap();
            let mut paths: Vec<String> = read_index(&state.index_cell())
                .active_entries()
                .map(|entry| entry.path)
                .collect();
            paths.sort();
            paths
        };
        assert_eq!(published(&shared), ["C:\\a.txt", "C:\\mnt\\vol\\c.txt"]);
        let saved = persistence.saved().unwrap();
        assert_eq!(saved.units.keys().collect::<Vec<_>>(), ["c:", "c:/mnt/vol"]);
        assert_eq!(
            saved
                .checkpoints
                .iter()
                .map(|saved| saved.volume.as_str())
                .collect::<Vec<_>>(),
            ["c:"]
        );

        // The next start loads it without them from the store.
        drop(persistence);
        let again = loading();
        assert!(Persistence::at(path.clone()).load_into(
            &again,
            &indexed,
            &mut resuming.clone(),
            |_| true,
            || true
        ));
        assert_eq!(published(&again), ["C:\\a.txt", "C:\\mnt\\vol\\c.txt"]);

        // Its drive changed while the cache was read: nothing of it, and it
        // is not resumed (issue #39).
        let changed = loading();
        let mut asked = resuming.clone();
        assert!(Persistence::at(path.clone()).load_into(
            &changed,
            &indexed,
            &mut asked,
            |_| false,
            || true
        ));
        assert_eq!(published(&changed), Vec::<String>::new());
        assert!(asked.is_empty());

        // Indexed but not resumed: nothing of it either (issue #39).
        let scanned = loading();
        assert!(Persistence::at(path).load_into(
            &scanned,
            &indexed,
            &mut BTreeSet::new(),
            |_| true,
            || true
        ));
        assert_eq!(published(&scanned), Vec::<String>::new());
    }

    /// Nothing is published of a unit the start does not resume (user
    /// decision, 2026-11-28, issue #39), whatever the store holds of it: it
    /// waits for its scan, and the store keeps it until then.
    #[test]
    fn nothing_is_published_of_a_unit_that_is_not_resumed() {
        let temp = TempDir::new();
        let path = temp.0.join("index.db");
        save(&path, &[entry("C:\\a.txt"), entry("Z:\\w\\b.txt")]);
        let shared = loading();
        let mut persistence = Persistence::at(path);
        assert!(persistence.load_into(
            &shared,
            &drive().0,
            &mut BTreeSet::new(),
            |_| true,
            || true
        ));
        let state = shared.read().unwrap();
        assert_eq!(read_index(&state.index_cell()).len(), 0);
        // Not loading any more, though.
        assert!(state.status().conditions.is_empty());
        drop(state);
        assert_eq!(
            persistence.store().unwrap().load_entries().unwrap().len(),
            2
        );
    }

    /// The units `drive` gives, as resumed.
    fn resumed() -> BTreeSet<String> {
        BTreeSet::from(["c:/".to_owned()])
    }

    /// `C:\` as the one unit, and a note saying it may be resumed.
    fn drive() -> (Vec<Unit>, UnitNotes) {
        let unit = Unit {
            key: "c:/".into(),
            volume: PathBuf::from("C:\\"),
            roots: vec![PathBuf::from("C:\\")],
        };
        let note = UnitNote {
            scope: "test".into(),
            resumable: true,
            volume: None,
        };
        (vec![unit], BTreeMap::from([("c:/".to_owned(), note)]))
    }

    fn loading() -> SharedState {
        Arc::new(RwLock::new(State::loading()))
    }

    fn save(path: &Path, entries: &[Entry]) {
        Store::open(path).unwrap().save_entries(entries).unwrap();
    }

    fn persist_warnings(shared: &SharedState) -> Vec<String> {
        shared.read().unwrap().status().warnings
    }

    /// The codes of the store's conditions in `shared`.
    fn store_codes(shared: &SharedState) -> Vec<String> {
        shared
            .read()
            .unwrap()
            .status()
            .conditions
            .into_iter()
            .map(|condition| condition.code)
            .filter(|code| code.starts_with("store."))
            .collect()
    }

    #[test]
    fn retries_back_off_and_a_lasting_failure_becomes_an_error() {
        assert_eq!(retry_delay(1), PERSIST_RETRY_FIRST);
        assert_eq!(retry_delay(2), PERSIST_RETRY_FIRST * 2);
        assert_eq!(retry_delay(4), PERSIST_RETRY_FIRST * 8);
        assert_eq!(
            retry_delay(5),
            PERSIST_RETRY_MAX.min(PERSIST_RETRY_FIRST * 16)
        );
        assert_eq!(retry_delay(u32::MAX), PERSIST_RETRY_MAX);
        // At least a handful of attempts before a failure becomes an error.
        let attempts_before_escalation = (1..)
            .scan(Duration::ZERO, |elapsed, attempt| {
                *elapsed += retry_delay(attempt);
                (*elapsed < PERSIST_ESCALATION).then_some(attempt)
            })
            .count();
        assert!(
            attempts_before_escalation >= 5,
            "{attempts_before_escalation}"
        );

        let shared = loading();
        let mut persistence = Persistence::new(Store::in_memory().unwrap());
        persistence.fail("cannot persist index updates; will retry: disk full".into());
        persistence.fail("cannot persist index updates; will retry: disk full".into());
        let failing = persistence.failing.as_ref().unwrap();
        assert_eq!(failing.attempts, 2);
        assert!(failing.retry_at >= Instant::now() + PERSIST_RETRY_FIRST);
        persistence.report(&mut shared.write().unwrap());
        let severity = |shared: &SharedState| {
            shared
                .read()
                .unwrap()
                .status()
                .conditions
                .iter()
                .find(|condition| condition.code == code::STORE_WRITE_FAILED)
                .map(|condition| condition.severity)
        };
        assert_eq!(severity(&shared), Some(compass_core::Severity::Warning));

        // Failing for longer than the escalation threshold: an error.
        let since = Instant::now()
            .checked_sub(PERSIST_ESCALATION + Duration::from_secs(1))
            .unwrap();
        persistence.failing.as_mut().unwrap().since = since;
        persistence.report(&mut shared.write().unwrap());
        assert_eq!(severity(&shared), Some(compass_core::Severity::Error));

        // A save that succeeds clears it.
        persistence
            .replace_all(&SearchIndex::default(), &mut [], &notes())
            .unwrap();
        persistence.report(&mut shared.write().unwrap());
        assert_eq!(severity(&shared), None);
        assert!(!persistence.dirty());
    }

    #[test]
    fn a_healthy_cache_is_published_and_clears_the_loading_condition() {
        let dir = TempDir::new();
        let path = dir.0.join("index.db");
        save(&path, &[entry("C:\\a\\one.txt"), entry("C:\\a\\two.txt")]);
        let shared = loading();
        assert_eq!(persist_warnings(&shared).len(), 1, "loading is reported");
        let mut persistence = Persistence::at(path.clone());
        assert!(persistence.load_into(&shared, &drive().0, &mut resumed(), |_| true, || true));
        let status = shared.read().unwrap().status();
        assert_eq!(status.indexed_entries, 2);
        assert!(status.warnings.is_empty(), "{:?}", status.warnings);
        assert!(!with_suffix(&path, ".bad").exists());
    }

    #[test]
    fn a_corrupt_cache_is_set_aside_and_rebuilt() {
        let dir = TempDir::new();
        let path = dir.0.join("index.db");
        let bad = with_suffix(&path, ".bad");
        std::fs::write(&path, vec![0x5a; 8192]).unwrap();
        // An earlier quarantined file is replaced, not accumulated.
        std::fs::write(&bad, b"older").unwrap();
        std::fs::write(with_suffix(&path, "-wal"), b"stale log").unwrap();

        let shared = loading();
        let mut persistence = Persistence::at(path.clone());
        assert!(persistence.load_into(&shared, &drive().0, &mut resumed(), |_| true, || true));
        let status = shared.read().unwrap().status();
        assert_eq!(status.indexed_entries, 0);
        assert_eq!(store_codes(&shared), [code::STORE_CORRUPT]);
        assert_eq!(std::fs::read(&bad).unwrap(), vec![0x5a; 8192]);

        // The new database works and is the one a later start loads. Once
        // it holds the whole index, the database is rebuilt.
        persistence
            .replace_all(
                &SearchIndex::new(vec![entry("C:\\a\\fresh.txt")]),
                &mut [],
                &notes(),
            )
            .unwrap();
        persistence.report(&mut shared.write().unwrap());
        assert!(store_codes(&shared).is_empty());
        drop(persistence);
        let reloaded = loading();
        assert!(Persistence::at(path).load_into(
            &reloaded,
            &drive().0,
            &mut resumed(),
            |_| true,
            || true
        ));
        assert_eq!(reloaded.read().unwrap().status().indexed_entries, 1);
    }

    #[test]
    fn a_cache_from_a_newer_version_is_set_aside_and_rebuilt() {
        let dir = TempDir::new();
        let path = dir.0.join("index.db");
        save(&path, &[entry("C:\\a\\from-the-future.txt")]);
        // What a downgrade finds: a schema version this build does not know.
        mark_as_newer_schema(&path);

        let shared = loading();
        let mut persistence = Persistence::at(path.clone());
        assert!(persistence.load_into(&shared, &drive().0, &mut resumed(), |_| true, || true));
        let status = shared.read().unwrap().status();
        assert_eq!(status.indexed_entries, 0);
        assert_eq!(store_codes(&shared), [code::STORE_CORRUPT]);
        assert!(with_suffix(&path, ".bad").exists());
        persistence
            .replace_all(
                &SearchIndex::new(vec![entry("C:\\a\\rebuilt.txt")]),
                &mut [],
                &notes(),
            )
            .unwrap();
    }

    /// Raise the schema version in the database header (`PRAGMA
    /// user_version` is the big-endian integer at offset 60), as a newer
    /// Compass would have.
    fn mark_as_newer_schema(path: &Path) {
        // Closing the last connection folds the write-ahead log into the
        // file and removes it.
        drop(Store::open(path).unwrap());
        assert!(!with_suffix(path, "-wal").exists());
        let mut bytes = std::fs::read(path).unwrap();
        let newer = (compass_core::SCHEMA_VERSION + 1) as u32;
        bytes[60..64].copy_from_slice(&newer.to_be_bytes());
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn a_cache_that_cannot_be_opened_for_other_reasons_is_left_alone_and_retried() {
        let dir = TempDir::new();
        // A directory in the database's place: opening fails, but not
        // because of anything a rebuild would fix.
        let path = dir.0.join("index.db");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("keep.txt"), b"untouched").unwrap();

        let shared = loading();
        let mut persistence = Persistence::at(path.clone());
        assert!(persistence.load_into(&shared, &drive().0, &mut resumed(), |_| true, || true));
        let warnings = persist_warnings(&shared);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("cannot load the cached index"));
        assert!(path.join("keep.txt").exists());
        assert!(!with_suffix(&path, ".bad").exists());
        assert!(persistence.dirty());

        // The index works from memory meanwhile.
        let mut delta = Delta::default();
        delta.upsert(entry("C:\\a\\live.txt"));
        commit_delta(&shared, &mut persistence, delta, &mut [], &[]);
        assert_eq!(shared.read().unwrap().status().indexed_entries, 1);

        // Once the obstacle is gone, the retry writes the whole index.
        std::fs::remove_dir_all(&path).unwrap();
        persistence.failing.as_mut().unwrap().retry_at = Instant::now();
        persistence.retry_snapshot(&shared, &mut [], |_, _| UnitNotes::new());
        assert!(!persistence.dirty());
        assert!(persist_warnings(&shared).is_empty());
        drop(persistence);
        let reloaded = loading();
        assert!(Persistence::at(path).load_into(
            &reloaded,
            &drive().0,
            &mut resumed(),
            |_| true,
            || true
        ));
        assert_eq!(reloaded.read().unwrap().status().indexed_entries, 1);
    }

    #[test]
    fn denied_paths_are_saved_as_recovery_state_and_keep_the_index_resumable() {
        let denied = |path: &str| {
            Condition::warning(
                code::SCAN_ACCESS_DENIED,
                format!("{path}: Access is denied"),
            )
            .with_path(path)
        };
        let dir = TempDir::new();
        let path = dir.0.join("index.db");
        let shared: SharedState = Arc::new(RwLock::new(State::new(Vec::new())));
        let (units, saved_units) = drive();
        let resumable =
            |persistence: &mut Persistence| persistence.saved().unwrap().units["c:/"].resumable;
        let mut persistence = Persistence::at(path.clone());
        persistence
            .replace_all(
                &SearchIndex::new(vec![entry("C:\\a\\one.txt")]),
                &mut [],
                &Notes {
                    units: &saved_units,
                    recovery: &[denied("C:\\a\\private")],
                    ..notes()
                },
            )
            .unwrap();
        assert_eq!(
            persistence.saved().unwrap().recovery,
            [denied("C:\\a\\private")]
        );

        // A delta that is denied a path saves it, and does not mark the
        // saved unit as not to be resumed from.
        let mut delta = Delta::default();
        delta.issue(Path::new("C:\\a\\locked"), denied("C:\\a\\locked"));
        commit_delta(&shared, &mut persistence, delta, &mut [], &units);
        assert!(resumable(&mut persistence));
        assert_eq!(
            persistence.saved().unwrap().recovery,
            [denied("C:\\a\\locked"), denied("C:\\a\\private")]
        );
        // Any other failure does.
        let mut delta = Delta::default();
        delta.issue(
            Path::new("C:\\a\\busy"),
            Condition::warning(code::SCAN_FAILED, "busy").with_path("C:\\a\\busy"),
        );
        commit_delta(&shared, &mut persistence, delta, &mut [], &units);
        assert!(!resumable(&mut persistence));
        // A path on no unit marks every unit.
        persistence
            .units
            .as_mut()
            .unwrap()
            .get_mut("c:/")
            .unwrap()
            .resumable = true;
        let mut delta = Delta::default();
        delta.issue(
            Path::new("D:\\busy"),
            Condition::warning(code::SCAN_FAILED, "busy").with_path("D:\\busy"),
        );
        commit_delta(&shared, &mut persistence, delta, &mut [], &units);
        assert!(!resumable(&mut persistence));

        // The folder's own metadata read again (a journal record about it):
        // what is in it was not, so it stays, live and saved (issue #51).
        let folder = Entry {
            is_dir: true,
            ..entry("C:\\a\\locked")
        };
        let mut delta = Delta::default();
        delta.upsert(folder.clone());
        commit_delta(&shared, &mut persistence, delta, &mut [], &units);
        assert_eq!(
            persistence.saved().unwrap().recovery,
            [denied("C:\\a\\locked"), denied("C:\\a\\private")]
        );
        assert_eq!(shared.read().unwrap().recovery(), [denied("C:\\a\\locked")]);

        // Read at last (as a retry would): the path leaves the recovery
        // state, live and saved.
        let mut delta = Delta::default();
        delta.rescanned(Path::new("C:\\a\\locked"));
        delta.upsert(folder);
        commit_delta(&shared, &mut persistence, delta, &mut [], &units);
        assert_eq!(
            persistence.saved().unwrap().recovery,
            [denied("C:\\a\\private")]
        );
        assert!(shared.read().unwrap().recovery().is_empty());
        drop(persistence);

        // What a later start restores.
        let reloaded = loading();
        let mut persistence = Persistence::at(path);
        let mut resuming = units.iter().map(|unit| unit.key.clone()).collect();
        assert!(persistence.load_into(&reloaded, &units, &mut resuming, |_| true, || true));
        assert_eq!(
            persistence.saved().unwrap().recovery,
            [denied("C:\\a\\private")]
        );
    }

    #[test]
    fn something_outstanding_on_one_unit_keeps_only_that_unit_from_being_resumed() {
        let (mut units, mut saved) = drive();
        units.push(Unit {
            key: "e:/".into(),
            volume: PathBuf::from("E:\\"),
            roots: vec![PathBuf::from("E:\\")],
        });
        saved.insert("e:/".into(), saved["c:/"].clone());
        let shared: SharedState = Arc::new(RwLock::new(State::new(Vec::new())));
        let mut persistence = Persistence::new(Store::in_memory().unwrap());
        persistence
            .replace_all(
                &SearchIndex::default(),
                &mut [],
                &Notes {
                    units: &saved,
                    ..notes()
                },
            )
            .unwrap();
        let mut delta = Delta::default();
        delta.issue(
            Path::new("E:\\busy"),
            Condition::warning(code::SCAN_FAILED, "busy").with_path("E:\\busy"),
        );
        commit_delta(&shared, &mut persistence, delta, &mut [], &units);
        let saved = persistence.saved().unwrap();
        assert!(saved.units["c:/"].resumable && !saved.units["e:/"].resumable);
    }

    #[test]
    fn a_stop_request_ends_the_load_without_publishing() {
        let dir = TempDir::new();
        let path = dir.0.join("index.db");
        let entries: Vec<Entry> = (0..10_000)
            .map(|i| entry(&format!("C:\\a\\{i}.txt")))
            .collect();
        save(&path, &entries);
        let shared = loading();
        let mut checks = 0;
        assert!(!Persistence::at(path).load_into(
            &shared,
            &drive().0,
            &mut resumed(),
            |_| true,
            || {
                checks += 1;
                false
            }
        ));
        // Stopped by the load itself, not only before publishing.
        assert_eq!(checks, 1);
        let status = shared.read().unwrap().status();
        assert_eq!(status.indexed_entries, 0);
        assert_eq!(status.warnings.len(), 1, "still loading");
    }
}
