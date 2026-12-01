//! Filesystem notifications for roots without an active USN journal.
//!
//! A watch can lose changes: Windows discards what it held when its buffer
//! overflows, and a watch can end (its folder removed, a read that fails,
//! one that cannot be started again). notify reports these (issue #99) on
//! the watch's own thread, which records them in the watch's `Trouble`
//! word at once; the scanner takes them in (`WatchSet::absorb`) into the
//! root's record, which outlives the watch. A root that lost changes is
//! unsettled, says so (`watch.events_lost`), and is walked again; only a
//! walk made while one watch stayed whole throughout settles it.
//!
//! A watched drive can be removed while it is watched (issue #104): each
//! root has a guard (`removal.rs`) that releases its watch when its volume
//! is about to be removed, and the root is neither watched nor read until
//! the removal fails or the volume is back.

use super::journal::VolumeJournal;
use super::removal::{Arm, Cell as RootCell, Guard, Phase, Unguarded};
use super::scope::{identity, path_eq, path_is_under};
use super::state::{SharedState, WATCH_ISSUE};
use crate::log;
use compass_core::condition::code;
use compass_core::Condition;
use compass_windows::volume_root;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a root waits to be walked again for being unsettled after a
/// walk that was to settle it did not: the periodic check's interval, so a
/// watch that fails over and over costs no more walks than the check makes
/// anyway.
pub(super) const RECOVERY_RETRY: Duration = Duration::from_secs(15 * 60);

/// How long a sync waits, once per root, for the root's last watch to
/// close before it leaves the root to be armed when that is done
/// (`WatchSet::ready_deferred`).
const CLOSE_GRACE: Duration = Duration::from_secs(1);

/// Which watch a signal comes from: the root it watches, and which watch of
/// that root, since each time a root is watched anew it gets another
/// `generation`. A signal of a watch since dropped (its drive removed, or
/// another volume on its letter, issue #94) is then told apart from the
/// current watch's (`WatchSet::current`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Tag {
    pub(super) root: PathBuf,
    pub(super) generation: u64,
}

#[derive(Debug)]
pub(super) enum WatchSignal {
    /// Paths that changed under the watched root.
    Paths(Tag, Vec<PathBuf>),
    /// The guard (its epoch) of the root was told of its volume's removal,
    /// or that the removal failed (issue #104): see `WatchSet::removal`.
    Removal(PathBuf, u64),
    /// The root closed the last of its watches being closed: one whose arm
    /// was fenced by it can be armed now (`WatchSet::ready_deferred`).
    Idle,
}

/// What a notification says about the watch itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Report {
    Fine,
    /// Changes were lost (an overflow); the watch goes on.
    Missed,
    /// The watch ended: a read failed, or could not be started again, or the
    /// watched folder itself was removed.
    Ended,
}

/// The top bit of a trouble word: the watch ended.
const ENDED: u64 = 1 << 63;

/// What a watch's thread records of its trouble, for the scanner to take
/// in: a word that counts the reports of lost changes, with `ENDED` set
/// once the watch has ended (kept by every later report), written in one
/// atomic step so that one read tells both; and the last report's reason.
#[derive(Default)]
pub(super) struct Trouble {
    word: AtomicU64,
    reason: Mutex<String>,
}

impl Trouble {
    pub(super) fn report(&self, report: Report, reason: String) {
        if report == Report::Fine {
            return;
        }
        if let Ok(mut last) = self.reason.lock() {
            *last = reason;
        }
        let ended = if report == Report::Ended { ENDED } else { 0 };
        let _ = self
            .word
            .try_update(Ordering::AcqRel, Ordering::Acquire, |word| {
                Some(((word & !ENDED) + 1) | (word & ENDED) | ended)
            });
    }

    pub(super) fn word(&self) -> u64 {
        self.word.load(Ordering::Acquire)
    }

    fn reason(&self) -> String {
        self.reason
            .lock()
            .map(|reason| reason.clone())
            .unwrap_or_default()
    }
}

/// What one notification of the watch of `root` says: the paths that
/// changed (none under the data directory, whose events are dropped at the
/// source), what it says of the watch, and why.
fn classify(
    result: notify::Result<notify::Event>,
    root: &Path,
    data_directory: &Path,
) -> (Vec<PathBuf>, Report, String) {
    let event = match result {
        // notify 9 reports a read that failed, or that could not be
        // started again, this way and then stops the watch; every error is
        // taken for that, which costs at most a watch armed anew.
        Err(err) => {
            return (
                Vec::new(),
                Report::Ended,
                format!("filesystem watcher error: {err}"),
            )
        }
        Ok(event) => event,
    };
    let removed = matches!(event.kind, EventKind::Remove(_))
        && event.paths.iter().any(|path| path_eq(path, root));
    // Before any filter by kind or path: a rescan notice may have neither.
    let missed = event.need_rescan() || matches!(event.kind, EventKind::Other);
    let (report, reason) = if removed {
        (Report::Ended, format!("{} was removed", root.display()))
    } else if missed {
        (
            Report::Missed,
            "the filesystem watcher reported lost changes".to_owned(),
        )
    } else {
        (Report::Fine, String::new())
    };
    let paths = event
        .paths
        .into_iter()
        .filter(|path| !path_is_under(path, data_directory))
        .collect();
    (paths, report, reason)
}

/// One watch of a root, with a watcher of its own so that what it reports
/// says which root it is about. The watcher itself is in the root's cell,
/// which closes it (`RootCell::retire`).
struct Watch {
    tag: Tag,
    trouble: Arc<Trouble>,
}

/// A root to watch, across its watches.
struct Root {
    path: PathBuf,
    /// Its watcher, and what its guard was told (issue #104). It outlives
    /// the root's record while a watch of it is still closing
    /// (`WatchSet::retiring`).
    cell: Arc<RootCell>,
    guard: Option<Guard>,
    /// No guard can be made for it (not a folder of its own drive's volume,
    /// or the notification was refused): watched without, as before #104,
    /// until it is watched anew.
    unguarded: bool,
    watch: Option<Watch>,
    /// The current watch's trouble word as last taken in.
    seen: u64,
    /// It could not be watched, or lost changes, at some point since it was
    /// last walked with one watch whole throughout: what changed meanwhile
    /// only a walk finds.
    unsettled: bool,
    /// A loss taken in while it was settled that no walk has tried to make
    /// good yet: it is walked even while it has no watch (the watch ended;
    /// the walk's scan arms another), once.
    pending: bool,
    /// The last attempt to watch it failed.
    refused: bool,
    /// The last attempt failed only because a watch of it was still
    /// closing: it is armed again as soon as that ends
    /// (`WatchSet::ready_deferred`). Kept until it is armed.
    deferred: bool,
    /// Not walked again for being unsettled before then: a walk that was to
    /// settle it did not.
    recover_after: Option<Instant>,
    /// Its `watch:` condition.
    issue: Option<Condition>,
}

impl Root {
    fn new(path: &Path, cell: Arc<RootCell>) -> Self {
        Self {
            path: path.to_path_buf(),
            cell,
            guard: None,
            unguarded: false,
            watch: None,
            seen: 0,
            unsettled: false,
            pending: false,
            refused: false,
            deferred: false,
            recover_after: None,
            issue: None,
        }
    }

    /// End its watch, if it has one: the cell closes it.
    fn unwatch(&mut self) {
        if let Some(watch) = self.watch.take() {
            self.cell.retire(watch.tag.generation);
        }
    }

    /// Drop its guard, unregistering it (issue #104): the next sync makes a
    /// new one.
    fn unguard(&mut self) {
        self.guard = None;
        self.unguarded = false;
    }

    /// Whether its volume is being removed, or was, as its guard was told.
    fn leaving(&self) -> bool {
        self.cell.phase() != Phase::Active
    }

    fn settle(&mut self) {
        self.unsettled = false;
        self.pending = false;
        self.recover_after = None;
        self.issue = None;
    }
}

/// What a scan is to walk, as its watches were when the walk began
/// (`WatchSet::begin_walk`), and what is told of them when the scan is
/// published (`disturbed`). Given back to `sync_after` once the scan is
/// done.
pub(super) struct Walk {
    attempted: Vec<Attempt>,
    armed: Vec<Armed>,
}

