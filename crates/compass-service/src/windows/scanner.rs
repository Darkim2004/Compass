//! The indexing worker: full scans, journal polling and watcher updates.

use super::delta::{rescan_into, Delta};
use super::journal::{record_journal_counts, replay_journals, VolumeJournal};
use super::persistence::{commit_delta, Persistence};
use super::scope::{identity, path_eq, path_is_under, OwnedScope, Scope};
use super::seed::scan_all;
use super::state::{IndexCell, SharedState, JOURNAL_READ_ISSUE, REPLAY_ISSUE};
use super::watch::{watch_targets, WatchSet, WatchSignal};
use crate::log;
use anyhow::{Context, Result};
use compass_core::condition::code;
use compass_core::Condition;
use compass_windows::{
    file_reference_number, query_usn_cursor, query_usn_journal, unreadable, volume_root, UsnCursor,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

/// How often the worker asks whether a full scan is due; see
/// `Scanner::periodic_scan_is_due`.
const RESCAN_INTERVAL: Duration = Duration::from_secs(15 * 60);
const JOURNAL_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Upper bound on journal buffers (1 MiB each) drained per poll, so stop
/// requests, rebuilds and watcher events are still serviced during bursts.
const MAX_JOURNAL_READS_PER_POLL: usize = 64;

pub(super) type ScanSignal = mpsc::Sender<ScanTrigger>;

#[derive(Debug)]
pub(super) enum ScanTrigger {
    Full,
}

#[allow(clippy::too_many_arguments)] // Hands the worker its channels and configuration.
pub(super) fn start_scanner(
    shared: SharedState,
    persistence: Persistence,
    scan_rx: mpsc::Receiver<ScanTrigger>,
    roots: Vec<PathBuf>,
    exclusions: Vec<PathBuf>,
    data_directory: PathBuf,
    ntfs_enabled: bool,
    stop: Arc<AtomicBool>,
) -> Result<thread::JoinHandle<()>> {
    let (mut watches, watch_rx) = WatchSet::new(data_directory.clone())?;
    // Watch before the first scan so changes during it are not missed.
    // Journaled volumes need no watch: replay starts at a cursor taken
    // before their enumeration.
    let initial_targets: Vec<PathBuf> = roots
        .iter()
        .filter(|root| {
            !ntfs_enabled
                || volume_root(root)
                    .and_then(|volume| query_usn_cursor(&volume))
                    .is_err()
        })
        .cloned()
        .collect();
    watches.sync(&initial_targets, &shared);
    let thread = thread::Builder::new()
        .name("compass-scanner".into())
        .spawn(move || {
            // Earlier versions kept the journal positions in this file;
            // they are saved with the index now.
            let _ = std::fs::remove_file(data_directory.join("usn-cursors.json"));
            // First of all, serve what the previous run left in the cache.
            let mut persistence = persistence;
            let stop_requested = Arc::clone(&stop);
            if !persistence.load_into(&shared, || !stop_requested.load(Ordering::SeqCst)) {
                return;
            }
            let coverage = OwnedScope {
                roots,
                exclusions,
                stop,
            };
            let mut scanner = Scanner {
                scope_note: scope_note(&coverage, ntfs_enabled),
                shared,
                persistence,
                coverage,
                data_directory,
                ntfs_enabled,
                watches,
                scan_rx,
                watch_rx,
                unreadable: UnreadableRetry::default(),
            };
            // Then carry on from where the previous run stopped, if the
            // cache allows it; otherwise scan.
            let journals = scanner.resume();
            if scanner.stopping() {
                return;
            }
            scanner_loop(scanner, journals);
        })
        .context("start scan worker")?;
    Ok(thread)
}

struct Scanner {
    shared: SharedState,
    persistence: Persistence,
    coverage: OwnedScope,
    data_directory: PathBuf,
    ntfs_enabled: bool,
    watches: WatchSet,
    scan_rx: mpsc::Receiver<ScanTrigger>,
    watch_rx: mpsc::Receiver<WatchSignal>,
    /// What is indexed and how, as saved with the index; see `scope_note`.
    scope_note: String,
    /// When to reconcile a gap made only of denied access.
    unreadable: UnreadableRetry,
}

/// When to read again each path that could not be read because access was
/// denied (issue #49). A full scan cannot read them either until someone
/// changes the permissions, and it reads the whole volume, so instead the
/// scanner rescans just those paths: the first time an hour after it saw
/// them (the permissions may have been fixed meanwhile), then once a day
/// while they stay unreadable.
#[derive(Default)]
struct UnreadableRetry {
    /// When each path is next due, by path identity key.
    paths: HashMap<String, Instant>,
}

const UNREADABLE_FIRST_RETRY: Duration = Duration::from_secs(60 * 60);
const UNREADABLE_LATER_RETRIES: Duration = Duration::from_secs(24 * 60 * 60);

impl UnreadableRetry {
    /// The paths of `unreadable` (key, path) whose retry is due at `now`.
    /// A path seen for the first time is scheduled, and one no longer
    /// unreadable is forgotten.
    fn due(&mut self, unreadable: &[(String, String)], now: Instant) -> Vec<(String, String)> {
        self.paths
            .retain(|key, _| unreadable.iter().any(|(known, _)| known == key));
        unreadable
            .iter()
            .filter(|(key, _)| {
                let at = self
                    .paths
                    .entry(key.clone())
                    .or_insert(now + UNREADABLE_FIRST_RETRY);
                now >= *at
            })
            .cloned()
            .collect()
    }

    /// `key` was retried at `now`; `still` if it is still unreadable.
    fn retried(&mut self, key: &str, still: bool, now: Instant) {
        if !still {
            self.paths.remove(key);
        } else if let Some(at) = self.paths.get_mut(key) {
            *at = now + UNREADABLE_LATER_RETRIES;
        }
    }
}

/// Bumped when a change to indexing means a saved index must not be
/// resumed by the new version (it is then rebuilt by a scan).
///
/// 2: replay no longer indexes NTFS's own files under `$Extend` (issue #1),
/// and a saved index may still hold some that no record will remove.
const RESUME_FORMAT: u32 = 2;

/// A description of what is indexed and how: the roots, the exclusions and
/// the backend. A start may only resume from a saved index whose note is
/// the same, since otherwise entries would be missing or left over.
fn scope_note(coverage: &OwnedScope, ntfs_enabled: bool) -> String {
    let list = |paths: &[PathBuf]| {
        let mut keys: Vec<String> = paths.iter().map(|path| identity(path)).collect();
        keys.sort();
        keys.join("\n")
    };
    format!(
        "format {RESUME_FORMAT}\nntfs {ntfs_enabled}\nroots\n{}\nexclusions\n{}",
        list(&coverage.roots),
        list(&coverage.exclusions)
    )
}

impl Scanner {
    fn stopping(&self) -> bool {
        self.coverage.scope().cancelled()
    }

    /// Whether every root is followed through one of `journals`.
    fn every_root_journaled(&self, journals: &[VolumeJournal]) -> bool {
        !journals.is_empty()
            && watch_targets(&self.coverage.roots, journals, self.ntfs_enabled).is_empty()
    }

    /// Carry on from the state the previous run saved, instead of scanning:
    /// the cached index is already loaded, and each volume's saved tree and
    /// journal position let the journal be replayed from where that run
    /// stopped, which brings in everything that changed since, including
    /// while no host was running. Returns the journals to replay, or
    /// `None` when a full scan is needed (see `saved_journals`).
    fn resume(&mut self) -> Option<Vec<VolumeJournal>> {
        if !self.ntfs_enabled {
            return None;
        }
        let started = Instant::now();
        let Ok(index) = self.shared.read().map(|state| state.index_cell()) else {
            return None;
        };
        let saved = saved_journals(
            &mut self.persistence,
            &index,
            &self.coverage,
            &self.scope_note,
        );
        let Resumed {
            journals,
            last_full_scan,
            recovery,
        } = match saved {
            Ok(saved) => saved,
            Err(Some(reason)) => {
                log::info(&format!("not resuming from the saved index: {reason}"));
                return None;
            }
            // Nothing saved, or stopping.
            Err(None) => return None,
        };
        log::info(&format!(
            "resumed from the saved index in {:.1?}; replaying the changes since",
            started.elapsed()
        ));
        self.watches.sync(&[], &self.shared);
        if let Ok(mut state) = self.shared.write() {
            state.resume(last_full_scan, recovery);
        }
        Some(journals)
    }

    /// `None` when the scan was cancelled by a stop request.
    fn full_scan(&mut self, reason: Option<String>) -> Option<Vec<VolumeJournal>> {
        let journals = scan_all(
            &self.shared,
            &mut self.persistence,
            &self.coverage.scope(),
            &self.scope_note,
            self.ntfs_enabled,
            reason,
        )?;
        let targets = watch_targets(&self.coverage.roots, &journals, self.ntfs_enabled);
        self.watches.sync(&targets, &self.shared);
        Some(journals)
    }

    /// Whether the periodic full scan should run. It is the only thing
    /// that notices changes on roots no journal covers when a notification
    /// is lost, and the only thing that settles outstanding conditions (a
    /// journal record that could not be placed, a path that failed to be
    /// read, a failed watch). When every root is followed through its
    /// journal and nothing is outstanding it would find nothing new, at the
    /// price of reading the whole volume again and holding back live
    /// updates meanwhile, so it is skipped. Paths denied to the service are
    /// not a reason: `retry_unreadable` reads them again on their own.
    fn periodic_scan_is_due(&self, journals: &[VolumeJournal]) -> bool {
        let uncovered =
            !watch_targets(&self.coverage.roots, journals, self.ntfs_enabled).is_empty();
        uncovered
            || self
                .shared
                .read()
                .map_or(true, |state| state.needs_full_scan())
    }

    /// Rescan the paths that could not be read because access was denied
    /// whose retry is due (`UnreadableRetry`), and only those, as an
    /// incremental update. A path that can be read now is indexed and its
    /// condition, live and saved, goes; one that cannot is tried again a
    /// day later.
    fn retry_unreadable(&mut self, journals: &[VolumeJournal]) {
        let now = Instant::now();
        let unreadable = match self.shared.read() {
            Ok(state) => state.unreadable_paths(),
            Err(_) => return,
        };
        let due = self.unreadable.due(&unreadable, now);
        if due.is_empty() {
            return;
        }
        log::info(&format!(
            "reading again {} paths that could not be read",
            due.len()
        ));
        let scope = self.coverage.scope();
        let mut delta = Delta::default();
        for (_, path) in &due {
            if scope.cancelled() {
                return;
            }
            // Not removed first: nothing under it was read, and what the
            // journal placed there meanwhile is current.
            rescan_into(Path::new(path), &scope, &mut delta);
        }
        let every_root_journaled = self.every_root_journaled(journals);
        commit_delta(
            &self.shared,
            &mut self.persistence,
            delta,
            &mut [],
            every_root_journaled,
        );
        let still: HashSet<String> = match self.shared.read() {
            Ok(state) => state
                .unreadable_paths()
                .into_iter()
                .map(|(key, _)| key)
                .collect(),
            Err(_) => return,
        };
        for (key, _) in due {
            self.unreadable.retried(&key, still.contains(&key), now);
        }
    }

    /// Drain the journals in bounded steps, committing each buffer with the
    /// position it reached. Returns whether records remain to be read (the
    /// bound was hit). An error means a journal could not be read and a
    /// rescan is needed.
    fn drain_journals(&mut self, journals: &mut [VolumeJournal]) -> Result<bool> {
        let every_root_journaled = self.every_root_journaled(journals);
        let scope = self.coverage.scope();
        let mut more = true;
        for _ in 0..MAX_JOURNAL_READS_PER_POLL {
            if scope.cancelled() {
                break;
            }
            // Read each step: a step may have read a denied folder again.
            let denied: HashSet<String> = match self.shared.read() {
                Ok(state) => state
                    .unreadable_paths()
                    .into_iter()
                    .map(|(key, _)| key)
                    .collect(),
                Err(_) => HashSet::new(),
            };
            let (delta, moved) = replay_journals(journals, &scope, &denied)?;
            commit_delta(
                &self.shared,
                &mut self.persistence,
                delta,
                journals,
                every_root_journaled,
            );
            if !moved {
                more = false;
                break;
            }
        }
        record_journal_counts(&self.shared, journals);
        if !more {
            // Caught up with everything written before this poll.
            if let Ok(mut state) = self.shared.write() {
                state.set_issue(REPLAY_ISSUE, None);
            }
        }
        Ok(more)
    }
}

/// The journals to carry on from, rebuilt from what the store holds, with
/// the time of the last full scan. Each volume's saved file names are
/// noted in `index`, the index loaded from the same store. An error is why the saved state cannot
/// be resumed (`None` when there is none to speak of, or when stopping).
///
/// What a start resumes from: the journals to carry on with, when the
/// saved index was last fully scanned, and its recovery state.
struct Resumed {
    journals: Vec<VolumeJournal>,
    last_full_scan: Option<i64>,
    recovery: Vec<Condition>,
}

/// Resuming is only sound when the saved state says it is (see
/// `persistence::Notes`), when it covers exactly what is to be indexed
/// now, and when every volume's journal still holds every record since the
/// saved position. Anything else, including any failure on the way, means a
/// scan.
fn saved_journals(
    persistence: &mut Persistence,
    index: &IndexCell,
    coverage: &OwnedScope,
    scope_note: &str,
) -> std::result::Result<Resumed, Option<&'static str>> {
    let saved = persistence.saved().ok_or(None)?;
    if !saved.resumable {
        return Err(Some("it was not left complete"));
    }
    if saved.scope != scope_note {
        return Err(Some("the roots, exclusions or version changed"));
    }
    let mut volumes: Vec<PathBuf> = Vec::new();
    for root in &coverage.roots {
        let volume = volume_root(root).map_err(|_| Some("a root is not on a local volume"))?;
        if !volumes.iter().any(|known| path_eq(known, &volume)) {
            volumes.push(volume);
        }
    }
    let mut journals = Vec::new();
    for volume in volumes {
        let key = VolumeJournal::volume_key(&volume);
        let checkpoint = saved
            .checkpoints
            .iter()
            .find(|saved| saved.volume == key)
            .ok_or(Some("a volume has no saved journal position"))?;
        let cursor = UsnCursor {
            journal_id: checkpoint.journal_id,
            next_usn: checkpoint.next_usn,
        };
        let journal =
            query_usn_journal(&volume).map_err(|_| Some("a change journal cannot be read"))?;
        if !journal.continues(&cursor) {
            return Err(Some(
                "a change journal was replaced, or no longer holds every change since the save",
            ));
        }
        if file_reference_number(&volume).ok() != Some(checkpoint.root_id) {
            return Err(Some("a volume is not the one that was indexed"));
        }
        let tree = persistence
            .load_tree(checkpoint, Arc::clone(index), volume.clone(), || {
                !coverage.scope().cancelled()
            })
            .map_err(|_| Some("the saved file names cannot be read"))?
            // Stopping.
            .ok_or(None)?;
        journals.push(VolumeJournal::resumed(volume, cursor, tree));
    }
    if journals.is_empty() || !watch_targets(&coverage.roots, &journals, true).is_empty() {
        return Err(Some("a root is not covered by a change journal"));
    }
    Ok(Resumed {
        journals,
        last_full_scan: saved.full_scan_unix,
        recovery: saved.recovery,
    })
}

