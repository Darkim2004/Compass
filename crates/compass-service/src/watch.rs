use super::journal::VolumeJournal;
use super::root_cell::{Arm, Phase, RootCell, Unguarded};
use super::scope::{identity, path_eq, path_is_under};
use super::state::{SharedState, WATCH_ISSUE};
use super::units::Unit;
use crate::log;
use crate::platform::{Guard, Pin, TreeWatcher, WatchLimits};
use compass_core::condition::code;
use compass_core::{native, Condition};
use std::cell::Cell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

pub(super) const RECOVERY_RETRY: Duration = Duration::from_secs(15 * 60);

const CLOSE_GRACE: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Tag {
    pub(super) root: PathBuf,
    pub(super) generation: u64,
}

#[derive(Debug, Default)]
pub(super) struct Changed {
    pub(super) paths: HashSet<PathBuf>,
    // Nothing below them has to be read again.
    pub(super) folders: HashSet<PathBuf>,
}

impl Changed {
    #[cfg(any(windows, test))]
    pub(super) fn at(paths: impl IntoIterator<Item = PathBuf>) -> Self {
        Self {
            paths: paths.into_iter().collect(),
            folders: HashSet::new(),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.folders.is_empty()
    }

    pub(super) fn extend(&mut self, more: Self) {
        self.paths.extend(more.paths);
        self.folders.extend(more.folders);
    }

    pub(super) fn retain(&mut self, keep: impl Fn(&Path) -> bool) {
        self.paths.retain(|path| keep(path));
        self.folders.retain(|path| keep(path));
    }
}

#[derive(Debug)]
pub(super) enum WatchSignal {
    Changes(Tag, Changed),
    Removal(PathBuf, u64),
    Idle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Report {
    Fine,
    Missed,
    Ended,
}

const ENDED: u64 = 1 << 63;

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

struct Watch {
    tag: Tag,
    trouble: Arc<Trouble>,
    follows_the_disk: bool,
}

struct Root {
    path: PathBuf,
    cell: Arc<RootCell>,
    guard: Option<Guard>,
    unguarded: bool,
    watch: Option<Watch>,
    seen: u64,
    unsettled: bool,
    pending: bool,
    refused: bool,
    deferred: bool,
    recover_after: Option<Instant>,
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

    fn unwatch(&mut self) {
        if let Some(watch) = self.watch.take() {
            self.cell.retire(watch.tag.generation);
        }
    }

    fn unguard(&mut self) {
        self.guard = None;
        self.unguarded = false;
    }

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

pub(super) struct Walk {
    attempted: Vec<Attempt>,
    armed: Vec<Armed>,
}

struct Attempt {
    root: PathBuf,
    was_pending: bool,
    was_unsettled: bool,
    was_deferred: bool,
}

enum Arming {
    Watch(Watch),
    Busy,
    Leaving,
    Failed(anyhow::Error),
}

struct Armed {
    root: PathBuf,
    generation: u64,
    trouble: Arc<Trouble>,
    baseline: u64,
    walked: bool,
    clean: Cell<bool>,
}

impl Walk {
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