/// A root walked, as its record was when the walk began.
struct Attempt {
    root: PathBuf,
    was_pending: bool,
    was_unsettled: bool,
    /// It could not be watched for its last watch was still closing (issue
    /// #104): walked without a watch, which tries to settle nothing.
    was_deferred: bool,
}

/// What came of arming a root's watch (`WatchSet::watch`).
enum Arming {
    Watch(Watch),
    /// Its last watch is still closing, which no new one may be armed
    /// before (issue #104).
    Busy,
    /// Its volume is being removed, or was.
    Leaving,
    Failed(notify::Error),
}

/// A root with a watch as the walk began: which watch, and its trouble word
/// as taken in before the walk.
struct Armed {
    root: PathBuf,
    generation: u64,
    trouble: Arc<Trouble>,
    baseline: u64,
    /// The scan walks it, so it may settle it.
    walked: bool,
    /// No trouble when the scan was published.
    clean: Cell<bool>,
}

impl Walk {
    /// The `watch:` conditions of the watched roots, walked or kept as they
    /// are, whose watch reported trouble since it was last taken in, before
    /// the walk or during it: published with the scan, which then does not
    /// claim them complete. Called once, as the scan is published; it
    /// records which stayed clean.
    pub(super) fn disturbed(&self) -> Vec<(String, Condition)> {
        self.armed
            .iter()
            .filter_map(|armed| {
                let clean = armed.trouble.word() == armed.baseline;
                armed.clean.set(clean);
                (!clean).then(|| {
                    (
                        watch_issue_key(&armed.root),
                        events_lost(&armed.root, &armed.trouble.reason()),
                    )
                })
            })
            .collect()
    }

    /// Leave out the roots under `unit_roots`, whose scan was not published
    /// (`seed::withhold`): their walk settles nothing and tries nothing.
    pub(super) fn leave_out(&mut self, unit_roots: &[PathBuf]) {
        let out = |root: &Path| unit_roots.iter().any(|path| path_eq(path, root));
        self.attempted.retain(|attempt| !out(&attempt.root));
        for armed in &mut self.armed {
            armed.walked &= !out(&armed.root);
        }
    }
}

/// Filesystem notifications for roots the USN journal does not cover.
///
/// Each root has a record that outlives its watches. A root that could not
/// be watched for a while, or whose watch lost changes or ended, may have
/// changed unseen meanwhile, so it is unsettled: its condition stays until
/// a walk made while one watch stayed whole throughout, from before the
/// walk until the scan is published (`begin_walk`, `sync_after`).
pub(super) struct WatchSet {
    sender: mpsc::Sender<WatchSignal>,
    /// Events under it (the host's own database and logs) are dropped at
    /// the source.
    data_directory: PathBuf,
    roots: Vec<Root>,
    /// The cells of roots no longer watched whose watch is still closing:
    /// a root watched again takes its cell back, so that close still fences
    /// it (issue #104). Dropped once idle.
    retiring: Vec<Arc<RootCell>>,
    next_generation: u64,
    /// The guard last registered.
    next_epoch: u64,
    /// Decides whether to refuse a watch, in place of the system.
    #[cfg(test)]
    refuse: Option<Box<Refusal>>,
    /// Run at points of a scan, to change what the watches report there.
    #[cfg(test)]
    hook: Option<Box<Hook>>,
    /// Holds the callbacks of the watches armed from then on.
    #[cfg(test)]
    gate: Option<Arc<Gate>>,
    /// Run while a watch is being opened, before notify is asked for it.
    #[cfg(test)]
    arm_hook: Option<Box<ArmHook>>,
    /// Added to the time.
    #[cfg(test)]
    skew: Duration,
}

/// Whether to refuse to watch a path, in tests.
#[cfg(test)]
type Refusal = dyn FnMut(&Path) -> bool + Send;

/// Where a test hook runs: at the end of every `sync`, as a walk begins
/// (after its pre-walk sync and its snapshot), and once its scan is
/// published, before the sync after it.
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stage {
    Synced,
    Walking,
    Published,
}

#[cfg(test)]
type Hook = dyn FnMut(Stage, &WatchSet, &SharedState) + Send;

#[cfg(test)]
type ArmHook = dyn FnMut(&Path, &Arc<RootCell>) + Send;

/// Holds the callbacks of watches while closed, for at most 30 s.
#[cfg(test)]
pub(super) struct Gate {
    closed: Mutex<bool>,
    opened: std::sync::Condvar,
}

#[cfg(test)]
impl Gate {
    fn pass(&self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut closed = self.closed.lock().unwrap();
        while *closed {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            closed = self.opened.wait_timeout(closed, left).unwrap().0;
        }
    }

    pub(super) fn open(&self) {
        *self.closed.lock().unwrap() = false;
        self.opened.notify_all();
    }
}

impl WatchSet {
    /// Nothing watched yet; the signals of every watch arrive on the
    /// receiver.
    pub(super) fn new(data_directory: PathBuf) -> (Self, mpsc::Receiver<WatchSignal>) {
        let (sender, receiver) = mpsc::channel::<WatchSignal>();
        let watches = Self {
            sender,
            data_directory,
            roots: Vec::new(),
            retiring: Vec::new(),
            next_generation: 0,
            next_epoch: 0,
            #[cfg(test)]
            refuse: None,
            #[cfg(test)]
            hook: None,
            #[cfg(test)]
            gate: None,
            #[cfg(test)]
            arm_hook: None,
            #[cfg(test)]
            skew: Duration::ZERO,
        };
        (watches, receiver)
    }

    /// The time, as the records of the roots count it.
    pub(super) fn now(&self) -> Instant {
        #[cfg(test)]
        return Instant::now() + self.skew;
        #[cfg(not(test))]
        Instant::now()
    }

    /// Watch `targets` and nothing else; the roots that leave take what they
    /// reported with them (a drive gone, a journal that follows the root
    /// now). What the others reported is taken in before any of them is
    /// watched anew, and one that cannot be watched gets its condition.
    /// Returns the targets that could not be watched.
    pub(super) fn sync(&mut self, targets: &[PathBuf], shared: &SharedState) -> Vec<PathBuf> {
        self.sync_walked(targets, None, shared)
    }

    /// `sync` after the scan that walked `walk`: a walked root is settled if
    /// the watch it was walked with is still its watch and reported nothing
    /// from before the walk until now. One left unsettled by a walk that
    /// was to settle it waits `RECOVERY_RETRY` before it is walked again
    /// for that.
    pub(super) fn sync_after(
        &mut self,
        targets: &[PathBuf],
        walk: Walk,
        shared: &SharedState,
    ) -> Vec<PathBuf> {
        self.sync_walked(targets, Some(walk), shared)
    }

