use super::btrfs::snapshots_below;
use super::fanotify::{Mark, Marked};
use super::inotify::{Tree, WatchLimits};
use crate::log;
use crate::watch::{Changed, Report};
use anyhow::Result;
use rustix::event::{poll, PollFd, PollFlags, Timespec};
use rustix::io::Errno;
use rustix::thread::{capabilities, CapabilitySet};
use std::io::{PipeReader, PipeWriter};
use std::os::fd::BorrowedFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{Builder, JoinHandle};
use std::time::Instant;

pub(super) const TOO_FAST: &str = "changes came faster than they could be read";

pub(super) trait Source: Send + 'static {
    fn ending(&self) -> &Ending;
    fn events(&self) -> BorrowedFd<'_>;
    // What was read before an error counts too.
    fn take_batch(&mut self, changed: &mut Changed) -> Result<Report>;
    fn wakes_at(&self) -> Option<Instant> {
        None
    }
}

pub(super) struct Ending {
    closed: PipeReader,
    stop: Arc<AtomicBool>,
}

impl Ending {
    pub(super) fn new(limits: &WatchLimits) -> std::io::Result<(Self, PipeWriter)> {
        let (closed, closing) = std::io::pipe()?;
        let stop = limits.stop();
        Ok((Self { closed, stop }, closing))
    }

    pub(super) fn asked(&self) -> bool {
        let now = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let mut closed = [PollFd::new(&self.closed, PollFlags::IN)];
        self.stop.load(Ordering::Relaxed) || poll(&mut closed, Some(&now)) != Ok(0)
    }

    fn comes_before(&self, events: BorrowedFd<'_>, wakes_at: Option<Instant>) -> bool {
        loop {
            let left = wakes_at.map(|at| at.saturating_duration_since(Instant::now()));
            let left = left.and_then(|left| Timespec::try_from(left).ok());
            let mut ready = [
                PollFd::new(&self.closed, PollFlags::IN),
                PollFd::from_borrowed_fd(events, PollFlags::IN),
            ];
            if poll(&mut ready, left.as_ref()) != Err(Errno::INTR) {
                return !ready[0].revents().is_empty();
            }
        }
    }
}

pub(crate) struct TreeWatcher {
    closing: PipeWriter,
    reader: JoinHandle<()>,
    mark: Option<Arc<Mark>>,
}

impl TreeWatcher {
    pub(crate) fn arm(
        root: &Path,
        limits: &WatchLimits,
        handler: impl Fn(Changed, Report, String) + Send + 'static,
    ) -> Result<Self> {
        let (ending, closing) = Ending::new(limits)?;
        // The scan tells when they cannot be listed.
        if let Some(snapshots @ 1..) = snapshots_below(root).ok().map(|found| found.len()) {
            log::info(&format!(
                "{snapshots} btrfs snapshots below {} are left out",
                root.display()
            ));
        }
        let mark = match Mark::on_disk_of(root) {
            Ok(mark) => Arc::new(mark),
            Err(why) => {
                // Without it the mark is refused to everyone, and nothing is wrong.
                if may_ask_for_marks() {
                    log::info(&format!(
                        "{} is followed folder by folder: {why:#}",
                        root.display()
                    ));
                }
                let reader = follow(Tree::over(root, limits, ending)?, handler)?;
                return Ok(Self {
                    closing,
                    reader,
                    mark: None,
                });
            }
        };
        let marked = Marked::new(Arc::clone(&mark), limits, ending);
        Ok(Self {
            closing,
            reader: follow(marked, handler)?,
            mark: Some(mark),
        })
    }

    pub(crate) fn follows_the_disk(&self) -> bool {
        self.mark.is_some()
    }

    pub(crate) fn lost(&self) -> Option<&'static str> {
        let mark = self.mark.as_ref()?;
        mark.is_gone()
            .then_some("its disk was unmounted and mounted again")
    }

    pub(crate) fn close(self, _root: &Path) {
        drop(self.closing);
        // A reader that panicked has closed its watches too.
        let _ = self.reader.join();
    }
}

fn may_ask_for_marks() -> bool {
    capabilities(None).is_ok_and(|held| held.effective.contains(CapabilitySet::SYS_ADMIN))
}

pub(super) fn follow(
    mut source: impl Source,
    handler: impl Fn(Changed, Report, String) + Send + 'static,
) -> Result<JoinHandle<()>> {
    let reader = Builder::new().name("compass-watch".into()).spawn(move || {
        while !source
            .ending()
            .comes_before(source.events(), source.wakes_at())
        {
            let mut changed = Changed::default();
            let read = source.take_batch(&mut changed);
            if source.ending().asked() {
                return;
            }
            match read {
                Ok(Report::Fine) => handler(changed, Report::Fine, String::new()),
                Ok(report) => handler(changed, report, TOO_FAST.into()),
                Err(error) => {
                    handler(changed, Report::Ended, format!("{error:#}"));
                    return;
                }
            }
        }
    })?;
    Ok(reader)
}
