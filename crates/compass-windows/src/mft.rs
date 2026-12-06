use anyhow::Result;
use compass_core::Entry;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NtfsEntry {
    pub entry: Entry,
    pub file_reference_number: u64,
    pub parent_file_reference_number: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NtfsRecord {
    pub file_reference_number: u64,
    pub parent_file_reference_number: u64,
    pub name: String,
    pub name_is_unicode: bool,
    pub attributes: u32,
}

#[derive(Clone, Debug, Default)]
pub struct VolumeSnapshot {
    pub volume_root: PathBuf,
    pub root_file_reference_number: u64,
    pub records: Vec<NtfsRecord>,
}

pub fn enumerate_volume(path: &Path, cancel: &AtomicBool) -> Result<VolumeSnapshot> {
    #[cfg(windows)]
    {
        windows::enumerate_volume(path, cancel)
    }
    #[cfg(not(windows))]
    {
        let _ = (path, cancel);
        anyhow::bail!("NTFS enumeration is available only on Windows")
    }
}

pub fn enumerate_linked_names(path: &Path, cancel: &AtomicBool) -> Result<Vec<NtfsRecord>> {
    #[cfg(windows)]
    {
        windows::enumerate_linked_names(path, cancel)
    }
    #[cfg(not(windows))]
    {
        let _ = (path, cancel);
        anyhow::bail!("NTFS file layout queries are available only on Windows")
    }
}

pub fn path_from_file_reference(volume_path: &Path, file_reference_number: u64) -> Result<PathBuf> {
    #[cfg(windows)]
    {
        windows::path_from_file_reference(volume_path, file_reference_number)
    }
    #[cfg(not(windows))]
    {
        let _ = (volume_path, file_reference_number);
        anyhow::bail!("file-ID lookup is available only on Windows")
    }
}

pub fn file_reference_number(path: &Path) -> Result<u64> {
    #[cfg(windows)]
    {
        windows::file_reference_number(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        anyhow::bail!("file references are available only on Windows")
    }
}

pub fn enumerate_ntfs(root: &Path) -> Result<Vec<Entry>> {
    #[cfg(windows)]
    {
        windows::enumerate_ntfs_with_ids(root)
            .map(|items| items.into_iter().map(|item| item.entry).collect())
    }
    #[cfg(not(windows))]
    {
        let _ = root;
        anyhow::bail!("NTFS enumeration is available only on Windows")
    }
}

pub fn enumerate_ntfs_with_ids(root: &Path) -> Result<Vec<NtfsEntry>> {
    #[cfg(windows)]
    {
        windows::enumerate_ntfs_with_ids(root)
    }
    #[cfg(not(windows))]
    {
        let _ = root;
        anyhow::bail!("NTFS enumeration is available only on Windows")
    }
}

#[cfg(windows)]
mod windows;
