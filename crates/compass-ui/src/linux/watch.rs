use gtk::gio::{self, prelude::*, FileMonitorEvent, FileMonitorFlags};
use std::path::Path;

// Its events arrive on the UI thread, which must be the one that calls this.
pub fn settings_file(
    file: &Path,
    changed: impl Fn() + Clone + Send + 'static,
) -> std::io::Result<()> {
    let monitor = gio::File::for_path(file)
        .monitor_file(FileMonitorFlags::WATCH_MOVES, None::<&gio::Cancellable>)
        .map_err(std::io::Error::other)?;
    let told = changed.clone();
    monitor.connect_changed(move |_, _, _, event| {
        if is_finished(event) {
            told();
        }
    });
    // It watches for as long as it lives, and the launcher needs it until it ends.
    std::mem::forget(monitor);
    // A save made between the start's read and the watch left no event.
    changed();
    Ok(())
}

// Not `Changed`, which also comes while an editor is still writing.
fn is_finished(event: FileMonitorEvent) -> bool {
    matches!(
        event,
        FileMonitorEvent::ChangesDoneHint
            | FileMonitorEvent::MovedIn
            | FileMonitorEvent::Renamed
            | FileMonitorEvent::Deleted
    )
}
