use anyhow::Result;
use std::path::Path;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UsnCursor {
    pub journal_id: u64,
    pub next_usn: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsnChange {
    pub file_reference_number: u64,
    pub parent_file_reference_number: u64,
    pub usn: i64,
    pub reason: u32,
    pub file_attributes: u32,
    pub name: String,
    pub name_is_unicode: bool,
}

pub mod usn_reason {
    pub const DATA_OVERWRITE: u32 = 0x0000_0001;
    pub const DATA_EXTEND: u32 = 0x0000_0002;
    pub const DATA_TRUNCATION: u32 = 0x0000_0004;
    pub const NAMED_DATA_OVERWRITE: u32 = 0x0000_0010;
    pub const NAMED_DATA_EXTEND: u32 = 0x0000_0020;
    pub const NAMED_DATA_TRUNCATION: u32 = 0x0000_0040;
    pub const FILE_CREATE: u32 = 0x0000_0100;
    pub const FILE_DELETE: u32 = 0x0000_0200;
    pub const EA_CHANGE: u32 = 0x0000_0400;
    pub const SECURITY_CHANGE: u32 = 0x0000_0800;
    pub const RENAME_OLD_NAME: u32 = 0x0000_1000;
    pub const RENAME_NEW_NAME: u32 = 0x0000_2000;
    pub const INDEXABLE_CHANGE: u32 = 0x0000_4000;
    pub const BASIC_INFO_CHANGE: u32 = 0x0000_8000;
    pub const HARD_LINK_CHANGE: u32 = 0x0001_0000;
    pub const COMPRESSION_CHANGE: u32 = 0x0002_0000;
    pub const ENCRYPTION_CHANGE: u32 = 0x0004_0000;
    pub const OBJECT_ID_CHANGE: u32 = 0x0008_0000;
    pub const REPARSE_POINT_CHANGE: u32 = 0x0010_0000;
    pub const STREAM_CHANGE: u32 = 0x0020_0000;
    pub const TRANSACTED_CHANGE: u32 = 0x0040_0000;
    pub const INTEGRITY_CHANGE: u32 = 0x0080_0000;
    pub const CLOSE: u32 = 0x8000_0000;
}

pub fn query_usn_cursor(root: &Path) -> Result<UsnCursor> {
    query_usn_journal(root).map(|journal| UsnCursor {
        journal_id: journal.journal_id,
        next_usn: journal.next_usn,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UsnJournal {
    pub journal_id: u64,
    pub first_usn: i64,
    pub next_usn: i64,
}

impl UsnJournal {
    pub fn continues(&self, cursor: &UsnCursor) -> bool {
        cursor.journal_id == self.journal_id
            && cursor.next_usn >= self.first_usn
            && cursor.next_usn <= self.next_usn
    }
}

pub fn query_usn_journal(root: &Path) -> Result<UsnJournal> {
    #[cfg(windows)]
    {
        windows::query_usn_journal(root)
    }
    #[cfg(not(windows))]
    {
        let _ = root;
        anyhow::bail!("USN journal access is available only on Windows")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsnQueryError {
    pub code: u32,
}

impl std::fmt::Display for UsnQueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "FSCTL_QUERY_USN_JOURNAL failed with Win32 error {}",
            self.code
        )
    }
}

impl std::error::Error for UsnQueryError {}

pub const ERROR_JOURNAL_NOT_ACTIVE: u32 = 1179;

pub fn journal_not_active(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<UsnQueryError>()
        .is_some_and(|query| query.code == ERROR_JOURNAL_NOT_ACTIVE)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalSizes {
    pub maximum: u64,
    pub allocation_delta: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JournalCreation {
    Refused(String),
    Existing,
    NotAbsent(u32),
    Created(std::result::Result<JournalSizes, String>),
    Withdrawn,
}

pub fn volume_device(guid: &str) -> Result<(String, String)> {
    let refused = || anyhow::anyhow!("{guid} is not a volume GUID path");
    let prefix = guid.get(..11).ok_or_else(refused)?;
    let rest = guid.get(11..).ok_or_else(refused)?;
    anyhow::ensure!(prefix.eq_ignore_ascii_case("\\\\?\\Volume{"), refused());
    let id = rest.strip_suffix("}\\").ok_or_else(refused)?;
    let groups: Vec<&str> = id.split('-').collect();
    let shaped = groups.iter().map(|group| group.len()).eq([8, 4, 4, 4, 12])
        && groups
            .iter()
            .all(|group| group.bytes().all(|byte| byte.is_ascii_hexdigit()));
    anyhow::ensure!(shaped, refused());
    let device = format!("\\\\?\\Volume{{{id}}}");
    let root = format!("{device}\\");
    Ok((device, root))
}

pub fn create_usn_journal(
    guid: &str,
    serial: u32,
    maximum: u64,
    delta: u64,
    proceed: &dyn Fn() -> bool,
) -> Result<JournalCreation> {
    #[cfg(windows)]
    {
        windows::create_usn_journal(guid, serial, maximum, delta, proceed)
    }
    #[cfg(not(windows))]
    {
        let _ = (guid, serial, maximum, delta, proceed);
        anyhow::bail!("USN journal access is available only on Windows")
    }
}

pub fn replay_usn_journal(root: &Path, cursor: &mut UsnCursor) -> Result<Vec<UsnChange>> {
    #[cfg(windows)]
    {
        windows::replay_usn_journal(root, cursor)
    }
    #[cfg(not(windows))]
    {
        let _ = (root, cursor);
        anyhow::bail!("USN journal access is available only on Windows")
    }
}

#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub(crate) use windows::{journal_state, parse_records, Record};

#[cfg(test)]
mod tests;
