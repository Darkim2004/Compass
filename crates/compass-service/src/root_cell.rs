use super::watch::{Report, Trouble, WatchSignal};
use crate::log;
use crate::platform::Pin;
use notify::{RecommendedWatcher, Watcher};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    Active,
    Leaving,
    Gone,
    Stayed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Arm {
    Ready,
    Busy,
    Leaving,
}

pub(super) struct Watching {
    pin: Option<Pin>,
    watcher: RecommendedWatcher,
}

struct Current {
    generation: u64,
    watching: Watching,
    trouble: Arc<Trouble>,
}

struct CellState {
    epoch: u64,
    phase: Phase,
    current: Option<Current>,
    opening: Option<u64>,
    closing: usize,
}

impl CellState {
    fn busy(&self) -> bool {
        self.opening.is_some() || self.closing > 0
    }
}

pub(super) struct RootCell {
    root: PathBuf,
    sender: mpsc::Sender<WatchSignal>,
    state: Mutex<CellState>,
    idle: Condvar,
}

impl RootCell {
    pub(super) fn new(root: &Path, sender: mpsc::Sender<WatchSignal>) -> Arc<Self> {
        Arc::new(Self {
            root: root.to_path_buf(),
            sender,
            state: Mutex::new(CellState {
                epoch: 0,
                phase: Phase::Active,
                current: None,
                opening: None,
                closing: 0,
            }),
            idle: Condvar::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, CellState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    pub(super) fn busy(&self) -> bool {
        self.lock().busy()
    }

    pub(super) fn phase(&self) -> Phase {
        self.lock().phase
    }

    pub(super) fn epoch(&self) -> u64 {
        self.lock().epoch
    }

    pub(super) fn begin_arm(&self, generation: u64) -> Arm {
        let mut state = self.lock();
        if state.phase != Phase::Active {
            return Arm::Leaving;
        }
        if state.current.is_some() || state.busy() {
            return Arm::Busy;
        }
        state.opening = Some(generation);
        Arm::Ready
    }

    pub(super) fn abort_arm(&self, generation: u64, pin: Option<Pin>) {
        // Before the arm ends, so that a removal waiting for it finds no handle open.
        drop(pin);
        let mut state = self.lock();
        if state.opening == Some(generation) {
            state.opening = None;
            self.idle.notify_all();
        }
    }

    pub(super) fn finish_arm(
        self: &Arc<Self>,
        generation: u64,
        watcher: RecommendedWatcher,
        pin: Option<Pin>,
        trouble: Arc<Trouble>,
    ) -> bool {
        let watching = Watching { pin, watcher };
        let mut state = self.lock();
        let ours = state.opening == Some(generation);
        if ours {
            state.opening = None;
        }
        if ours && state.phase == Phase::Active && state.current.is_none() {
            state.current = Some(Current {
                generation,
                watching,
                trouble,
            });
            self.idle.notify_all();
            return true;
        }
        state.closing += 1;
        drop(state);
        RootCell::close(self, watching);
        false
    }

    pub(super) fn verify(&self) {
        let state = self.lock();
        let Some(current) = &state.current else {
            return;
        };
        if let Some(reason) = current.watching.pin.as_ref().and_then(Pin::lost) {
            current.trouble.report(Report::Ended, reason.into());
        }
    }

    pub(super) fn retire(self: &Arc<Self>, generation: u64) {
        let state = self.lock();
        if state
            .current
            .as_ref()
            .is_some_and(|current| current.generation == generation)
        {
            self.retire_locked(state);
        } else {
            drop(state);
        }
    }

    pub(super) fn retire_current(self: &Arc<Self>) {
        let state = self.lock();
        self.retire_locked(state);
    }

    fn retire_locked(self: &Arc<Self>, mut state: MutexGuard<'_, CellState>) {
        if let Some(current) = state.current.take() {
            state.closing += 1;
            drop(state);
            RootCell::close(self, current.watching);
        }
    }

    pub(super) fn close(cell: &Arc<Self>, watching: Watching) {
        let slot = Arc::new(Mutex::new(Some(watching)));
        let (closer, held) = (Arc::clone(cell), Arc::clone(&slot));
        let spawned = std::thread::Builder::new()
            .name("compass-watch-close".into())
            .spawn(move || {
                let taken = held.lock().unwrap_or_else(PoisonError::into_inner).take();
                if let Some(watching) = taken {
                    closer.closed(watching);
                }
            });
        if let Err(err) = spawned {
            log::warn(&format!(
                "cannot start a thread to close the watch of {}: {err}; it is closed in place",
                cell.root.display()
            ));
            let taken = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(watching) = taken {
                cell.closed(watching);
            }
        }
    }

    fn closed(&self, watching: Watching) {
        let Watching { pin, mut watcher } = watching;
        // First, so that a watcher that never finishes closing strands no second handle.
        drop(pin);
        // An error means notify had ended the watch already: nothing is left to close.
        let _ = watcher.unwatch(&self.root);
        drop(watcher);
        self.done_closing();
    }

    fn done_closing(&self) {
        let mut state = self.lock();
        state.closing = state.closing.saturating_sub(1);
        let idle = !state.busy();
        self.idle.notify_all();
        drop(state);
        if idle {
            let _ = self.sender.send(WatchSignal::Idle);
        }
    }

    #[cfg(test)]
    pub(super) fn mark_leaving(&self) {
        self.lock().phase = Phase::Leaving;
    }

    pub(super) fn enroll(&self, epoch: u64) {
        let mut state = self.lock();
        state.epoch = epoch;
        state.phase = Phase::Active;
    }

    pub(super) fn discharge(&self, epoch: u64) {
        let mut state = self.lock();
        if state.epoch == epoch {
            state.epoch = 0;
            state.phase = Phase::Active;
        }
    }

    pub(super) fn leave(&self, epoch: u64, gone: bool) -> Option<Option<Watching>> {
        let mut state = self.lock();
        if epoch == 0 || state.epoch != epoch {
            return None;
        }
        state.phase = match (gone, state.phase) {
            (true, _) | (_, Phase::Gone) => Phase::Gone,
            _ => Phase::Leaving,
        };
        let watching = state.current.take().map(|current| {
            current
                .trouble
                .report(Report::Ended, "its drive is being removed".into());
            current.watching
        });
        if watching.is_some() {
            state.closing += 1;
        }
        Some(watching)
    }

    pub(super) fn stay(&self, epoch: u64) -> bool {
        let mut state = self.lock();
        if epoch != 0 && state.epoch == epoch && state.phase == Phase::Leaving {
            state.phase = Phase::Stayed;
            return true;
        }
        false
    }

    pub(super) fn signal_removal(&self, epoch: u64) {
        let _ = self
            .sender
            .send(WatchSignal::Removal(self.root.clone(), epoch));
    }

    pub(super) fn wait_idle(&self, deadline: Instant) -> bool {
        let mut state = self.lock();
        while state.busy() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            state = self
                .idle
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }
}

#[derive(Debug)]
pub(super) enum Unguarded {
    Open(std::io::Error),
    OtherVolume,
    Refused(u32),
}

impl std::fmt::Display for Unguarded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unguarded::Open(err) => write!(f, "it cannot be opened: {err}"),
            Unguarded::OtherVolume => f.write_str("it is not a folder of its own drive's volume"),
            Unguarded::Refused(code) => {
                write!(f, "the device notification was refused (CONFIGRET {code})")
            }
        }
    }
}
