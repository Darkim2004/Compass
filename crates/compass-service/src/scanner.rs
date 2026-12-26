use super::config::Roots;
use super::drives::{Attached, Fingerprint, DRIVE_POLL_INTERVAL};
use super::journal::VolumeJournal;
use super::persistence::{Persistence, UnitNote, UnitNotes};
use super::scope::{identity, path_is_under, OwnedScope};
use super::state::{SharedState, State};
use super::units::{own_exclusions, unit_of, Unit};
use super::watch::{WatchSet, WatchSignal};
use crate::platform::WatchLimits;
use anyhow::{Context, Result};
use compass_core::native;
use compass_windows::query_usn_cursor;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

mod drives;
mod encrypted;
mod journals;
mod mounts;
mod plan;
mod start;
mod watched;

use encrypted::EncryptedFolders;
use journals::Unconfirmed;
use plan::Plan;
use start::{plan_start, still_its_volume, StartProbe};
use watched::UnreadableRetry;

const RESCAN_INTERVAL: Duration = Duration::from_secs(15 * 60);
const JOURNAL_POLL_INTERVAL: Duration = Duration::from_secs(2);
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
    roots: Roots,
    exclusions: Vec<PathBuf>,
    data_directory: PathBuf,
    ntfs_enabled: bool,
    create_journals: bool,
    stop: Arc<AtomicBool>,
) -> Result<thread::JoinHandle<()>> {
    let (attached, units) = Attached::start(roots, ntfs_enabled);
    let limits = WatchLimits::new(&units, &exclusions, &stop);
    let (mut watches, watch_rx) = WatchSet::new(data_directory.clone(), limits);
    let roots: Vec<PathBuf> = units.iter().flat_map(|unit| unit.roots.clone()).collect();
    let initial_targets: Vec<PathBuf> = units
        .iter()
        .filter(|unit| !ntfs_enabled || !unit.is_drive() || query_usn_cursor(&unit.volume).is_err())
        .flat_map(|unit| unit.roots.clone())
        .collect();
    // Elsewhere the first scan arms them, and it takes too long to hold the listener back.
    if cfg!(windows) {
        watches.sync(&initial_targets, &shared);
    }
    if let Ok(mut state) = shared.write() {
        state.set_units(units.clone());
        state.set_missing(attached.missing_conditions());
    }
    let thread = thread::Builder::new()
        .name("compass-scanner".into())
        .spawn(move || {
            let _ = std::fs::remove_file(data_directory.join("usn-cursors.json"));
            let mut persistence = persistence;
            let Some(mut plan) = plan_start(
                &mut persistence,
                &units,
                &exclusions,
                ntfs_enabled,
                &StartProbe::of(&attached),
                &stop,
            ) else {
                return;
            };
            let stop_requested = Arc::clone(&stop);
            let fingerprints = &plan.fingerprints;
            let changed = std::cell::RefCell::new(BTreeSet::new());
            let still = |unit: &Unit| {
                let still = still_its_volume(unit, fingerprints.get(&unit.key));
                if !still {
                    changed.borrow_mut().insert(unit.key.clone());
                }
                still
            };
            if !persistence.load_into(&shared, &units, &mut plan.resuming, still, || {
                !stop_requested.load(Ordering::SeqCst)
            }) {
                return;
            }
            plan.changed = changed.into_inner();
            let coverage = OwnedScope {
                roots,
                exclusions,
                stop,
            };
            let mut scanner = Scanner {
                shared,
                persistence,
                coverage,
                units,
                data_directory: native::text_path(&data_directory),
                ntfs_enabled,
                create_journals,
                watches,
                scan_rx,
                watch_rx,
                unreadable: UnreadableRetry::default(),
                attached,
                unreachable_journals: BTreeSet::new(),
                next_drive_poll: Instant::now() + DRIVE_POLL_INTERVAL,
                parked_unit_resumed: false,
                held: BTreeSet::new(),
                being_removed: BTreeSet::new(),
                unloaded: BTreeSet::new(),
                held_back_reasons: Vec::new(),
                unverified: BTreeMap::new(),
                undecided: BTreeSet::new(),
                waiting_arrivals: Vec::new(),
                staged: BTreeMap::new(),
                caught_up: BTreeSet::new(),
                encrypted: EncryptedFolders::default(),
            };
            let (journals, scan) = scanner.resume(plan);
            if scanner.stopping() {
                return;
            }
            scanner_loop(scanner, journals, scan);
        })
        .context("start scan worker")?;
    Ok(thread)
}

