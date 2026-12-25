use crate::scope::path_eq;
use crate::units::Unit;
use crate::watch::{Changed, Report};
use compass_core::native;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

#[derive(Default)]
pub(crate) struct WatchLimits {}

impl WatchLimits {
    pub(crate) fn new(_: &[Unit], _exclusions: &[PathBuf], _stop: &Arc<AtomicBool>) -> Self {
        Self {}
    }
}

pub(crate) struct TreeWatcher(RecommendedWatcher);

impl TreeWatcher {
    pub(crate) fn arm(
        root: &Path,
        _: &WatchLimits,
        handler: impl Fn(Changed, Report, String) + Send + 'static,
    ) -> anyhow::Result<Self> {
        let watched = root.to_path_buf();
        let mut watcher = notify::recommended_watcher(move |result: notify::Result<Event>| {
            let (paths, report, reason) = classify(result, &watched);
            handler(Changed::at(paths), report, reason);
        })?;
        watcher.watch(&native::path(root), RecursiveMode::Recursive)?;
        Ok(Self(watcher))
    }

    pub(crate) fn follows_the_disk(&self) -> bool {
        false
    }

    pub(crate) fn lost(&self) -> Option<&'static str> {
        None
    }

    pub(crate) fn close(mut self, root: &Path) {
        // An error means notify had ended the watch already: nothing is left to close.
        let _ = self.0.unwatch(&native::path(root));
    }
}

fn classify(result: notify::Result<Event>, root: &Path) -> (Vec<PathBuf>, Report, String) {
    let event = match result {
        Err(err) => {
            return (
                Vec::new(),
                Report::Ended,
                format!("filesystem watcher error: {err}"),
            )
        }
        Ok(event) => event,
    };
    let paths: Vec<PathBuf> = event
        .paths
        .iter()
        .map(|path| native::text_path(path))
        .collect();
    let removed =
        matches!(event.kind, EventKind::Remove(_)) && paths.iter().any(|path| path_eq(path, root));
    // Judged before any filter by kind or path: a rescan notice may have neither.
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
    (paths, report, reason)
}

#[cfg(test)]
mod tests;