/// Run the worker. `resumed` holds the journals to carry on from when the
/// saved index could be resumed; without them the first thing is a scan.
fn scanner_loop(mut scanner: Scanner, resumed: Option<Vec<VolumeJournal>>) {
    let mut next_periodic = Instant::now() + RESCAN_INTERVAL;
    let mut next_journal_poll = Instant::now();
    let mut startup_scan = resumed.is_none();
    let mut journals = resumed.unwrap_or_default();
    // While a journal has more to give than one poll reads, do not wait.
    let mut catching_up = !journals.is_empty();
    loop {
        if scanner.stopping() {
            return;
        }
        let mut full_scan = std::mem::take(&mut startup_scan);
        let mut rescan_reasons = Vec::new();
        let mut changed_paths = Vec::new();
        let wait = if full_scan || catching_up {
            Duration::ZERO
        } else {
            Duration::from_millis(200)
        };
        match scanner.scan_rx.recv_timeout(wait) {
            Ok(ScanTrigger::Full) => full_scan = true,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        while matches!(scanner.scan_rx.try_recv(), Ok(ScanTrigger::Full)) {
            full_scan = true;
        }
        for signal in scanner.watch_rx.try_iter() {
            match signal {
                WatchSignal::Paths(paths) => changed_paths.extend(paths),
                WatchSignal::Rescan(reason) => {
                    full_scan = true;
                    rescan_reasons.push(reason);
                }
            }
        }
        // Events queued before a root was unwatched (for example once its
        // journal became available) are covered by the journal instead.
        changed_paths.retain(|path| {
            !path_is_under(path, &scanner.data_directory) && scanner.watches.covers(path)
        });
        if Instant::now() >= next_periodic {
            next_periodic = Instant::now() + RESCAN_INTERVAL;
            full_scan |= scanner.periodic_scan_is_due(&journals);
            // A full scan would read them anyway.
            if !full_scan {
                scanner.retry_unreadable(&journals);
            }
        }
        if full_scan {
            changed_paths.clear();
            next_periodic = Instant::now() + RESCAN_INTERVAL;
            let reason = (!rescan_reasons.is_empty()).then(|| rescan_reasons.join("; "));
            // The journals follow their volumes in the index being replaced,
            // and would keep all of it in memory for as long as the scan runs.
            journals.clear();
            match scanner.full_scan(reason) {
                Some(fresh) => journals = fresh,
                None => return,
            }
            next_journal_poll = Instant::now();
        }
        if !journals.is_empty() && (catching_up || Instant::now() >= next_journal_poll) {
            next_journal_poll = Instant::now() + JOURNAL_POLL_INTERVAL;
            match scanner.drain_journals(&mut journals) {
                Ok(more) => catching_up = more,
                Err(err) => {
                    // A replaced or truncated journal invalidates its cursor.
                    catching_up = false;
                    journals.clear();
                    let reason = format!("USN journal replay failed; index rescanned: {err:#}");
                    // Shown while the scan runs; finishing it clears this.
                    if let Ok(mut state) = scanner.shared.write() {
                        state.set_issue(
                            JOURNAL_READ_ISSUE,
                            Some(Condition::error(code::JOURNAL_READ_FAILED, reason.clone())),
                        );
                    }
                    match scanner.full_scan(Some(reason)) {
                        Some(fresh) => journals = fresh,
                        None => return,
                    }
                    next_periodic = Instant::now() + RESCAN_INTERVAL;
                    next_journal_poll = Instant::now() + JOURNAL_POLL_INTERVAL;
                }
            }
        } else if journals.is_empty() {
            catching_up = false;
        }
        if !changed_paths.is_empty() {
            incremental_scan(
                &scanner.shared,
                &mut scanner.persistence,
                &changed_paths,
                &scanner.coverage.scope(),
            );
        }
        let every_root_journaled = scanner.every_root_journaled(&journals);
        scanner.persistence.retry_snapshot(
            &scanner.shared,
            &mut journals,
            &scanner.scope_note,
            every_root_journaled,
        );
    }
}

fn incremental_scan(
    shared: &SharedState,
    persistence: &mut Persistence,
    changed_paths: &[PathBuf],
    scope: &Scope,
) {
    let mut delta = Delta::default();
    for path in dedupe_paths(changed_paths, scope.roots, scope.exclusions) {
        if scope.cancelled() {
            return;
        }
        match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                delta.remove(&path);
                continue;
            }
            Err(error) => {
                delta.issue(
                    &path,
                    unreadable(
                        format!("cannot read {}: {error}", path.display()),
                        Some(&path),
                        Some(&error),
                    ),
                );
                continue;
            }
            Ok(_) => {}
        }
        delta.remove(&path);
        rescan_into(&path, scope, &mut delta);
    }
    commit_delta(shared, persistence, delta, &mut [], false);
}

