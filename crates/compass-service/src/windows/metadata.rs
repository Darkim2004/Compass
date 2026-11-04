//! File metadata as index entries.

use compass_core::Entry;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) fn entry_from_path(path: &Path, name: &str, attributes: u32) -> std::io::Result<Entry> {
    use std::os::windows::fs::MetadataExt;
    let metadata = std::fs::symlink_metadata(path)?;
    let is_dir = metadata.is_dir();
    Ok(Entry {
        path: path.to_string_lossy().into_owned(),
        name: name.to_string(),
        size: if is_dir { None } else { Some(metadata.len()) },
        created: metadata.created().ok().and_then(system_time_seconds),
        modified: metadata.modified().ok().and_then(system_time_seconds),
        is_dir,
        attributes: if attributes == 0 {
            metadata.file_attributes()
        } else {
            attributes
        },
    })
}

fn system_time_seconds(time: SystemTime) -> Option<i64> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(value) => i64::try_from(value.as_secs()).ok(),
        Err(error) => i64::try_from(error.duration().as_secs())
            .ok()
            .map(|seconds| -seconds),
    }
}
