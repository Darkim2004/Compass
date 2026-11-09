//! The SQLite startup cache and how index changes reach it.

use super::delta::Delta;
use super::state::{SharedState, PERSIST_ISSUE};
use anyhow::Result;
use compass_core::{Entry, Store};
use std::borrow::Borrow;
use std::time::{Duration, Instant};

const PERSIST_RETRY_INTERVAL: Duration = Duration::from_secs(60);

/// The SQLite cache plus whether it has fallen behind the live index.
pub(super) struct Persistence {
    store: Store,
    dirty: bool,
    retry_at: Instant,
}

impl Persistence {
    pub(super) fn new(store: Store) -> Self {
        Self {
            store,
            dirty: false,
            retry_at: Instant::now(),
        }
    }

    pub(super) fn replace_all<E: Borrow<Entry>>(
        &mut self,
        entries: impl IntoIterator<Item = E>,
    ) -> Result<()> {
        let result = self.store.save_entries(entries);
        self.set_dirty(result.is_err());
        result
    }

    fn set_dirty(&mut self, dirty: bool) {
        self.dirty = dirty;
        if dirty {
            self.retry_at = Instant::now() + PERSIST_RETRY_INTERVAL;
        }
    }

    /// After a failed write the store no longer mirrors memory, so later
    /// deltas cannot be applied to it incrementally. Rewrite it from the
    /// live index, at most once per retry interval.
    pub(super) fn retry_snapshot(&mut self, shared: &SharedState) {
        if !self.dirty || Instant::now() < self.retry_at {
            return;
        }
        // Written under the read lock rather than from a copy: searches
        // still run, and only this (scanner) thread ever takes the write lock.
        let result = match shared.read() {
            Ok(state) => self.store.save_entries(state.active_entries()),
            Err(_) => return,
        };
        self.set_dirty(result.is_err());
        if let Ok(mut state) = shared.write() {
            state.set_issue(
                PERSIST_ISSUE,
                result
                    .err()
                    .map(|err| format!("cannot persist index updates; will retry: {err:#}")),
            );
        }
    }
}

/// Persist a delta, then apply it to the live index. The live index is
/// updated even when persistence fails; the store is then rewritten from
/// it by `Persistence::retry_snapshot`.
pub(super) fn commit_delta(shared: &SharedState, persistence: &mut Persistence, delta: Delta) {
    if delta.is_empty() {
        return;
    }
    let delta = delta.finish();
    let mut persist_error = None;
    if !persistence.dirty {
        if let Err(err) = persistence
            .store
            .apply_changes(&delta.upserts, &delta.removals)
        {
            persistence.set_dirty(true);
            persist_error = Some(format!("cannot persist index updates; will retry: {err:#}"));
        }
    }
    if let Ok(mut state) = shared.write() {
        state.apply_delta(delta);
        if persist_error.is_some() {
            state.set_issue(PERSIST_ISSUE, persist_error);
        }
    }
}
