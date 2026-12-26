use gtk::glib::{self, ControlFlow, MainContext};
use std::sync::mpsc;
use std::time::Duration;

const PATIENCE: Duration = Duration::from_secs(5);

// For a worker thread only: the UI thread would wait for itself. A source, not
// `MainContext::invoke`, which runs the work here when no thread holds the context.
pub fn ask<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    let (answer, result) = mpsc::sync_channel(1);
    let mut work = Some(work);
    let source = glib::idle_source_new(None, glib::Priority::DEFAULT, move || {
        if let Some(work) = work.take() {
            let _ = answer.send(work());
        }
        ControlFlow::Break
    });
    source.attach(Some(&MainContext::default()));
    result
        .recv_timeout(PATIENCE)
        .map_err(|_| "the window did not answer".to_owned())
}