    fn sync_walked(
        &mut self,
        targets: &[PathBuf],
        walk: Option<Walk>,
        shared: &SharedState,
    ) -> Vec<PathBuf> {
        #[cfg(test)]
        if walk.is_some() {
            self.run_hook(Stage::Published, shared);
        }
        let now = self.now();
        let listed = |path: &Path| targets.iter().any(|target| path_eq(target, path));
        let (kept, left): (Vec<Root>, Vec<Root>) = std::mem::take(&mut self.roots)
            .into_iter()
            .partition(|root| listed(&root.path));
        self.roots = kept;
        for mut root in left {
            root.unwatch();
            root.cell.retire_current();
            root.unguard();
            if root.cell.busy() {
                self.retiring.push(Arc::clone(&root.cell));
            }
        }
        self.retiring.retain(|cell| cell.busy());
        self.take_trouble(now);
        if let Some(walk) = walk {
            self.settle(walk, now);
        }
        // Before the watches are armed, which can take a while (a share).
        self.publish(shared);
        let mut failed = Vec::new();
        for target in targets {
            let at = match self
                .roots
                .iter()
                .position(|root| path_eq(&root.path, target))
            {
                Some(at) => at,
                None => {
                    // A root watched again takes back its cell, whose
                    // close in progress fences it.
                    let cell = match self
                        .retiring
                        .iter()
                        .position(|cell| path_eq(cell.root(), target))
                    {
                        Some(at) => self.retiring.swap_remove(at),
                        None => RootCell::new(target, self.sender.clone()),
                    };
                    self.roots.push(Root::new(target, cell));
                    self.roots.len() - 1
                }
            };
            let root = &self.roots[at];
            // Being removed, or removed: neither watched nor said to be
            // unwatchable until its drive is known again (issue #104).
            if root.watch.is_some() || root.leaving() {
                continue;
            }
            let mut armed = self.arm(at);
            // A watch just ended (`rearm`, a watch that ended) usually
            // closes within a millisecond: waited for briefly, once, before
            // the root is left to be armed when it is done.
            if matches!(armed, Arming::Busy)
                && !self.roots[at].deferred
                && self.roots[at].cell.wait_idle(Instant::now() + CLOSE_GRACE)
            {
                armed = self.arm(at);
            }
            let root = &mut self.roots[at];
            match armed {
                Arming::Watch(watch) => {
                    root.watch = Some(watch);
                    root.seen = 0;
                    root.deferred = false;
                    // Watchable again (issue #93): walked at once. A watch
                    // that ended and is replaced keeps its wait.
                    if std::mem::take(&mut root.refused) {
                        root.recover_after = None;
                    }
                }
                Arming::Leaving => {}
                Arming::Busy => {
                    // Its last watch is still closing (issue #104): it is
                    // armed once that ends (`ready_deferred`). A walk made
                    // meanwhile, without a watch, is no failed recovery
                    // (`settle`), while a wait a recovery earned is kept.
                    root.deferred = true;
                    root.unsettled = true;
                    root.issue = Some(
                        Condition::warning(
                            code::WATCH_UNAVAILABLE,
                            format!(
                                "cannot watch {} yet: its previous watch is still closing",
                                target.display()
                            ),
                        )
                        .with_path(target.display().to_string()),
                    );
                    failed.push(target.clone());
                }
                Arming::Failed(err) => {
                    // A refusal like any other: retried by the syncs that
                    // come anyway, not at once.
                    root.deferred = false;
                    root.refused = true;
                    root.unsettled = true;
                    root.issue = Some(
                        Condition::warning(
                            code::WATCH_UNAVAILABLE,
                            format!("cannot watch {}: {err}", target.display()),
                        )
                        .with_path(target.display().to_string()),
                    );
                    failed.push(target.clone());
                }
            }
        }
        self.publish(shared);
        #[cfg(test)]
        self.run_hook(Stage::Synced, shared);
        failed
    }

    /// Take in what the watches reported and publish the conditions it
    /// gives. Returns the roots that reported trouble since last asked,
    /// with the last reason each gave.
    pub(super) fn absorb(&mut self, shared: &SharedState) -> Vec<(PathBuf, String)> {
        let troubled = self.take_trouble(self.now());
        if !troubled.is_empty() {
            self.publish(shared);
        }
        troubled
    }

    /// A watch that reported trouble leaves its root unsettled, and a loss
    /// on a settled root is walked again at once (`pending`), as is one on
    /// a root that was due anyway (watchable again after it could not be
    /// watched): it stays due once its watch has ended. One that waits
    /// after a failed recovery keeps waiting. A watch that ended is dropped,
    /// so that the next sync arms another.
    fn take_trouble(&mut self, now: Instant) -> Vec<(PathBuf, String)> {
        let mut troubled = Vec::new();
        for root in &mut self.roots {
            let Some(watch) = &root.watch else {
                continue;
            };
            let word = watch.trouble.word();
            if word == root.seen {
                continue;
            }
            let reason = watch.trouble.reason();
            if !root.unsettled {
                root.pending = true;
                root.recover_after = None;
            } else if root.recover_after.is_none_or(|after| now >= after) {
                root.pending = true;
            }
            root.unsettled = true;
            root.issue = Some(events_lost(&root.path, &reason));
            root.seen = word;
            if word & ENDED != 0 {
                root.unwatch();
            }
            troubled.push((root.path.clone(), reason));
        }
        troubled
    }

    fn settle(&mut self, walk: Walk, now: Instant) {
        for armed in walk
            .armed
            .iter()
            .filter(|armed| armed.walked && armed.clean.get())
        {
            let Some(root) = self
                .roots
                .iter_mut()
                .find(|root| path_eq(&root.path, &armed.root))
            else {
                continue;
            };
            let same = root
                .watch
                .as_ref()
                .is_some_and(|watch| watch.tag.generation == armed.generation);
            if same && root.seen == armed.baseline {
                root.settle();
            }
        }
        for attempt in &walk.attempted {
            let Some(root) = self
                .roots
                .iter_mut()
                .find(|root| path_eq(&root.path, &attempt.root))
            else {
                continue;
            };
            if !root.unsettled {
                continue;
            }
            let watched = walk
                .armed
                .iter()
                .any(|armed| armed.walked && path_eq(&armed.root, &attempt.root));
            if !attempt.was_deferred && (attempt.was_pending || (attempt.was_unsettled && watched))
            {
                // The walk was to settle it and did not.
                root.pending = false;
                root.recover_after = Some(now + RECOVERY_RETRY);
            }
            // Otherwise its first loss came during the walk, or it was not
            // watched through it: walked again as soon as it can be.
        }
    }

    /// Note every watch as it is now, and the records of `roots`, about to
    /// be walked: the scan is told, as it is published, of trouble on any
    /// of the watches, and may settle only the walked roots.
    pub(super) fn begin_walk(&mut self, roots: &[PathBuf], shared: &SharedState) -> Walk {
        let mut walk = Walk {
            attempted: Vec::new(),
            armed: Vec::new(),
        };
        for root in &self.roots {
            let walked = roots.iter().any(|path| path_eq(&root.path, path));
            if walked {
                walk.attempted.push(Attempt {
                    root: root.path.clone(),
                    was_pending: root.pending,
                    was_unsettled: root.unsettled,
                    was_deferred: root.deferred,
                });
            }
            if let Some(watch) = &root.watch {
                walk.armed.push(Armed {
                    root: root.path.clone(),
                    generation: watch.tag.generation,
                    trouble: Arc::clone(&watch.trouble),
                    baseline: root.seen,
                    walked,
                    clean: Cell::new(false),
                });
            }
        }
        #[cfg(test)]
        self.run_hook(Stage::Walking, shared);
        #[cfg(not(test))]
        let _ = shared;
        walk
    }

    /// The roots to walk again for being unsettled: watched, or with a loss
    /// no walk has tried to make good yet, and not waiting after a walk
    /// that did not settle them, nor on a drive being removed.
    pub(super) fn due(&self, now: Instant) -> Vec<PathBuf> {
        self.roots
            .iter()
            .filter(|root| {
                root.unsettled
                    && (root.watch.is_some() || root.pending)
                    && root.recover_after.is_none_or(|after| now >= after)
                    && !root.leaving()
                    // Armed again first, once its last watch has closed
                    // (`ready_deferred`): walking it before that would
                    // settle nothing.
                    && !root.deferred
            })
            .map(|root| root.path.clone())
            .collect()
    }

    /// Drop the watch of `root`, and its guard, so that the next `sync`
    /// arms new ones: the volume under it may have been away (a drive
    /// removed and connected again between two polls), and an old watch
    /// then reports nothing. What it reported is about that old volume and
    /// is dropped with it: a scan of the unit follows.
    pub(super) fn rearm(&mut self, root: &Path) {
        if let Some(root) = self
            .roots
            .iter_mut()
            .find(|watched| path_eq(&watched.path, root))
        {
            root.unwatch();
            root.cell.retire_current();
            root.unguard();
        }
    }

    /// Whether any of `roots` is on a drive being removed, or removed, as
    /// its guard was told (issue #104): nothing reads it until a drive
    /// probe tells what became of it (`renew`, or its unit departs).
    pub(super) fn leaving(&self, roots: &[PathBuf]) -> bool {
        self.roots
            .iter()
            .any(|root| root.leaving() && roots.iter().any(|path| path_eq(path, &root.path)))
    }

