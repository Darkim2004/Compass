#[cfg(windows)]
mod ffi;
mod mft;
mod usn;
mod volume;
mod walk;

#[cfg(windows)]
pub use ffi::verbatim;

#[cfg(not(windows))]
pub fn verbatim(path: &std::path::Path) -> std::path::PathBuf {
    compass_core::native::path(path).into_owned()
}

pub use mft::{
    enumerate_linked_names, enumerate_ntfs, enumerate_ntfs_with_ids, enumerate_volume,
    file_reference_number, path_from_file_reference, NtfsEntry, NtfsRecord, VolumeSnapshot,
};
pub use usn::{
    create_usn_journal, journal_not_active, query_usn_cursor, query_usn_journal,
    replay_usn_journal, usn_reason, volume_device, JournalCreation, JournalSizes, UsnChange,
    UsnCursor, UsnJournal, UsnQueryError, ERROR_JOURNAL_NOT_ACTIVE,
};
pub use volume::{
    discover_roots, dos_device, logical_drives, mount, volume_identity, volume_root, Drive,
    DriveKind, JournalState, Mount, VolumeIdentity,
};
#[cfg(not(windows))]
pub use walk::{
    access_of, is_encrypted, is_excluded, is_locked, is_unlocked, subfolders, HeldRoot,
    ENCRYPTION_REQUESTS,
};
pub use walk::{
    entry_from_metadata, lexical_absolute, scan, scan_below_root, scan_each, scan_each_with_refs,
    scan_with_cancel, unreadable, EncryptedFolder, FileIdReader, FileRef, FileStat, FolderKey,
    ScanResult,
};
