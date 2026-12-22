use anyhow::Result;
use std::path::{Path, PathBuf};

pub fn discover_roots() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        windows::discover_roots()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

pub fn volume_root(path: &Path) -> Result<PathBuf> {
    #[cfg(windows)]
    {
        crate::ffi::volume_root(path)
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        anyhow::bail!("drive-letter volumes are available only on Windows")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Other,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drive {
    pub root: PathBuf,
    pub kind: DriveKind,
}

pub fn logical_drives() -> Result<Vec<Drive>> {
    #[cfg(windows)]
    {
        windows::logical_drives()
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("drive letters are available only on Windows")
    }
}

pub fn dos_device(root: &Path) -> Option<String> {
    #[cfg(windows)]
    {
        windows::dos_device(root)
    }
    #[cfg(not(windows))]
    {
        let _ = root;
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JournalState {
    Active(u64),
    Absent,
    Unknown(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeIdentity {
    pub guid: Option<String>,
    pub serial: u32,
    pub root_id: u64,
    pub journal: JournalState,
}

pub fn volume_identity(root: &Path, with_journal: bool) -> Result<VolumeIdentity> {
    match mount(root, with_journal) {
        Mount::Mounted(identity) => Ok(identity),
        Mount::Absent => anyhow::bail!("no volume is mounted at {}", root.display()),
        Mount::Unknown { why, .. } => anyhow::bail!(why),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mount {
    Mounted(VolumeIdentity),
    Absent,
    Unknown { why: String, denied: bool },
}

impl Mount {
    fn unread(error: &anyhow::Error) -> Self {
        Self::Unknown {
            why: format!("{error:#}"),
            denied: false,
        }
    }
}

pub fn mount(root: &Path, with_journal: bool) -> Mount {
    #[cfg(windows)]
    {
        windows::mount(root, with_journal)
    }
    #[cfg(not(windows))]
    {
        let _ = (root, with_journal);
        Mount::unread(&anyhow::anyhow!(
            "volume identities are available only on Windows"
        ))
    }
}

#[cfg(windows)]
mod windows;
