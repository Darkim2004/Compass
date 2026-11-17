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
use super::journal::VolumeJournal;
use super::state::{IndexCell, SharedState, State, CORRUPT_ISSUE, PERSIST_ISSUE};
use super::volume::VolumeTree;
use crate::log;
use anyhow::{anyhow, Context, Result};
use compass_core::condition::code;
use compass_core::{
    store_fault, Checkpoint, Condition, NameVisitor, Recovery, SearchIndex, Store, VolumeChange,
    VolumeImage,
};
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
const RESUMABLE: &str = "resumable";
const SCOPE: &str = "scope";
const FULL_SCAN: &str = "full_scan_unix";

/// What a saved index says about itself.
pub(super) struct Notes<'a> {
    /// What was indexed and how (see `Scanner::scope_note`). A start with
    /// a different scope cannot use the saved state.
    pub(super) scope: &'a str,
    /// Whether a later start may resume from the saved state: every root
    /// is followed through a journal and nothing is outstanding that only
    /// a full scan settles (`State::needs_full_scan`).
    pub(super) resumable: bool,
    /// When the last full scan finished.
    pub(super) full_scan_unix: Option<i64>,
    /// The paths the index could not cover, to restore when resuming
    /// (`State::recovery`).
    pub(super) recovery: &'a [Condition],
}