    /// Whether any of `roots` was told its drive's removal failed.
    pub(super) fn stayed(&self, roots: &[PathBuf]) -> bool {
        self.roots.iter().any(|root| {
            root.cell.phase() == Phase::Stayed && roots.iter().any(|path| path_eq(path, &root.path))
        })
    }

    /// What the guard `epoch` of `root` was told, if it is the root's
    /// guard still: a signal of a guard since dropped says nothing.
    pub(super) fn removal(&self, root: &Path, epoch: u64) -> Option<Phase> {
        self.roots
            .iter()
            .find(|watched| path_eq(&watched.path, root))
            .filter(|watched| watched.cell.epoch() == epoch && epoch != 0)
            .map(|watched| watched.cell.phase())
    }

    /// `roots`' drive is known again after a removal it was told of (it
    /// failed, or the volume is back): their guards are dropped, and the
    /// next sync makes new ones and watches them again (issue #104). What
    /// their released watches reported (the release itself) is taken in
    /// first, and published, so the roots stay unsettled and say so until
    /// they are walked once watched.
    pub(super) fn renew(&mut self, roots: &[PathBuf], shared: &SharedState) {
        self.take_trouble(self.now());
        for root in self
            .roots
            .iter_mut()
            .filter(|root| root.leaving() && roots.iter().any(|path| path_eq(path, &root.path)))
        {
            root.unwatch();
            root.cell.retire_current();
            root.unguard();
        }
        self.publish(shared);
    }

    /// Whether a root could not be armed only because its last watch was
    /// still closing, which has ended: a sync arms it now.
    pub(super) fn ready_deferred(&self) -> bool {
        self.roots
            .iter()
            .any(|root| root.deferred && !root.cell.busy() && !root.leaving())
    }

    /// Whether `tag` is of a watch still in place: what an older watch of
    /// the root reported is not about what is watched now.
    pub(super) fn current(&self, tag: &Tag) -> bool {
        self.roots
            .iter()
            .any(|root| root.watch.as_ref().is_some_and(|watch| watch.tag == *tag))
    }

    #[cfg(test)]
    pub(super) fn is_watched(&self, root: &Path) -> bool {
        self.roots
            .iter()
            .any(|watched| path_eq(&watched.path, root) && watched.watch.is_some())
    }

    /// Write every root's `watch:` condition, and drop the others'.
    fn publish(&self, shared: &SharedState) {
        let updates = self
            .roots
            .iter()
            .map(|root| (watch_issue_key(&root.path), root.issue.clone()))
            .collect();
        if let Ok(mut state) = shared.write() {
            state.replace_watch_issues(updates, &[]);
        }
    }

    /// Guard and watch the root at `at`.
    fn arm(&mut self, at: usize) -> Arming {
        match self.guard(at) {
            true => self.watch(at),
            false => Arming::Busy,
        }
    }

    /// Make sure the root at `at` has a guard (issue #104), unless it cannot
    /// have one: then it is watched without, as before, and the log says
    /// why once. False when its last watch is still closing, which no new
    /// guard nor watch may be made before.
    fn guard(&mut self, at: usize) -> bool {
        let root = &self.roots[at];
        if root.guard.is_some() || root.unguarded {
            return true;
        }
        if root.cell.busy() {
            return false;
        }
        self.next_epoch += 1;
        let epoch = self.next_epoch;
        let root = &mut self.roots[at];
        match Guard::new(&root.cell, epoch) {
            Ok(guard) => root.guard = Some(guard),
            // Its watch cannot be armed either, and says why; a guard is
            // tried again with the next watch.
            Err(Unguarded::Open(_)) => {}
            Err(why) => {
                root.unguarded = true;
                log::info(&format!(
                    "{} is watched without a guard, so its drive cannot be removed while it is watched: {why}",
                    root.path.display()
                ));
            }
        }
        true
    }

    /// Arm a watch of the root at `at`, through its cell.
    fn watch(&mut self, at: usize) -> Arming {
        self.next_generation += 1;
        let generation = self.next_generation;
        let cell = Arc::clone(&self.roots[at].cell);
        match cell.begin_arm(generation) {
            Arm::Ready => {}
            Arm::Busy => return Arming::Busy,
            Arm::Leaving => return Arming::Leaving,
        }
        let target = self.roots[at].path.clone();
        #[cfg(test)]
        if let Some(hook) = self.arm_hook.as_mut() {
            hook(&target, &cell);
        }
        let trouble = Arc::new(Trouble::default());
        let tag = Tag {
            root: target.clone(),
            generation,
        };
        match self.watcher(&target, &tag, &trouble) {
            Err(err) => {
                cell.abort_arm(generation);
                Arming::Failed(err)
            }
            Ok(watcher) => match cell.finish_arm(generation, watcher, Arc::clone(&trouble)) {
                true => Arming::Watch(Watch { tag, trouble }),
                false => Arming::Leaving,
            },
        }
    }

    /// A watcher of `target` whose signals carry `tag` and whose trouble
    /// goes to `trouble`.
    fn watcher(
        &mut self,
        target: &Path,
        tag: &Tag,
        trouble: &Arc<Trouble>,
    ) -> notify::Result<RecommendedWatcher> {
        #[cfg(test)]
        if let Some(refuse) = self.refuse.as_mut() {
            if refuse(target) {
                return Err(notify::Error::generic("refused by the test"));
            }
        }
        let (sender, data_directory, from, record) = (
            self.sender.clone(),
            self.data_directory.clone(),
            tag.clone(),
            Arc::clone(trouble),
        );
        #[cfg(test)]
        let gate = self.gate.clone();
        let mut watcher =
            notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
                #[cfg(test)]
                if let Some(gate) = &gate {
                    gate.pass();
                }
                let (paths, report, reason) = classify(result, &from.root, &data_directory);
                if !paths.is_empty() {
                    let _ = sender.send(WatchSignal::Paths(from.clone(), paths));
                }
                record.report(report, reason);
            })?;
        watcher.watch(target, RecursiveMode::Recursive)?;
        Ok(watcher)
    }

    /// Run `hook` while each watch is being opened, before notify is asked.
    #[cfg(test)]
    pub(super) fn arm_hook_with(
        &mut self,
        hook: impl FnMut(&Path, &Arc<RootCell>) + Send + 'static,
    ) {
        self.arm_hook = Some(Box::new(hook));
    }

    /// Act on the device notification `action` as the guard of `root`
    /// would, on another thread (as the system's are); returns once it is
    /// done.
    #[cfg(test)]
    pub(super) fn notify_removal(
        &self,
        root: &Path,
        action: windows_sys::Win32::Devices::DeviceAndDriverInstallation::CM_NOTIFY_ACTION,
    ) {
        let guard = self
            .roots
            .iter()
            .find(|watched| path_eq(&watched.path, root))
            .and_then(|watched| watched.guard.as_ref())
            .expect("a guarded root");
        std::thread::scope(|scope| {
            scope.spawn(|| guard.act(action));
        });
    }

    /// Have `refuse` decide whether each watch asked of the system fails.
    #[cfg(test)]
    pub(super) fn refuse_with(&mut self, refuse: impl FnMut(&Path) -> bool + Send + 'static) {
        self.refuse = Some(Box::new(refuse));
    }

    /// Run `hook` at each `Stage`.
    #[cfg(test)]
    pub(super) fn hook_with(
        &mut self,
        hook: impl FnMut(Stage, &WatchSet, &SharedState) + Send + 'static,
    ) {
        self.hook = Some(Box::new(hook));
    }

    #[cfg(test)]
    fn run_hook(&mut self, stage: Stage, shared: &SharedState) {
        if let Some(mut hook) = self.hook.take() {
            hook(stage, self, shared);
            self.hook = Some(hook);
        }
    }

    /// Hold the callbacks of the watches armed from now on, closed, until
    /// the gate returned is opened.
    #[cfg(test)]
    pub(super) fn gate(&mut self) -> Arc<Gate> {
        let gate = Arc::new(Gate {
            closed: Mutex::new(true),
            opened: std::sync::Condvar::new(),
        });
        self.gate = Some(Arc::clone(&gate));
        gate
    }

    /// Let `by` pass, as the records count time.
    #[cfg(test)]
    pub(super) fn pass_time(&mut self, by: Duration) {
        self.skew += by;
    }

    /// Have the current watch of `root` report trouble, as its thread would.
    #[cfg(test)]
    pub(super) fn disturb(&self, root: &Path, ended: bool) {
        let watch = self
            .roots
            .iter()
            .find(|watched| path_eq(&watched.path, root))
            .and_then(|watched| watched.watch.as_ref())
            .expect("a current watch");
        let report = if ended { Report::Ended } else { Report::Missed };
        watch.trouble.report(report, "disturbed by the test".into());
    }

    /// The trouble word of the current watch of `root`.
    #[cfg(test)]
    fn trouble_word(&self, root: &Path) -> Option<u64> {
        self.roots
            .iter()
            .find(|watched| path_eq(&watched.path, root))
            .and_then(|watched| watched.watch.as_ref())
            .map(|watch| watch.trouble.word())
    }
}

