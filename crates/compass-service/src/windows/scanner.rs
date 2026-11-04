//! The indexing worker: full scans, journal polling and watcher updates.

use super::delta::{rescan_into, Delta};
use super::journal::{
    record_cursor_save, record_journal_counts, replay_journals, save_journal_cursors, VolumeJournal,
};
use super::persistence::{commit_delta, Persistence};
use super::scope::{path_eq, path_is_under, Scope};
use super::seed::scan_all;
use super::state::SharedState;
use super::watch::{watch_targets, WatchSet, WatchSignal};
use anyhow::{Context, Result};
use compass_windows::{query_usn_cursor, volume_root};
use notify::RecommendedWatcher;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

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
    let (watch_tx, watch_rx) = mpsc::channel::<WatchSignal>();
    let excluded_for_callback = data_directory.clone();
    let watcher: RecommendedWatcher =
        notify::recommended_watcher(move |event: notify::Result<notify::Event>| match event {
            Err(err) => {
                let _ = watch_tx.send(WatchSignal::Rescan(format!(
                    "filesystem watcher error: {err}"
                )));
            }
            Ok(event) => {
                if matches!(event.kind, notify::EventKind::Other) {
                    let _ = watch_tx.send(WatchSignal::Rescan(
                        "filesystem watcher reported possible event loss".into(),
                    ));
                }
                let paths: Vec<_> = event
                    .paths
                    .into_iter()
                    .filter(|path| !path.starts_with(&excluded_for_callback))
                    .collect();
                if !paths.is_empty() {
                    let _ = watch_tx.send(WatchSignal::Paths(paths));
                }
            }
        })
        .context("create filesystem watcher")?;
    let mut watches = WatchSet {
        watcher,
        watched: Vec::new(),
    };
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
            scanner_loop(Scanner {
                shared,
                persistence,
                roots,
                exclusions,
                data_directory,
                ntfs_enabled,
                watches,
                scan_rx,
                watch_rx,
                stop,
            });
        })
        .context("start scan worker")?;
    Ok(thread)
}

struct Scanner {
    shared: SharedState,
    persistence: Persistence,
    roots: Vec<PathBuf>,
    exclusions: Vec<PathBuf>,
    data_directory: PathBuf,
    ntfs_enabled: bool,
    watches: WatchSet,
    scan_rx: mpsc::Receiver<ScanTrigger>,
    watch_rx: mpsc::Receiver<WatchSignal>,
    stop: Arc<AtomicBool>,
}

impl Scanner {
    fn stopping(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// `None` when the scan was cancelled by a stop request.
    fn full_scan(&mut self, reason: Option<String>) -> Option<Vec<VolumeJournal>> {
        let scope = Scope {
            roots: &self.roots,
            exclusions: &self.exclusions,
            cancel: &self.stop,
        };
        let journals = scan_all(
            &self.shared,
            &mut self.persistence,
            &scope,
            &self.data_directory,
            self.ntfs_enabled,
            reason,
        )?;
        let targets = watch_targets(&self.roots, &journals, self.ntfs_enabled);
        self.watches.sync(&targets, &self.shared);
        Some(journals)
    }

    /// Drain the journals in bounded steps, committing each buffer. An
    /// error means a journal could not be read and a rescan is needed.
    fn drain_journals(&mut self, journals: &mut [VolumeJournal]) -> Result<()> {
        let scope = Scope {
            roots: &self.roots,
            exclusions: &self.exclusions,
            cancel: &self.stop,
        };
        let mut cursors_moved = false;
        for _ in 0..MAX_JOURNAL_READS_PER_POLL {
            if scope.cancelled() {
                break;
            }
            let (delta, moved) = replay_journals(journals, &scope)?;
            commit_delta(&self.shared, &mut self.persistence, delta);
            cursors_moved |= moved;
            if !moved {
                break;
            }
        }
        record_journal_counts(&self.shared, journals);
        if cursors_moved {
            record_cursor_save(
                &self.shared,
                save_journal_cursors(&self.data_directory, journals),
            );
        }
        Ok(())
    }
}

fn scanner_loop(mut scanner: Scanner) {
    let mut next_periodic = Instant::now() + RESCAN_INTERVAL;
    let mut next_journal_poll = Instant::now();
    let mut journals = Vec::new();
    loop {
        if scanner.stopping() {
            return;
        }
        let mut full_scan = false;
        let mut rescan_reasons = Vec::new();
        let mut changed_paths = Vec::new();
        match scanner.scan_rx.recv_timeout(Duration::from_millis(200)) {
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
            !path.starts_with(&scanner.data_directory) && scanner.watches.covers(path)
        });
        if Instant::now() >= next_periodic {
            full_scan = true;
        }
        if full_scan {
            changed_paths.clear();
            next_periodic = Instant::now() + RESCAN_INTERVAL;
            let reason = (!rescan_reasons.is_empty()).then(|| rescan_reasons.join("; "));
            match scanner.full_scan(reason) {
                Some(fresh) => journals = fresh,
                None => return,
            }
            next_journal_poll = Instant::now();
        }
        if !journals.is_empty() && Instant::now() >= next_journal_poll {
            next_journal_poll = Instant::now() + JOURNAL_POLL_INTERVAL;
            if let Err(err) = scanner.drain_journals(&mut journals) {
                // A replaced or truncated journal invalidates its cursor.
                match scanner.full_scan(Some(format!(
                    "USN journal replay failed; index rescanned: {err:#}"
                ))) {
                    Some(fresh) => journals = fresh,
                    None => return,
                }
                next_periodic = Instant::now() + RESCAN_INTERVAL;
                next_journal_poll = Instant::now() + JOURNAL_POLL_INTERVAL;
            }
        }
        if !changed_paths.is_empty() {
            let scope = Scope {
                roots: &scanner.roots,
                exclusions: &scanner.exclusions,
                cancel: &scanner.stop,
            };
            incremental_scan(
                &scanner.shared,
                &mut scanner.persistence,
                &changed_paths,
                &scope,
            );
        }
        scanner.persistence.retry_snapshot(&scanner.shared);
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
                delta.issue(&path, format!("cannot read {}: {error}", path.display()));
                continue;
            }
            Ok(_) => {}
        }
        delta.remove(&path);
        rescan_into(&path, scope, &mut delta);
    }
    commit_delta(shared, persistence, delta);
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
    use crate::windows::test_support::TempDir;
    use compass_core::Store;
    use std::sync::RwLock;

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
        while shared.read().unwrap().search.len() < 21 {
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
