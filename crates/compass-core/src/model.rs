use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

use crate::condition::{conditions_or_legacy, Condition};
use crate::Access;

pub mod attribute {
    pub const READONLY: u32 = 0x0000_0001;
    pub const HIDDEN: u32 = 0x0000_0002;
    pub const SYSTEM: u32 = 0x0000_0004;
    pub const DIRECTORY: u32 = 0x0000_0010;
    pub const ARCHIVE: u32 = 0x0000_0020;
    pub const REPARSE_POINT: u32 = 0x0000_0400;
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub name: String,
    pub size: Option<u64>,
    pub created: Option<i64>,
    pub modified: Option<i64>,
    pub is_dir: bool,
    pub attributes: u32,
    #[serde(skip)]
    pub access: Access,
    #[serde(skip)]
    pub inode: u64,
    #[serde(skip)]
    pub linked: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(default)]
pub struct SearchRequest {
    pub query: Option<String>,
    pub path: Option<String>,
    pub under: Option<String>,
    pub exact: bool,
    pub case_sensitive: bool,
    pub fuzzy: bool,
    pub max_edits: Option<usize>,
    pub extensions: Vec<String>,
    pub size: Option<String>,
    pub created: Option<String>,
    pub modified: Option<String>,
    pub kind: String,
    pub attributes: Vec<String>,
    pub limit: Option<usize>,
    pub rank: bool,
    pub multi_word: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Response {
    pub entries: Vec<Entry>,
    pub complete: bool,
    pub warnings: Vec<String>,
    #[serde(default)]
    pub indexing: bool,
    #[serde(default)]
    pub conditions: Vec<Condition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unopened: Option<Unopened>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unopened {
    pub drives: Vec<UnopenedDrive>,
    pub complete_without: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnopenedDrive {
    pub path: String,
    pub device: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub entries: Vec<Entry>,
    pub also: Vec<Entry>,
}

impl Response {
    pub fn new(entries: Vec<Entry>) -> Self {
        Self {
            entries,
            complete: true,
            warnings: Vec::new(),
            indexing: false,
            conditions: Vec::new(),
            also: Vec::new(),
            unopened: None,
        }
    }

    pub fn conditions(&self) -> Vec<Condition> {
        conditions_or_legacy(&self.conditions, &self.warnings)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EntryKind {
    File,
    Directory,
}

pub(crate) fn parse_kind(value: &str) -> Result<Option<EntryKind>> {
    match value.to_ascii_lowercase().as_str() {
        "" | "any" => Ok(None),
        "file" | "files" => Ok(Some(EntryKind::File)),
        "dir" | "directory" | "directories" => Ok(Some(EntryKind::Directory)),
        other => bail!("unknown kind '{other}'; expected any, file, or dir"),
    }
}