fn dedupe_paths(paths: &[PathBuf], roots: &[PathBuf], exclusions: &[PathBuf]) -> Vec<PathBuf> {
    let mut sorted: Vec<_> = paths
        .iter()
        .filter(|path| {
            !exclusions
                .iter()
                .any(|excluded| path_is_under(path, excluded))
                && !roots.iter().any(|root| path_eq(path, root))
        })
        .cloned()
        .collect();
    sorted.sort_by_key(|path| path.components().count());
    let mut result: Vec<PathBuf> = Vec::new();
    for path in sorted {
        if !result.iter().any(|parent| path_is_under(&path, parent)) {
            result.push(path);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::state::State;
    use crate::windows::test_support::{rename_with_retry, TempDir};
    use compass_core::Store;
    use std::sync::RwLock;

    #[test]
    fn each_denied_path_is_retried_an_hour_after_it_is_seen_then_daily() {
        let start = Instant::now();
        let path = |name: &str| (format!("c:/w/{name}"), format!("C:\\w\\{name}"));
        let mut retry = UnreadableRetry::default();
        assert!(retry.due(&[path("a")], start).is_empty());
        let hour = start + UNREADABLE_FIRST_RETRY;
        // `b` is seen later, and is due an hour after that.
        assert!(retry
            .due(&[path("a"), path("b")], start + Duration::from_secs(600))
            .is_empty());
        assert_eq!(retry.due(&[path("a"), path("b")], hour), [path("a")]);

        // Still denied: a day later. `b`'s first retry comes on its own.
        retry.retried(&path("a").0, true, hour);
        let b_due = start + Duration::from_secs(600) + UNREADABLE_FIRST_RETRY;
        assert_eq!(retry.due(&[path("a"), path("b")], b_due), [path("b")]);
        retry.retried(&path("b").0, false, b_due);
        assert!(retry
            .due(
                &[path("a")],
                hour + UNREADABLE_LATER_RETRIES - Duration::from_secs(1)
            )
            .is_empty());
        assert_eq!(
            retry.due(&[path("a")], hour + UNREADABLE_LATER_RETRIES),
            [path("a")]
        );

        // A path no longer unreadable is forgotten: seen again, it starts over.
        let later = hour + UNREADABLE_LATER_RETRIES * 3;
        assert!(retry.due(&[], later).is_empty());
        assert!(retry.due(&[path("a")], later).is_empty());
        assert_eq!(
            retry.due(&[path("a")], later + UNREADABLE_FIRST_RETRY),
            [path("a")]
        );
    }

    #[test]
    fn the_scope_note_tells_apart_what_is_indexed_but_not_how_it_is_spelled() {
        let coverage = |roots: &[&str], exclusions: &[&str]| OwnedScope {
            roots: roots.iter().map(PathBuf::from).collect(),
            exclusions: exclusions.iter().map(PathBuf::from).collect(),
            stop: Arc::new(AtomicBool::new(false)),
        };
        let note = scope_note(&coverage(&["C:\\", "D:\\Data"], &["C:\\Temp"]), true);
        // Order, case and separators do not matter.
        assert_eq!(
            note,
            scope_note(&coverage(&["d:/data/", "c:\\"], &["c:\\TEMP"]), true)
        );
        for other in [
            scope_note(&coverage(&["C:\\"], &["C:\\Temp"]), true),
            scope_note(&coverage(&["C:\\", "D:\\Data"], &[]), true),
            scope_note(&coverage(&["C:\\", "D:\\Data"], &["C:\\Temp"]), false),
            // A root is not an exclusion.
            scope_note(&coverage(&["C:\\", "D:\\Data", "C:\\Temp"], &[]), true),
        ] {
            assert_ne!(note, other);
        }
    }

    /// The whole restart path against the real journal: a scan is saved,
    /// files change while nothing is running, and a second "run" resumes
    /// from the store and replays the journal instead of scanning. The
    /// index must then match the disk.
    #[test]
    #[ignore = "requires an administrator; enumerates the temporary directory's volume"]
    fn live_resume_replays_what_changed_while_nothing_was_running() {
        use crate::windows::persistence::Notes;
        use crate::windows::state::{new_index_cell, read_index, write_index};
        use crate::windows::volume::{index_snapshot, VolumeTree};
        use compass_core::SearchIndex;
        use compass_windows::enumerate_volume;
        use std::path::Path;

        let temp = TempDir::new();
        let database = TempDir::new();
        let root = std::fs::canonicalize(&temp.0).unwrap();
        let root = root.to_string_lossy();
        let root = PathBuf::from(root.strip_prefix(r"\\?\").unwrap_or(&root));
        let write = |relative: &str, text: &str| {
            let path = root.join(relative);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("keep\\a.txt", "a");
        write("gone\\b.txt", "b");
        write("dir-old\\inner\\c.txt", "c");
        write("keep\\rewritten.txt", "before");

        let coverage = OwnedScope {
            roots: vec![root.clone()],
            exclusions: Vec::new(),
            stop: Arc::new(AtomicBool::new(false)),
        };
        let note = scope_note(&coverage, true);
        let store_path = database.0.join("index.db");
        let volume = volume_root(&root).unwrap();

        // First run: a full scan, saved as one to resume from.
        {
            let scope = coverage.scope();
            let cursor = query_usn_cursor(&volume).unwrap();
            let snapshot = enumerate_volume(&volume, &coverage.stop).unwrap();
            let root_id = snapshot.root_file_reference_number;
            let index = new_index_cell(SearchIndex::default());
            index_snapshot(
                &mut write_index(&index),
                snapshot,
                |path| scope.contains(path),
                false,
            );
            scope
                .walk_into(&coverage.roots, |entry| write_index(&index).insert(entry))
                .unwrap();
            let tree = VolumeTree::in_index(Arc::clone(&index), volume.clone(), root_id);
            let mut journals = vec![VolumeJournal::new(volume.clone(), cursor, tree)];
            let notes = Notes {
                scope: &note,
                resumable: true,
                full_scan_unix: Some(1_700_000_000),
                recovery: &[],
            };
            Persistence::at(store_path.clone())
                .replace_all(&read_index(&index), &mut journals, &notes)
                .unwrap();
        }

        // Nothing is running; the files change.
        write("new\\d.txt", "dd");
        rename_with_retry(root.join("dir-old"), root.join("dir-new")).unwrap();
        std::fs::remove_dir_all(root.join("gone")).unwrap();
        std::fs::hard_link(root.join("keep\\a.txt"), root.join("keep\\a-again.txt")).unwrap();
        write("keep\\rewritten.txt", "after, and longer");
        write("new\\short-lived.txt", "x");
        std::fs::remove_file(root.join("new\\short-lived.txt")).unwrap();

        // Second run: load, resume, replay.
        let shared = Arc::new(RwLock::new(State::loading()));
        let mut persistence = Persistence::at(store_path.clone());
        assert!(persistence.load_into(&shared, || true));
        let index = shared.read().unwrap().index_cell();
        let Resumed {
            mut journals,
            last_full_scan,
            ..
        } = saved_journals(&mut persistence, &index, &coverage, &note)
            .expect("the saved state resumes");
        assert_eq!(last_full_scan, Some(1_700_000_000));
        let target = query_usn_cursor(&volume).unwrap().next_usn;
        let scope = coverage.scope();
        for _ in 0..4096 {
            let (delta, _) = replay_journals(&mut journals, &scope, &HashSet::new()).unwrap();
            commit_delta(&shared, &mut persistence, delta, &mut journals, true);
            if journals[0].checkpoint().next_usn >= target {
                break;
            }
        }
        let describe = |path: &str, size: Option<u64>| {
            let relative = Path::new(path).strip_prefix(&root).unwrap();
            (identity(relative), size)
        };
        let mut indexed: Vec<_> = shared
            .read()
            .unwrap()
            .index()
            .active_entries()
            .map(|entry| describe(&entry.path, entry.size))
            .collect();
        let mut on_disk: Vec<_> = scope
            .walk(&coverage.roots)
            .unwrap()
            .entries
            .iter()
            .map(|entry| describe(&entry.path, entry.size))
            .collect();
        indexed.sort();
        on_disk.sort();
        assert_eq!(indexed, on_disk);
        assert!(indexed
            .iter()
            .any(|(path, size)| path.ends_with("dir-new/inner/c.txt") && *size == Some(1)));

        // The replay was saved as it went: a third run starts from its end,
        // with the same index, and has nothing left to read.
        drop(journals);
        drop(persistence);
        let again = Arc::new(RwLock::new(State::loading()));
        let mut persistence = Persistence::at(store_path);
        assert!(persistence.load_into(&again, || true));
        assert_eq!(
            again.read().unwrap().status().indexed_entries,
            indexed.len()
        );
        let index = again.read().unwrap().index_cell();
        let journals = saved_journals(&mut persistence, &index, &coverage, &note)
            .unwrap()
            .journals;
        assert!(journals[0].checkpoint().next_usn >= target);
        // Other roots, exclusions or versions do not resume from this state.
        assert_eq!(
            saved_journals(&mut persistence, &index, &coverage, "another scope").err(),
            Some(Some("the roots, exclusions or version changed"))
        );
    }

    #[test]
    fn scanner_stops_promptly_while_a_client_still_holds_a_rebuild_sender() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        for index in 0..20 {
            std::fs::write(root.join(format!("{index}.txt")), "x").unwrap();
        }
        let shared = Arc::new(RwLock::new(State::new(Vec::new())));
        let (scan_tx, scan_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let scanner = start_scanner(
            Arc::clone(&shared),
            Persistence::new(Store::in_memory().unwrap()),
            scan_rx,
            vec![root.clone()],
            Vec::new(),
            temp.0.join("data"),
            false,
            Arc::clone(&stop),
        )
        .unwrap();
        scan_tx.send(ScanTrigger::Full).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while shared.read().unwrap().status().indexed_entries < 21 {
            assert!(Instant::now() < deadline, "initial scan never finished");
            thread::sleep(Duration::from_millis(10));
        }

        // `scan_tx` stays alive, like a pipe client thread blocked on a read.
        stop.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !scanner.is_finished() {
            assert!(
                Instant::now() < deadline,
                "scanner ignored the stop request"
            );
            thread::sleep(Duration::from_millis(10));
        }
        scanner.join().unwrap();
        drop(scan_tx);
    }
}
