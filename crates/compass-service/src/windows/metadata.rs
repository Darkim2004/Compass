use compass_core::Entry;
use compass_windows::entry_from_metadata;
use std::path::Path;

pub(super) fn entry_from_path(path: &Path, name: &str) -> std::io::Result<Entry> {
    let metadata = std::fs::symlink_metadata(compass_windows::verbatim(path))?;
    Ok(entry_from_metadata(
        path.to_string_lossy().into_owned(),
        name.to_string(),
        &metadata,
    ))
}