struct Scanner {
    shared: SharedState,
    persistence: Persistence,
    coverage: OwnedScope,
    units: Vec<Unit>,
    data_directory: PathBuf,
    ntfs_enabled: bool,
    create_journals: bool,
    watches: WatchSet,
    scan_rx: mpsc::Receiver<ScanTrigger>,
    watch_rx: mpsc::Receiver<WatchSignal>,
    unreadable: UnreadableRetry,
    attached: Attached,
    unreachable_journals: BTreeSet<String>,
    next_drive_poll: Instant,
    parked_unit_resumed: bool,
    held: BTreeSet<String>,
    being_removed: BTreeSet<String>,
    unloaded: BTreeSet<String>,
    held_back_reasons: Vec<String>,
    unverified: BTreeMap<String, Instant>,
    undecided: BTreeSet<String>,
    waiting_arrivals: Vec<PathBuf>,
    staged: BTreeMap<String, Staged>,
    caught_up: BTreeSet<String>,
    encrypted: EncryptedFolders,
}

#[derive(Clone, Debug)]
struct Staged {
    fingerprint: Option<Fingerprint>,
    saved_root_id: u64,
    parked: Option<PathBuf>,
}

const UNVERIFIED_PATIENCE: Duration = Duration::from_secs(60);

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

const RESUME_FORMAT: u32 = 4;

fn scope_note(unit: &Unit, units: &[Unit], exclusions: &[PathBuf], ntfs_enabled: bool) -> String {
    let list = |paths: &mut dyn Iterator<Item = &PathBuf>| {
        let mut keys: Vec<String> = paths.map(|path| identity(path)).collect();
        keys.sort();
        keys.join("\n")
    };
    format!(
        "format {RESUME_FORMAT}\nntfs {ntfs_enabled}\nroots\n{}\nexclusions\n{}",
        list(&mut unit.roots.iter()),
        list(&mut own_exclusions(unit, units, exclusions).iter())
    )
}

fn unit_notes(
    noted: &[Unit],
    units: &[Unit],
    exclusions: &[PathBuf],
    ntfs_enabled: bool,
    state: &State,
    journals: &[VolumeJournal],
) -> UnitNotes {
    let due = state.due();
    noted
        .iter()
        .map(|unit| {
            let journaled = journals.iter().any(|journal| {
                VolumeJournal::volume_key(journal.volume()) == unit.key && !journal.has_unresolved()
            });
            let note = UnitNote {
                scope: scope_note(unit, units, exclusions, ntfs_enabled),
                resumable: ntfs_enabled && journaled && !due.covers(&unit.key),
                volume: state.fingerprint(&unit.key).cloned(),
                scanned_unix: state.scanned_unix(&unit.key),
            };
            (unit.key.clone(), note)
        })
        .collect()
}

impl Scanner {
    fn stopping(&self) -> bool {
        self.coverage.scope().cancelled()
    }

    fn journaled(&self, unit: &Unit, journals: &[VolumeJournal]) -> bool {
        self.ntfs_enabled
            && journals
                .iter()
                .any(|journal| VolumeJournal::volume_key(journal.volume()) == unit.key)
    }

    fn unfollowed(&self, journals: &[VolumeJournal]) -> Option<Plan> {
        let keys: BTreeSet<String> = self
            .units
            .iter()
            .filter(|unit| !self.journaled(unit, journals))
            .filter(|unit| {
                let mut roots = unit.roots.iter();
                !roots.all(|root| self.watches.follows_the_disk(root))
            })
            .map(|unit| unit.key.clone())
            .collect();
        (!keys.is_empty()).then_some(Plan::Units(keys))
    }

    fn reads(&self, plan: &Plan, path: &Path) -> bool {
        match plan {
            Plan::All => true,
            Plan::Units(_) => unit_of(&self.units, path).is_some_and(|unit| plan.covers(&unit.key)),
        }
    }
}