fn watch_issue_key(root: &Path) -> String {
    format!("{WATCH_ISSUE}{}", identity(root))
}

fn events_lost(root: &Path, reason: &str) -> Condition {
    Condition::warning(
        code::WATCH_EVENTS_LOST,
        format!(
            "the watch of {} lost changes ({reason}); it is walked again",
            root.display()
        ),
    )
    .with_path(root.display().to_string())
}

/// Roots that need notifications: every root without the NTFS backend,
/// otherwise only roots on volumes without an active journal.
pub(super) fn watch_targets(
    roots: &[PathBuf],
    journals: &[VolumeJournal],
    ntfs_enabled: bool,
) -> Vec<PathBuf> {
    roots
        .iter()
        .filter(|root| {
            !ntfs_enabled
                || !journals.iter().any(|journal| {
                    volume_root(root).is_ok_and(|volume| path_eq(&volume, journal.volume()))
                })
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::removal::{open_alone, open_alone_once};
    use crate::windows::state::State;
    use crate::windows::test_support::TempDir;
    use crate::windows::volume::VolumeTree;
    use compass_windows::UsnCursor;
    use notify::event::{Flag, RemoveKind};
    use std::sync::RwLock;

    fn new_shared() -> SharedState {
        Arc::new(RwLock::new(State::new(Vec::new())))
    }

    fn codes(shared: &SharedState) -> Vec<String> {
        let status = shared.read().unwrap().status();
        status.conditions.into_iter().map(|c| c.code).collect()
    }

    /// A walk of `roots` that the scan published with nothing disturbed.
    fn walked(watches: &mut WatchSet, roots: &[PathBuf], shared: &SharedState) -> Walk {
        let walk = watches.begin_walk(roots, shared);
        walk.disturbed();
        walk
    }

    /// The next paths a watch reports under its root.
    fn next_paths(events: &mpsc::Receiver<WatchSignal>, name: &str) -> Tag {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match events
                .recv_timeout(left)
                .expect("the watch reported nothing")
            {
                WatchSignal::Paths(tag, paths) if paths.iter().any(|path| path.ends_with(name)) => {
                    return tag
                }
                _ => {}
            }
        }
    }

    #[test]
    fn notifications_say_what_they_mean_for_the_watch() {
        let root = PathBuf::from("D:\\watched");
        let data = PathBuf::from("D:\\watched\\data");
        let event = |kind: EventKind, path: &str| notify::Event::new(kind).add_path(path.into());
        let report = |result| classify(result, &root, &data);

        let (paths, said, _) = report(Err(notify::Error::generic("read failed")));
        assert_eq!((paths, said), (vec![], Report::Ended));
        // A rescan notice, with no path.
        let rescan = notify::Event::new(EventKind::Other).set_flag(Flag::Rescan);
        assert_eq!(report(Ok(rescan)).1, Report::Missed);
        // Flagged whatever its kind.
        let flagged = event(EventKind::Any, "D:\\watched\\a.txt").set_flag(Flag::Rescan);
        assert_eq!(report(Ok(flagged)).1, Report::Missed);
        // The watched folder itself removed, under another case and
        // separator: the watch has ended, and the removal is a change.
        let (paths, said, _) = report(Ok(event(
            EventKind::Remove(RemoveKind::Folder),
            "d:/WATCHED",
        )));
        assert_eq!(
            (paths, said),
            (vec![PathBuf::from("d:/WATCHED")], Report::Ended)
        );
        // A folder under it removed is a change only.
        let (paths, said, _) = report(Ok(event(
            EventKind::Remove(RemoveKind::Any),
            "D:\\watched\\sub",
        )));
        assert_eq!(
            (paths, said),
            (vec![PathBuf::from("D:\\watched\\sub")], Report::Fine)
        );
        // The data directory's changes are dropped.
        let (paths, said, _) = report(Ok(event(
            EventKind::Create(notify::event::CreateKind::File),
            "D:\\watched\\data\\index.db",
        )));
        assert_eq!((paths, said), (vec![], Report::Fine));
    }

    /// An error and the rescan notice that follows it (as notify 9 sends for
    /// a malformed record) leave the watch ended: the second report keeps
    /// the first one's mark.
    #[test]
    fn a_watch_once_ended_stays_ended_through_later_reports() {
        let trouble = Trouble::default();
        trouble.report(Report::Fine, String::new());
        assert_eq!(trouble.word(), 0);
        trouble.report(Report::Ended, "error".into());
        trouble.report(Report::Missed, "rescan".into());
        assert_eq!(trouble.word(), ENDED | 2);
        assert_eq!(trouble.reason(), "rescan");
    }

    #[test]
    fn a_root_watched_again_keeps_its_condition_until_walked_while_watched() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        let targets = vec![root.clone()];
        let shared = new_shared();
        let (mut watches, _events) = WatchSet::new(temp.0.join("data"));
        let now = watches.now();

        // A folder that does not exist cannot be watched.
        assert_eq!(watches.sync(&targets, &shared), targets);
        assert_eq!(codes(&shared), [code::WATCH_UNAVAILABLE]);
        assert!(watches.due(now).is_empty());

        // Watched now, but what changed meanwhile is still unseen.
        std::fs::create_dir(&root).unwrap();
        assert!(watches.sync(&targets, &shared).is_empty());
        assert_eq!(codes(&shared), [code::WATCH_UNAVAILABLE]);
        assert_eq!(watches.due(now), targets);
        assert!(watches.is_watched(&root));

        // A walk with the watch armed throughout settles it.
        let walk = walked(&mut watches, &targets, &shared);
        assert!(watches.sync_after(&targets, walk, &shared).is_empty());
        assert!(codes(&shared).is_empty());
        assert!(watches.due(now).is_empty());

        // A root no longer to be watched (a journal follows it now) is
        // forgotten, condition and all.
        let other = vec![temp.0.join("other")];
        assert_eq!(watches.sync(&other, &shared), other);
        assert!(!watches.is_watched(&root));
        watches.sync(&[], &shared);
        assert!(codes(&shared).is_empty());
        std::fs::create_dir(&other[0]).unwrap();
        assert!(watches.sync(&other, &shared).is_empty());
        assert!(watches.due(now).is_empty());
        assert!(codes(&shared).is_empty());
    }

    /// What a watch reports names it, and once the root is watched anew
    /// (its drive came back) what the old watch reported is not current.
    #[test]
    fn signals_name_their_watch_and_a_new_watch_of_the_root_outdates_them() {
        let temp = TempDir::new();
        let (first, second) = (temp.0.join("a"), temp.0.join("b"));
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let shared = new_shared();
        let (mut watches, events) = WatchSet::new(temp.0.join("data"));
        let both = vec![first.clone(), second.clone()];
        assert!(watches.sync(&both, &shared).is_empty());

        std::fs::write(second.join("new.txt"), "x").unwrap();
        let tag = next_paths(&events, "new.txt");
        assert!(path_eq(&tag.root, &second));
        assert!(watches.current(&tag));

        watches.rearm(&second);
        assert!(!watches.current(&tag));
        assert!(watches.sync(&both, &shared).is_empty());
        assert!(!watches.current(&tag), "the new watch has another tag");
        assert!(watches.is_watched(&second));
    }

    /// A watch that ends while nothing walks its root (the scan of another
    /// root, or a drive that left, syncs the watches) is replaced, and what
    /// it reported stays with the root: it says so and is due at once. What
    /// the ended watch reports later is not taken in.
    #[test]
    fn a_watch_replaced_by_a_sync_leaves_its_loss_with_its_root() {
        let temp = TempDir::new();
        let (a, b) = (temp.0.join("a"), temp.0.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let shared = new_shared();
        let (mut watches, _events) = WatchSet::new(temp.0.join("data"));
        let both = vec![a.clone(), b.clone()];
        watches.sync(&both, &shared);
        let walk = walked(&mut watches, &both, &shared);
        watches.sync_after(&both, walk, &shared);
        assert!(codes(&shared).is_empty());
        let old = watches.roots[1].watch.as_ref().unwrap();
        let (old_tag, old_trouble) = (old.tag.clone(), Arc::clone(&old.trouble));

        watches.disturb(&b, true);
        // A walk of `a` alone, as a scan of another unit.
        let walk = walked(&mut watches, std::slice::from_ref(&a), &shared);
        assert!(watches.sync_after(&both, walk, &shared).is_empty());
        assert!(!watches.current(&old_tag), "replaced");
        assert!(watches.is_watched(&b));
        assert_eq!(codes(&shared), [code::WATCH_EVENTS_LOST]);
        assert_eq!(watches.due(watches.now()), std::slice::from_ref(&b));

        // The old watch is gone; what it reports now changes nothing.
        old_trouble.report(Report::Missed, "late".into());
        assert!(watches.absorb(&shared).is_empty());
    }

    /// A walk settles a root only if the watch it began with is its watch
    /// still and reported nothing from before the walk until after it: not
    /// when it ended between the sync before the walk and the walk's
    /// snapshot, nor when it lost changes during the walk.
    #[test]
    fn a_walk_settles_only_with_one_watch_untroubled_from_before_it_to_after() {
        for when in [Stage::Synced, Stage::Walking] {
            let temp = TempDir::new();
            let root = temp.0.join("root");
            std::fs::create_dir_all(&root).unwrap();
            let targets = vec![root.clone()];
            let shared = new_shared();
            let (mut watches, _events) = WatchSet::new(temp.0.join("data"));
            watches.sync(&targets, &shared);
            let armed = Arc::new(Mutex::new(false));
            let arm = Arc::clone(&armed);
            watches.hook_with(move |stage, watches, _| {
                if stage == when && std::mem::take(&mut *arm.lock().unwrap()) {
                    watches.disturb(&watches.roots[0].path, when == Stage::Synced);
                }
            });
            *armed.lock().unwrap() = true;
            // The sync before the walk, then the walk.
            watches.sync(&targets, &shared);
            let walk = watches.begin_walk(&targets, &shared);
            let disturbed = walk.disturbed();
            assert_eq!(disturbed.len(), 1, "{when:?}");
            assert_eq!(disturbed[0].1.code, code::WATCH_EVENTS_LOST);
            watches.sync_after(&targets, walk, &shared);
            assert_eq!(codes(&shared), [code::WATCH_EVENTS_LOST], "{when:?}");
            // Its first loss: walked again at once.
            assert_eq!(watches.due(watches.now()), targets, "{when:?}");
        }
    }

    /// A root watchable again after it could not be watched is due; if its
    /// new watch ends before it is walked, it stays due, and one clean walk
    /// under the next watch settles it.
    #[test]
    fn a_root_due_when_its_new_watch_ends_stays_due() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let targets = vec![root.clone()];
        let shared = new_shared();
        let (mut watches, _events) = WatchSet::new(temp.0.join("data"));
        let mut asked = 0;
        watches.refuse_with(move |_| {
            asked += 1;
            asked == 1
        });
        assert_eq!(watches.sync(&targets, &shared), targets);
        assert!(watches.sync(&targets, &shared).is_empty());
        assert_eq!(watches.due(watches.now()), targets);

        watches.disturb(&root, true);
        assert_eq!(watches.absorb(&shared).len(), 1);
        assert!(!watches.is_watched(&root));
        assert_eq!(watches.due(watches.now()), targets, "still due");

        watches.sync(&targets, &shared);
        let walk = walked(&mut watches, &targets, &shared);
        watches.sync_after(&targets, walk, &shared);
        assert!(codes(&shared).is_empty());
        assert!(watches.due(watches.now()).is_empty());
    }

    /// A walk that was to settle a root and did not leaves it waiting
    /// `RECOVERY_RETRY`, condition kept; a watch that ends meanwhile and is
    /// replaced does not cut the wait short, but a root watchable again
    /// after it could not be watched is walked at once (issue #93).
    #[test]
    fn a_failed_recovery_waits_unless_the_root_becomes_watchable_again() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let targets = vec![root.clone()];
        let shared = new_shared();
        let (mut watches, _events) = WatchSet::new(temp.0.join("data"));
        watches.sync(&targets, &shared);
        watches.disturb(&root, false);
        watches.absorb(&shared);
        assert_eq!(watches.due(watches.now()), targets);

        // The recovery walk is disturbed too.
        let walk = watches.begin_walk(&targets, &shared);
        watches.disturb(&root, false);
        walk.disturbed();
        watches.sync_after(&targets, walk, &shared);
        assert!(watches.due(watches.now()).is_empty());
        assert_eq!(codes(&shared), [code::WATCH_EVENTS_LOST]);

        // Its next watch ends and is replaced: still waiting.
        watches.disturb(&root, true);
        watches.absorb(&shared);
        assert!(!watches.is_watched(&root));
        watches.sync(&targets, &shared);
        assert!(watches.is_watched(&root));
        assert!(watches.due(watches.now()).is_empty());
        assert!(watches.due(watches.now() + RECOVERY_RETRY) == targets);

        // It cannot be watched for a while, then can: walked at once.
        let refusing = Arc::new(Mutex::new(false));
        let refuse = Arc::clone(&refusing);
        watches.refuse_with(move |_| *refuse.lock().unwrap());
        watches.disturb(&root, true);
        watches.absorb(&shared);
        *refusing.lock().unwrap() = true;
        assert_eq!(watches.sync(&targets, &shared), targets);
        assert_eq!(codes(&shared), [code::WATCH_UNAVAILABLE]);
        assert!(watches.due(watches.now()).is_empty());
        *refusing.lock().unwrap() = false;
        assert!(watches.sync(&targets, &shared).is_empty());
        assert_eq!(watches.due(watches.now()), targets);
        let walk = walked(&mut watches, &targets, &shared);
        watches.sync_after(&targets, walk, &shared);
        assert!(codes(&shared).is_empty());
        assert!(watches.due(watches.now()).is_empty());
    }

    /// A watched folder removed ends its watch; it cannot be watched while
    /// it is gone, and once made again it is watched anew, unsettled until
    /// walked, and its new watch reports what changes in it.
    #[test]
    fn a_watched_folder_removed_ends_its_watch_and_is_watched_once_back() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let targets = vec![root.clone()];
        let shared = new_shared();
        let (mut watches, events) = WatchSet::new(temp.0.join("data"));
        watches.sync(&targets, &shared);
        let walk = walked(&mut watches, &targets, &shared);
        watches.sync_after(&targets, walk, &shared);
        let old = watches.roots[0].watch.as_ref().unwrap().tag.clone();

        std::fs::remove_dir_all(&root).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while watches
            .trouble_word(&root)
            .is_some_and(|word| word & ENDED == 0)
        {
            assert!(Instant::now() < deadline, "the removal was not reported");
            std::thread::sleep(Duration::from_millis(20));
        }
        let troubled = watches.absorb(&shared);
        assert_eq!(troubled.len(), 1);
        assert!(!watches.is_watched(&root));
        assert_eq!(codes(&shared), [code::WATCH_EVENTS_LOST]);
        // Walked once, unwatched, though no watch is left.
        assert_eq!(watches.due(watches.now()), targets);

        assert_eq!(watches.sync(&targets, &shared), targets);
        assert_eq!(codes(&shared), [code::WATCH_UNAVAILABLE]);
        let walk = walked(&mut watches, &targets, &shared);
        assert_eq!(watches.sync_after(&targets, walk, &shared), targets);
        assert!(
            watches.due(watches.now()).is_empty(),
            "the attempt is spent"
        );

        std::fs::create_dir_all(&root).unwrap();
        assert!(watches.sync(&targets, &shared).is_empty());
        assert_eq!(watches.due(watches.now()), targets);
        std::fs::write(root.join("after.txt"), "x").unwrap();
        let tag = next_paths(&events, "after.txt");
        assert!(watches.current(&tag));
        assert_ne!(tag, old);
    }

    /// Changes beyond what the watch's buffer holds while its thread is
    /// busy are lost, and the watch says so (issue #99): notify 8 did not.
    /// The callback is held while the files are made, so that Windows has
    /// to keep them.
    #[test]
    fn an_overflowing_watch_reports_lost_changes() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let targets = vec![root.clone()];
        let shared = new_shared();
        let (mut watches, _events) = WatchSet::new(temp.0.join("data"));
        let gate = watches.gate();
        struct Open(Arc<Gate>);
        impl Drop for Open {
            fn drop(&mut self) {
                self.0.open();
            }
        }
        let open = Open(gate);
        watches.sync(&targets, &shared);
        // Far more than 64 KiB of records: each takes 12 bytes and its name.
        for file in 0..5000 {
            let name = format!("a-file-name-long-enough-to-fill-the-buffer-{file:05}.txt");
            std::fs::write(root.join(name), "").unwrap();
        }
        drop(open);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(word) = watches.trouble_word(&root) {
                if word != 0 {
                    assert_eq!(
                        word & ENDED,
                        0,
                        "{}",
                        watches.roots[0].watch.as_ref().unwrap().trouble.reason()
                    );
                    break;
                }
            }
            assert!(Instant::now() < deadline, "no lost changes were reported");
            std::thread::sleep(Duration::from_millis(20));
        }
        watches.absorb(&shared);
        assert_eq!(codes(&shared), [code::WATCH_EVENTS_LOST]);
        assert!(
            watches.is_watched(&root),
            "an overflow does not end the watch"
        );
    }

    /// Watches dropped while their folders are removed never get stuck
    /// (issue #108). notify 8.2.1 could re-arm a dropped watch's read on its
    /// closed handle, which Windows may already have given to the removal's
    /// own open of a folder: both then waited on each other for good
    /// (notify-rs/notify#1051, fixed in 8.2.2). Being a race, it shows only
    /// over many rounds: `COMPASS_WATCH_CHURN_SECS` of them (default 20),
    /// failing once a worker makes no progress for
    /// `COMPASS_WATCH_CHURN_STUCK_SECS` (default 30).
    #[test]
    #[ignore = "a stress run of many seconds; see DEVELOPMENT.md"]
    fn watch_churn_dropped_watches_never_get_stuck() {
        use std::sync::atomic::AtomicUsize;
        let seconds = |name: &str, default: u64| {
            let value = std::env::var(name)
                .ok()
                .and_then(|value| value.parse().ok());
            Duration::from_secs(value.unwrap_or(default))
        };
        let run_for = seconds("COMPASS_WATCH_CHURN_SECS", 20);
        let stuck_after = seconds("COMPASS_WATCH_CHURN_STUCK_SECS", 30);
        assert!(
            !run_for.is_zero(),
            "COMPASS_WATCH_CHURN_SECS must be above 0"
        );
        const WORKERS: usize = 12;
        let temp = TempDir::new();
        let rounds: Arc<Vec<AtomicUsize>> =
            Arc::new((0..WORKERS).map(|_| AtomicUsize::new(0)).collect());
        let until = Instant::now() + run_for;
        let workers: Vec<_> = (0..WORKERS)
            .map(|worker| {
                let (rounds, base) = (Arc::clone(&rounds), temp.0.clone());
                std::thread::spawn(move || {
                    let shared = new_shared();
                    // Signals are not read: none is kept.
                    let (mut watches, events) = WatchSet::new(base.join("data"));
                    drop(events);
                    let mut round = 0;
                    while Instant::now() < until {
                        let folder = base.join(format!("w{worker}-{round}"));
                        std::fs::create_dir_all(&folder).unwrap();
                        let only = [folder.clone()];
                        assert!(watches.sync(&only, &shared).is_empty());
                        // Reads that complete, so that one may be queued
                        // when the watch is dropped.
                        for file in 0..20 {
                            std::fs::write(folder.join(format!("{file}.txt")), "x").unwrap();
                        }
                        watches.sync(&[], &shared);
                        let _ = std::fs::remove_dir_all(&folder);
                        round += 1;
                        rounds[worker].store(round, Ordering::Relaxed);
                    }
                })
            })
            .collect();
        let mut last: Vec<(usize, Instant)> = vec![(0, Instant::now()); WORKERS];
        while !workers.iter().all(|worker| worker.is_finished()) {
            std::thread::sleep(Duration::from_millis(100));
            for (worker, (seen, since)) in last.iter_mut().enumerate() {
                let now = rounds[worker].load(Ordering::Relaxed);
                if now != *seen {
                    (*seen, *since) = (now, Instant::now());
                } else if !workers[worker].is_finished() && since.elapsed() >= stuck_after {
                    // Removing the folders now could get stuck the same way.
                    let left = temp.0.clone();
                    std::mem::forget(temp);
                    panic!(
                        "worker {worker} is stuck after {now} rounds; {} is left",
                        left.display()
                    );
                }
            }
        }
        for worker in workers {
            worker.join().unwrap();
        }
        let total: usize = rounds
            .iter()
            .map(|round| round.load(Ordering::Relaxed))
            .sum();
        println!("{total} rounds over {WORKERS} workers");
        assert!(total > 0, "no round ran");
    }

    /// A root whose drive is about to be removed (issue #104) has its watch
    /// and its guard's handle closed before the callback returns; it is
    /// neither watched again nor said to be unwatchable, nor due, while its
    /// drive is leaving, and says it lost changes. Once the removal has
    /// failed and its guard is renewed, it is watched again and walked once.
    #[test]
    fn a_root_whose_drive_is_being_removed_is_released_and_left_alone() {
        use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
            CM_NOTIFY_ACTION_DEVICEQUERYREMOVE, CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED,
        };
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let targets = vec![root.clone()];
        let shared = new_shared();
        let (mut watches, events) = WatchSet::new(temp.0.join("data"));
        watches.sync(&targets, &shared);
        let walk = walked(&mut watches, &targets, &shared);
        watches.sync_after(&targets, walk, &shared);
        assert!(watches.is_watched(&root) && codes(&shared).is_empty());
        assert!(open_alone_once(&root).is_err(), "watched and guarded");

        watches.notify_removal(&root, CM_NOTIFY_ACTION_DEVICEQUERYREMOVE);
        open_alone(&root).expect("released before the callback returned");
        let epoch = events
            .try_iter()
            .find_map(|signal| match signal {
                WatchSignal::Removal(_, epoch) => Some(epoch),
                _ => None,
            })
            .expect("the removal is signalled");
        assert_eq!(watches.removal(&root, epoch), Some(Phase::Leaving));
        assert_eq!(watches.removal(&root, epoch + 1), None, "another guard's");
        assert!(watches.leaving(&targets));
        watches.absorb(&shared);
        assert_eq!(codes(&shared), [code::WATCH_EVENTS_LOST]);
        assert!(watches.sync(&targets, &shared).is_empty());
        assert!(!watches.is_watched(&root));
        open_alone(&root).expect("not watched again");
        assert_eq!(codes(&shared), [code::WATCH_EVENTS_LOST]);
        assert!(watches.due(watches.now()).is_empty());

        watches.notify_removal(&root, CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED);
        assert!(watches.stayed(&targets));
        watches.renew(&targets, &shared);
        assert!(!watches.leaving(&targets));
        assert!(watches.sync(&targets, &shared).is_empty());
        assert!(watches.is_watched(&root));
        assert_eq!(watches.due(watches.now()), targets);
        let walk = walked(&mut watches, &targets, &shared);
        watches.sync_after(&targets, walk, &shared);
        assert!(codes(&shared).is_empty());
    }

    /// A root dropped from the targets while its watch cannot close yet
    /// (notify's thread is held in an event), then wanted again, is not
    /// guarded nor watched until that close is done (issue #104): it says
    /// so meanwhile, and once the close is done it is ready to be armed,
    /// due at once.
    #[test]
    fn a_root_watched_again_waits_for_its_last_watch_to_close() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let targets = vec![root.clone()];
        let shared = new_shared();
        let (mut watches, events) = WatchSet::new(temp.0.join("data"));
        let gate = watches.gate();
        watches.sync(&targets, &shared);
        let walk = walked(&mut watches, &targets, &shared);
        watches.sync_after(&targets, walk, &shared);
        // An event the watch's thread is held in: its close waits for it.
        std::fs::write(root.join("held.txt"), "x").unwrap();
        std::thread::sleep(Duration::from_millis(200));

        watches.sync(&[], &shared);
        assert_eq!(watches.retiring.len(), 1);
        assert_eq!(watches.sync(&targets, &shared), targets);
        assert!(watches.retiring.is_empty(), "its cell was taken back");
        assert!(!watches.is_watched(&root));
        assert!(watches.roots[0].guard.is_none(), "nor guarded");
        assert_eq!(codes(&shared), [code::WATCH_UNAVAILABLE]);
        assert!(!watches.ready_deferred());
        // Not waited for again.
        let started = Instant::now();
        watches.sync(&targets, &shared);
        assert!(started.elapsed() < CLOSE_GRACE);

        gate.open();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !watches.ready_deferred() {
            assert!(Instant::now() < deadline, "the close never ended");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(events
            .try_iter()
            .any(|signal| matches!(signal, WatchSignal::Idle)));
        assert!(watches.sync(&targets, &shared).is_empty());
        assert!(watches.is_watched(&root) && watches.roots[0].guard.is_some());
        assert!(!watches.ready_deferred());
        assert_eq!(watches.due(watches.now()), targets);
    }

    /// Wait until a sync can arm the deferred roots.
    fn until_ready(watches: &WatchSet) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !watches.ready_deferred() {
            assert!(Instant::now() < deadline, "the close never ended");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A root whose arm waited for a close and then fails for real is
    /// refused like any other: no longer ready to be armed, so it is not
    /// tried again on every pass of the scanner.
    #[test]
    fn a_deferred_root_that_then_cannot_be_watched_is_no_longer_deferred() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let targets = vec![root.clone()];
        let shared = new_shared();
        let (mut watches, _events) = WatchSet::new(temp.0.join("data"));
        let gate = watches.gate();
        watches.sync(&targets, &shared);
        std::fs::write(root.join("held.txt"), "x").unwrap();
        std::thread::sleep(Duration::from_millis(200));
        watches.rearm(&root);
        assert_eq!(watches.sync(&targets, &shared), targets);
        assert!(watches.roots[0].deferred);

        gate.open();
        until_ready(&watches);
        watches.refuse_with(|_| true);
        assert_eq!(watches.sync(&targets, &shared), targets);
        assert!(!watches.ready_deferred());
        assert_eq!(codes(&shared), [code::WATCH_UNAVAILABLE]);
    }

    /// A root whose watch ended, and cannot close yet, is walked once (its
    /// unit's scan was asked for), and then is not due again while its
    /// arm waits: once the close is done and it is armed, it is due, once.
    #[test]
    fn a_root_waiting_for_a_close_is_not_due_again_until_armed() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let targets = vec![root.clone()];
        let shared = new_shared();
        let (mut watches, _events) = WatchSet::new(temp.0.join("data"));
        let gate = watches.gate();
        watches.sync(&targets, &shared);
        let walk = walked(&mut watches, &targets, &shared);
        watches.sync_after(&targets, walk, &shared);
        std::fs::write(root.join("held.txt"), "x").unwrap();
        std::thread::sleep(Duration::from_millis(200));
        watches.disturb(&root, true);
        watches.absorb(&shared);
        assert_eq!(watches.due(watches.now()), targets, "asked for once");

        // That scan: its watch cannot be armed before the close is done.
        watches.sync(&targets, &shared);
        let walk = walked(&mut watches, &targets, &shared);
        watches.sync_after(&targets, walk, &shared);
        assert!(watches.roots[0].deferred);
        assert!(watches.due(watches.now()).is_empty(), "not walked again");

        gate.open();
        until_ready(&watches);
        assert!(watches.sync(&targets, &shared).is_empty());
        assert_eq!(watches.due(watches.now()), targets, "walked once armed");
        let walk = walked(&mut watches, &targets, &shared);
        watches.sync_after(&targets, walk, &shared);
        assert!(watches.due(watches.now()).is_empty());
        assert!(codes(&shared).is_empty());
    }

    /// A recovery walk whose watch ended during it earns its wait
    /// (`RECOVERY_RETRY`), even if that watch takes long to close and the
    /// next one is armed only once it is: the wait is kept.
    #[test]
    fn a_slow_close_keeps_the_wait_a_failed_recovery_earned() {
        let temp = TempDir::new();
        let root = temp.0.join("root");
        std::fs::create_dir_all(&root).unwrap();
        let targets = vec![root.clone()];
        let shared = new_shared();
        let (mut watches, _events) = WatchSet::new(temp.0.join("data"));
        let gate = watches.gate();
        watches.sync(&targets, &shared);
        watches.disturb(&root, false);
        watches.absorb(&shared);
        assert_eq!(watches.due(watches.now()), targets);
        // An event its thread is held in, so that its close waits.
        std::fs::write(root.join("held.txt"), "x").unwrap();
        std::thread::sleep(Duration::from_millis(200));

        // The recovery walk, during which the watch ends.
        let walk = watches.begin_walk(&targets, &shared);
        watches.disturb(&root, true);
        walk.disturbed();
        watches.sync_after(&targets, walk, &shared);
        assert!(watches.roots[0].deferred, "its close is slow");

        gate.open();
        until_ready(&watches);
        assert!(watches.sync(&targets, &shared).is_empty());
        assert!(watches.is_watched(&root));
        assert!(watches.due(watches.now()).is_empty(), "the wait is kept");
        assert_eq!(watches.due(watches.now() + RECOVERY_RETRY), targets);
    }

    /// A watch opened while its root's drive began to be removed is closed
    /// at once, off the syncing thread, which goes on to the other roots;
    /// the root is neither watched nor said to be unwatchable.
    #[test]
    fn a_watch_opened_as_its_drive_leaves_is_closed_and_the_sync_goes_on() {
        let temp = TempDir::new();
        let (leaving, other) = (temp.0.join("leaving"), temp.0.join("other"));
        std::fs::create_dir_all(&leaving).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let targets = vec![leaving.clone(), other.clone()];
        let shared = new_shared();
        let (mut watches, _events) = WatchSet::new(temp.0.join("data"));
        let marked = leaving.clone();
        watches.arm_hook_with(move |root, cell| {
            if path_eq(root, &marked) {
                cell.mark_leaving();
            }
        });
        assert!(watches.sync(&targets, &shared).is_empty());
        assert!(!watches.is_watched(&leaving));
        assert!(watches.is_watched(&other));
        assert!(codes(&shared).is_empty());
        assert!(watches.roots[0]
            .cell
            .wait_idle(Instant::now() + Duration::from_secs(10)));
        open_alone(&leaving).expect("the late watch was closed");
    }

    #[test]
    fn watch_targets_skip_roots_on_journaled_volumes() {
        let journals = vec![VolumeJournal::new(
            PathBuf::from("C:\\"),
            UsnCursor {
                journal_id: 0,
                next_usn: 0,
            },
            VolumeTree::new(PathBuf::from("C:\\"), 5),
        )];
        let roots = vec![PathBuf::from("c:\\Users"), PathBuf::from("D:\\data")];
        assert_eq!(
            watch_targets(&roots, &journals, true),
            vec![PathBuf::from("D:\\data")]
        );
        assert_eq!(watch_targets(&roots, &journals, false), roots);
        assert_eq!(watch_targets(&roots, &[], true), roots);
    }
}
