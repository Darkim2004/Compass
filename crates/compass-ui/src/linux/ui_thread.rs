use gtk::glib::{self, ControlFlow, MainContext};
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::time::Duration;

const PATIENCE: Duration = Duration::from_secs(5);

// For a worker thread only: the UI thread would wait for itself. A source, not
// `MainContext::invoke`, which runs the work here when no thread holds the context.
pub fn ask<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    ask_within(PATIENCE, work)
}

pub fn later(work: impl FnOnce() + Send + 'static) {
    glib::idle_add_once(work);
}

// Work that did not begin in time never runs: its caller was told that it failed. Work that did
// is waited for.
fn ask_within<T, W>(patience: Duration, work: W) -> Result<T, String>
where
    T: Send + 'static,
    W: FnOnce() -> T + Send + 'static,
{
    let (answer, result) = mpsc::sync_channel(1);
    let waiting = Arc::new(Mutex::new(Some(work)));
    let queued = Arc::clone(&waiting);
    let source = glib::idle_source_new(None, glib::Priority::DEFAULT, move || {
        let work = take(&queued);
        if let Some(work) = work {
            let _ = answer.send(work());
        }
        ControlFlow::Break
    });
    source.attach(Some(&MainContext::default()));
    if let Ok(done) = result.recv_timeout(patience) {
        return Ok(done);
    }
    if take(&waiting).is_none() {
        if let Ok(done) = result.recv() {
            return Ok(done);
        }
    }
    Err("the window did not answer".to_owned())
}

fn take<W>(slot: &Mutex<Option<W>>) -> Option<W> {
    slot.lock().unwrap_or_else(PoisonError::into_inner).take()
}

#[cfg(test)]
mod tests;