fn scanner_loop(mut scanner: Scanner, resumed: Vec<VolumeJournal>, scan: Option<Plan>) {
    let mut next_periodic = Instant::now() + RESCAN_INTERVAL;
    let mut next_journal_poll = Instant::now();
    let mut scan = scan;
    let mut journals = resumed;
    let mut catching_up = !journals.is_empty();
    loop {
        if scanner.stopping() {
            return;
        }
        let wait = if scan.is_some() || catching_up {
            Duration::ZERO
        } else {
            Duration::from_millis(200)
        };
        match scanner.scan_rx.recv_timeout(wait) {
            Ok(ScanTrigger::Full) => Plan::add(&mut scan, Plan::All),
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        while matches!(scanner.scan_rx.try_recv(), Ok(ScanTrigger::Full)) {
            Plan::add(&mut scan, Plan::All);
        }
        let changes = (Instant::now() >= scanner.next_drive_poll).then(|| {
            scanner.next_drive_poll = Instant::now() + DRIVE_POLL_INTERVAL;
            scanner.attached.poll()
        });
        let (rescan_reasons, mut changed) = scanner.take_in(changes, &mut journals, &mut scan);
        if std::mem::take(&mut scanner.parked_unit_resumed) {
            catching_up = true;
        }
        changed.retain(|path| {
            !path_is_under(path, &scanner.data_directory)
                && unit_of(&scanner.units, path).is_some_and(|unit| {
                    !scanner.unverified.contains_key(&unit.key)
                        && !scanner.encrypted.hides(&unit.key, path)
                })
        });
        if let Some(Plan::Units(keys)) = &mut scan {
            // Only a plan whose units all left is dropped: one asking for none is a rebuild
            // that leaves out what belongs to no unit.
            let asked = !keys.is_empty();
            keys.retain(|key| scanner.units.iter().any(|unit| unit.key == *key));
            if asked && keys.is_empty() {
                scan = None;
            }
        }
        if Instant::now() >= next_periodic {
            next_periodic = Instant::now() + RESCAN_INTERVAL;
            if let Some(due) = scanner.due(&journals) {
                Plan::add(&mut scan, due);
            }
            scanner.retry_unreadable(scan.as_ref());
            scanner.persistence.prune_parked(now_unix());
        }
        scanner.hold_back(&mut scan);
        if let Some(plan) = scan.take() {
            changed.retain(|path| !scanner.reads(&plan, path));
            if plan.reads_all(&scanner.units) {
                next_periodic = Instant::now() + RESCAN_INTERVAL;
            }
            let mut rescan_reasons = rescan_reasons;
            rescan_reasons.append(&mut scanner.held_back_reasons);
            let reason = (!rescan_reasons.is_empty()).then(|| rescan_reasons.join("; "));
            match scanner.rebuild(plan, std::mem::take(&mut journals), reason) {
                Some(fresh) => journals = fresh,
                None => return,
            }
            next_journal_poll = Instant::now();
        }
        if !journals.is_empty() && (catching_up || Instant::now() >= next_journal_poll) {
            next_journal_poll = Instant::now() + JOURNAL_POLL_INTERVAL;
            let began = now_unix();
            let drained = scanner.drain_journals(&mut journals);
            // A buffer cut short by the stop changed the live tree uncommitted: save nothing after it.
            if scanner.stopping() {
                return;
            }
            match drained {
                Ok(more) => {
                    catching_up = more;
                    scanner.reveal_staged(&mut journals);
                    scanner.note_caught_up(began);
                    if !more {
                        scanner.settle_replay();
                    }
                }
                Err((more, failures)) => {
                    catching_up = more;
                    let mut rescan = None;
                    let mut reasons = Vec::new();
                    // Last first: removing a journal keeps the positions of the earlier ones.
                    for (failed, err) in failures.into_iter().rev() {
                        if err.is::<Unconfirmed>() {
                            scanner.batch_unconfirmed(&mut journals, failed);
                        } else if !scanner.journal_unreachable(&journals, failed) {
                            let (plan, reason) =
                                scanner.journal_failed(&mut journals, failed, &err);
                            Plan::add(&mut rescan, plan);
                            reasons.push(reason);
                        }
                    }
                    scanner.reveal_staged(&mut journals);
                    scanner.note_caught_up(began);
                    if let Some(plan) = rescan {
                        let reason = reasons.join("; ");
                        match scanner.rescan_failed(plan, reason, std::mem::take(&mut journals)) {
                            Some(fresh) => journals = fresh,
                            None => return,
                        }
                        catching_up = !journals.is_empty();
                        next_journal_poll = Instant::now();
                    }
                }
            }
        }
        if journals.is_empty() {
            catching_up = false;
            let replaying = scanner
                .shared
                .read()
                .is_ok_and(|state| state.is_replaying());
            if replaying {
                scanner.settle_replay();
            }
        }
        if !changed.is_empty() {
            scanner.apply_watched(&changed);
            // A folder locked while they were read may be unlocked again by the next round.
            scanner.follow_locks(&mut scan);
        }
        let (units, exclusions, ntfs_enabled) = (
            &scanner.units,
            &scanner.coverage.exclusions,
            scanner.ntfs_enabled,
        );
        scanner.persistence.retry_snapshot(
            &scanner.shared,
            &mut journals,
            units,
            |state, journals| unit_notes(units, units, exclusions, ntfs_enabled, state, journals),
        );
    }
}

#[cfg(test)]
mod tests;
