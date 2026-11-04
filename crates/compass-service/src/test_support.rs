//! Fixtures shared by unit tests across the crate.

use compass_core::Entry;
pub(crate) fn entry(path: &str) -> Entry {
    Entry {
        path: path.into(),
        name: "report.txt".into(),
        size: Some(12),
        created: None,
        modified: None,
        is_dir: false,
        attributes: 0,
    }
}