/// The state an earlier run left in the store.
pub(super) struct Saved {
    pub(super) scope: String,
    pub(super) resumable: bool,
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
    /// Whether the store is currently marked as one to resume from, once
    /// that is known (read at start, or written by a save).
    resumable: Option<bool>,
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
            resumable: None,
        }
    }

    /// A cache in the database at `path`, opened when first used.
    pub(super) fn at(path: PathBuf) -> Self {
        Self {
            path: Some(path),
            store: None,
            failing: None,
            corrupt: None,
            resumable: None,
        }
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

    /// Open the cache and publish the index it holds, so searches have
    /// results before the first scan finishes. Returns false when
    /// `keep_going` ended the load (a stop request).
    ///
    /// Any failure publishes an empty index instead: an unusable file is
    /// set aside, and anything else is recorded as a persistence issue
    /// and retried.
    pub(super) fn load_into(
        &mut self,
        shared: &SharedState,
        keep_going: impl FnMut() -> bool,
    ) -> bool {
        let started = Instant::now();
        let index = match self.load(keep_going) {
            Ok(Some(index)) => index,
            Ok(None) => return false,
            Err(error) => {
                self.fail(format!("cannot load the cached index: {error:#}"));
                SearchIndex::default()
            }
        };
        log::info(&format!(
            "loaded {} cached entries in {:.1?}",
            index.len(),
            started.elapsed()
        ));
        if let Ok(mut state) = shared.write() {
            state.publish_cached(index);
            self.report(&mut state);
        }
        true
    }

    /// `Ok(None)` when cancelled.
    fn load(&mut self, keep_going: impl FnMut() -> bool) -> Result<Option<SearchIndex>> {
        let loaded = self.store()?.load_index_while(keep_going);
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
    fn store(&mut self) -> Result<&mut Store> {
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
    /// open a new, empty one.
    fn replace_faulty_store(&mut self, error: &anyhow::Error) -> Result<()> {
        // Closed first: an open file cannot be renamed.
        self.store = None;
        let path = self
            .path
            .as_deref()
            .ok_or_else(|| anyhow!("the index store is not available"))?;
        self.corrupt = Some(quarantine(path, error)?);
        self.store = Some(Store::open(path).context("create a new index database")?);
        Ok(())
    }

    /// Make the store hold `index` (the index the journals follow their
    /// volumes in) and each journal's volume as it is now,
    /// writing only what differs from what it holds. The save is repeated
    /// against a new database if the old one turns out to be unusable.
    pub(super) fn replace_all(
        &mut self,
        index: &SearchIndex,
        journals: &mut [VolumeJournal],
        notes: &Notes<'_>,
    ) -> Result<()> {
        let resumable;
        let corrupt_before = self.corrupt.is_some();
        let result = {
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
            resumable = notes.resumable && !volumes.is_empty();
            let mut meta = vec![
                (SCOPE, notes.scope),
                (RESUMABLE, if resumable { "1" } else { "0" }),
            ];
            if let Some(full_scan) = &full_scan {
                meta.push((FULL_SCAN, full_scan));
            }
            let recovery = notes.recovery;
            let mut result = self
                .store()
                .and_then(|store| store.save_index_with_recovery(index, &volumes, &meta, recovery));
            if let Err(error) = &result {
                if store_fault(error).is_some() {
                    result = self
                        .replace_faulty_store(error)
                        .and_then(|()| self.store())
                        .and_then(|store| {
                            store.save_index_with_recovery(index, &volumes, &meta, recovery)
                        });
                }
            }
            result
        };
        match &result {
            Ok(()) => {
                for journal in journals {
                    journal.saved_whole();
                }
                self.resumable = Some(resumable);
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

    /// What an earlier run left in the store, if it can be read and the
    /// store is in step with the index just loaded from it.
    pub(super) fn saved(&mut self) -> Option<Saved> {
        if self.dirty() {
            return None;
        }
        let store = self.store().ok()?;
        let saved = Saved {
            scope: store.meta(SCOPE).ok()??,
            resumable: store.meta(RESUMABLE).ok()?.as_deref() == Some("1"),
            full_scan_unix: store
                .meta(FULL_SCAN)
                .ok()?
                .and_then(|time| time.parse().ok()),
            checkpoints: store.checkpoints().ok()?,
            recovery: store.recovery().ok()?,
        };
        self.resumable = Some(saved.resumable);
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
    pub(super) fn retry_snapshot(
        &mut self,
        shared: &SharedState,
        journals: &mut [VolumeJournal],
        scope: &str,
        every_root_journaled: bool,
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
                let notes = Notes {
                    scope,
                    resumable: every_root_journaled
                        && !state.needs_full_scan()
                        && !journals.iter().any(VolumeJournal::has_unresolved),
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
/// A delta that leaves something outstanding (an unreadable path, a record
/// that could not be placed) marks the saved state, in that same
/// transaction, as not to be resumed from: the index may be missing a
/// change that only a scan would find. Once nothing is outstanding any more
/// (the path was indexed or removed after all) the mark is lifted again,
/// provided `every_root_journaled`. Lifting it is a separate, later write:
/// an interruption in between only costs the next start a scan.
pub(super) fn commit_delta(
    shared: &SharedState,
    persistence: &mut Persistence,
    delta: Delta,
    journals: &mut [VolumeJournal],
    every_root_journaled: bool,
) {
    let unchanged = delta.is_empty();
    if unchanged && !journals.iter().any(|journal| journal.unsaved()) {
        return;
    }
    let delta = delta.finish();
    if !persistence.dirty() {
        // Paths denied to the service are saved as recovery state instead:
        // they do not keep the saved index from being resumed (issue #49).
        let (recovery, others): (Vec<&Condition>, Vec<&Condition>) =
            delta.path_issues.values().partition(|condition| {
                condition.code == code::SCAN_ACCESS_DENIED && condition.path.is_some()
            });
        let recovery: Vec<Condition> = recovery.into_iter().cloned().collect();
        let outstanding =
            !others.is_empty() || journals.iter().any(|journal| journal.has_unresolved());
        let meta: &[(&str, &str)] = if outstanding {
            &[(RESUMABLE, "0")]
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
        if applied.is_ok() && outstanding {
            persistence.resumable = Some(false);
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
    if every_root_journaled && !persistence.dirty() && persistence.resumable == Some(false) {
        let settled = !journals.iter().any(|journal| journal.has_unresolved())
            && shared.read().is_ok_and(|state| !state.needs_full_scan());
        if settled
            && persistence
                .store()
                .and_then(|store| store.set_meta(RESUMABLE, "1"))
                .is_ok()
        {
            persistence.resumable = Some(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::entry;
    use crate::windows::state::State;
    use crate::windows::test_support::TempDir;
    use compass_core::Entry;
    use std::sync::{Arc, RwLock};

    const NOTES: Notes<'static> = Notes {
        scope: "test",
        resumable: false,
        full_scan_unix: None,
        recovery: &[],
    };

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
            .replace_all(&SearchIndex::default(), &mut [], &NOTES)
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
        assert!(persistence.load_into(&shared, || true));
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
        assert!(persistence.load_into(&shared, || true));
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
                &NOTES,
            )
            .unwrap();
        persistence.report(&mut shared.write().unwrap());
        assert!(store_codes(&shared).is_empty());
        drop(persistence);
        let reloaded = loading();
        assert!(Persistence::at(path).load_into(&reloaded, || true));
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
        assert!(persistence.load_into(&shared, || true));
        let status = shared.read().unwrap().status();
        assert_eq!(status.indexed_entries, 0);
        assert_eq!(store_codes(&shared), [code::STORE_CORRUPT]);
        assert!(with_suffix(&path, ".bad").exists());
        persistence
            .replace_all(
                &SearchIndex::new(vec![entry("C:\\a\\rebuilt.txt")]),
                &mut [],
                &NOTES,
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
        assert!(persistence.load_into(&shared, || true));
        let warnings = persist_warnings(&shared);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("cannot load the cached index"));
        assert!(path.join("keep.txt").exists());
        assert!(!with_suffix(&path, ".bad").exists());
        assert!(persistence.dirty());

        // The index works from memory meanwhile.
        let mut delta = Delta::default();
        delta.upsert(entry("C:\\a\\live.txt"));
        commit_delta(&shared, &mut persistence, delta, &mut [], false);
        assert_eq!(shared.read().unwrap().status().indexed_entries, 1);

        // Once the obstacle is gone, the retry writes the whole index.
        std::fs::remove_dir_all(&path).unwrap();
        persistence.failing.as_mut().unwrap().retry_at = Instant::now();
        persistence.retry_snapshot(&shared, &mut [], "test", false);
        assert!(!persistence.dirty());
        assert!(persist_warnings(&shared).is_empty());
        drop(persistence);
        let reloaded = loading();
        assert!(Persistence::at(path).load_into(&reloaded, || true));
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
        let mut persistence = Persistence::at(path.clone());
        persistence
            .replace_all(
                &SearchIndex::new(vec![entry("C:\\a\\one.txt")]),
                &mut [],
                &Notes {
                    recovery: &[denied("C:\\a\\private")],
                    ..NOTES
                },
            )
            .unwrap();
        assert_eq!(
            persistence.saved().unwrap().recovery,
            [denied("C:\\a\\private")]
        );

        // A delta that is denied a path saves it, and does not mark the
        // saved index as not to be resumed from.
        persistence.resumable = Some(true);
        let mut delta = Delta::default();
        delta.issue(Path::new("C:\\a\\locked"), denied("C:\\a\\locked"));
        commit_delta(&shared, &mut persistence, delta, &mut [], false);
        assert_eq!(persistence.resumable, Some(true));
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
        commit_delta(&shared, &mut persistence, delta, &mut [], false);
        assert_eq!(persistence.resumable, Some(false));

        // The folder's own metadata read again (a journal record about it):
        // what is in it was not, so it stays, live and saved (issue #51).
        let folder = Entry {
            is_dir: true,
            ..entry("C:\\a\\locked")
        };
        let mut delta = Delta::default();
        delta.upsert(folder.clone());
        commit_delta(&shared, &mut persistence, delta, &mut [], false);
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
        commit_delta(&shared, &mut persistence, delta, &mut [], false);
        assert_eq!(
            persistence.saved().unwrap().recovery,
            [denied("C:\\a\\private")]
        );
        assert!(shared.read().unwrap().recovery().is_empty());
        drop(persistence);

        // What a later start restores.
        let reloaded = loading();
        let mut persistence = Persistence::at(path);
        assert!(persistence.load_into(&reloaded, || true));
        assert_eq!(
            persistence.saved().unwrap().recovery,
            [denied("C:\\a\\private")]
        );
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
        assert!(!Persistence::at(path).load_into(&shared, || false));
        let status = shared.read().unwrap().status();
        assert_eq!(status.indexed_entries, 0);
        assert_eq!(status.warnings.len(), 1, "still loading");
    }
}