    pub(super) fn leave_out(&mut self, unit_roots: &[PathBuf]) {
        let out = |root: &Path| unit_roots.iter().any(|path| path_eq(path, root));
        self.attempted.retain(|attempt| !out(&attempt.root));
        for armed in &mut self.armed {
            armed.walked &= !out(&armed.root);
        }
    }
}

pub(super) struct WatchSet {
    sender: mpsc::Sender<WatchSignal>,
    data_directory: PathBuf,
    limits: WatchLimits,
    roots: Vec<Root>,
    retiring: Vec<Arc<RootCell>>,
    next_generation: u64,
    next_epoch: u64,
    #[cfg(test)]
    refuse: Option<Box<Refusal>>,
    #[cfg(test)]
    hook: Option<Box<Hook>>,
    #[cfg(test)]
    gate: Option<Arc<Gate>>,
    #[cfg(test)]
    arm_hook: Option<Box<ArmHook>>,
    #[cfg(test)]
    skew: Duration,
}

#[cfg(test)]
type Refusal = dyn FnMut(&Path) -> bool + Send;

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
    pub(super) fn new(
        data_directory: PathBuf,
        limits: WatchLimits,
    ) -> (Self, mpsc::Receiver<WatchSignal>) {
        let (sender, receiver) = mpsc::channel::<WatchSignal>();
        let watches = Self {
            sender,
            data_directory: native::text_path(&data_directory),
            limits,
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

    pub(super) fn now(&self) -> Instant {
        #[cfg(test)]
        return Instant::now() + self.skew;
        #[cfg(not(test))]
        Instant::now()
    }

    pub(super) fn sync(&mut self, targets: &[PathBuf], shared: &SharedState) -> Vec<PathBuf> {
        self.sync_walked(targets, None, shared)
    }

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
            if root.watch.is_some() || root.leaving() {
                continue;
            }
            let mut armed = self.arm(at);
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
                    if std::mem::take(&mut root.refused) {
                        root.recover_after = None;
                    }
                }
                Arming::Leaving => {}
                Arming::Busy => {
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
                    root.deferred = false;
                    root.refused = true;
                    root.unsettled = true;
                    root.issue = Some(
                        Condition::warning(
                            code::WATCH_UNAVAILABLE,
                            format!("cannot watch {}: {err:#}", target.display()),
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

    pub(super) fn verify(&self) {
        for root in &self.roots {
            root.cell.verify();
        }
    }

    pub(super) fn absorb(&mut self, shared: &SharedState) -> Vec<(PathBuf, String)> {
        let troubled = self.take_trouble(self.now());
        if !troubled.is_empty() {
            self.publish(shared);
        }
        troubled
    }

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
                root.pending = false;
                root.recover_after = Some(now + RECOVERY_RETRY);
            }
        }
    }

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

    pub(super) fn due(&self, now: Instant) -> Vec<PathBuf> {
        self.roots
            .iter()
            .filter(|root| {
                root.unsettled
                    && (root.watch.is_some() || root.pending)
                    && root.recover_after.is_none_or(|after| now >= after)
                    && !root.leaving()
                    && !root.deferred
            })
            .map(|root| root.path.clone())
            .collect()
    }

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

    pub(super) fn rewatch(&mut self, root: &Path) {
        if let Some(root) = self
            .roots
            .iter_mut()
            .find(|watched| path_eq(&watched.path, root))
        {
            root.unwatch();
            root.cell.retire_current();
            // A guard is kept: it may have been told of a removal.
            if root.guard.is_none() {
                root.unguarded = false;
            }
        }
    }

    pub(super) fn leaving(&self, roots: &[PathBuf]) -> bool {
        self.roots
            .iter()
            .any(|root| root.leaving() && roots.iter().any(|path| path_eq(path, &root.path)))
    }

    pub(super) fn stayed(&self, roots: &[PathBuf]) -> bool {
        self.roots.iter().any(|root| {
            root.cell.phase() == Phase::Stayed && roots.iter().any(|path| path_eq(path, &root.path))
        })
    }

    pub(super) fn removal(&self, root: &Path, epoch: u64) -> Option<Phase> {
        self.roots
            .iter()
            .find(|watched| path_eq(&watched.path, root))
            .filter(|watched| watched.cell.epoch() == epoch && epoch != 0)
            .map(|watched| watched.cell.phase())
    }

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

    pub(super) fn ready_deferred(&self) -> bool {
        self.roots
            .iter()
            .any(|root| root.deferred && !root.cell.busy() && !root.leaving())
    }

    pub(super) fn follows_the_disk(&self, root: &Path) -> bool {
        self.roots.iter().any(|watched| {
            let watch = watched.watch.as_ref();
            path_eq(&watched.path, root) && watch.is_some_and(|watch| watch.follows_the_disk)
        })
    }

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

    fn arm(&mut self, at: usize) -> Arming {
        match self.guard(at) {
            true => self.watch(at),
            false => Arming::Busy,
        }
    }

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
        // Before the watch, so that a folder renamed between the two is seen to have moved.
        let pin = Pin::of(&target);
        match self.watcher(&target, &tag, &trouble) {
            Err(err) => {
                cell.abort_arm(generation, pin);
                Arming::Failed(err)
            }
            Ok(watcher) => {
                let follows_the_disk = watcher.follows_the_disk();
                match cell.finish_arm(generation, watcher, pin, Arc::clone(&trouble)) {
                    true => Arming::Watch(Watch {
                        tag,
                        trouble,
                        follows_the_disk,
                    }),
                    false => Arming::Leaving,
                }
            }
        }
    }

    fn watcher(
        &mut self,
        target: &Path,
        tag: &Tag,
        trouble: &Arc<Trouble>,
    ) -> anyhow::Result<TreeWatcher> {
        #[cfg(test)]
        if let Some(refuse) = self.refuse.as_mut() {
            if refuse(target) {
                anyhow::bail!("refused by the test");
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
        TreeWatcher::arm(target, &self.limits, move |mut changed, report, reason| {
            #[cfg(test)]
            if let Some(gate) = &gate {
                gate.pass();
            }
            changed.retain(|path| !path_is_under(path, &data_directory));
            if !changed.is_empty() {
                let _ = sender.send(WatchSignal::Changes(from.clone(), changed));
            }
            record.report(report, reason);
        })
    }

    #[cfg(test)]
    pub(super) fn arm_hook_with(
        &mut self,
        hook: impl FnMut(&Path, &Arc<RootCell>) + Send + 'static,
    ) {
        self.arm_hook = Some(Box::new(hook));
    }

    #[cfg(all(test, windows))]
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

    #[cfg(test)]
    pub(super) fn refuse_with(&mut self, refuse: impl FnMut(&Path) -> bool + Send + 'static) {
        self.refuse = Some(Box::new(refuse));
    }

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

    #[cfg(test)]
    pub(super) fn gate(&mut self) -> Arc<Gate> {
        let gate = Arc::new(Gate {
            closed: Mutex::new(true),
            opened: std::sync::Condvar::new(),
        });
        self.gate = Some(Arc::clone(&gate));
        gate
    }

    #[cfg(test)]
    pub(super) fn pass_time(&mut self, by: Duration) {
        self.skew += by;
    }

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

pub(super) fn watch_targets(
    units: &[Unit],
    journals: &[VolumeJournal],
    ntfs_enabled: bool,
) -> Vec<PathBuf> {
    units
        .iter()
        .filter(|unit| {
            !ntfs_enabled
                || !journals
                    .iter()
                    .any(|journal| VolumeJournal::volume_key(journal.volume()) == unit.key)
        })
        .flat_map(|unit| unit.roots.iter().cloned())
        .collect()
}

#[cfg(test)]
mod tests;
