use super::NtfsEntry;
use crate::ffi::{
    file_reference, get_u32, get_u64, last_error, open_path, open_volume, record_name, volume_root,
    DeviceIoControl, FileIdDescriptor, GetFinalPathNameByHandleW, GetLastError, MftEnumData,
    OpenFileById, OwnedHandle, QueryFileLayoutInput, BUFFER_SIZE, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_ID_TYPE, FSCTL_ENUM_USN_DATA, FSCTL_QUERY_FILE_LAYOUT, INVALID_HANDLE_VALUE, SHARE_ALL,
};
use crate::usn::{parse_records, Record};
use crate::walk::{entry_from_metadata, strict_os_string};
use anyhow::{anyhow, bail, ensure, Context, Result};
use compass_core::Entry;
use std::collections::HashMap;
use std::fs;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};

const ERROR_HANDLE_EOF: u32 = 38;
const QUERY_FILE_LAYOUT_RESTART: u32 = 0x1;
const QUERY_FILE_LAYOUT_INCLUDE_NAMES: u32 = 0x2;
const FILE_LAYOUT_NAME_ENTRY_DOS: u32 = 0x2;

pub fn enumerate_volume(path: &Path, cancel: &AtomicBool) -> Result<super::VolumeSnapshot> {
    let volume_path = volume_root(path)?;
    let root_id = file_reference(open_path(&volume_path)?.0)?;
    let records = enumerate_records(&volume_path, cancel)?
        .into_iter()
        .map(|record| super::NtfsRecord {
            file_reference_number: record.id,
            parent_file_reference_number: record.parent,
            name: record.name,
            name_is_unicode: record.name_is_unicode,
            attributes: record.attributes,
        })
        .collect();
    Ok(super::VolumeSnapshot {
        volume_root: volume_path,
        root_file_reference_number: root_id,
        records,
    })
}

pub fn enumerate_ntfs_with_ids(root: &Path) -> Result<Vec<NtfsEntry>> {
    let volume_path = volume_root(root)?;
    let root_handle = open_path(root)?;
    let root_id = file_reference(root_handle.0)?;
    let records = enumerate_records(&volume_path, &AtomicBool::new(false))?;
    build_subtree_entries(root, root_id, records)
}

fn enumerate_records(volume_path: &Path, cancel: &AtomicBool) -> Result<Vec<Record>> {
    let volume = open_volume(volume_path)?;
    let mut start = 0u64;
    let mut buffer = vec![0u8; BUFFER_SIZE];
    let mut records = Vec::new();
    loop {
        ensure!(
            !cancel.load(Ordering::Relaxed),
            "NTFS enumeration of {} was cancelled",
            volume_path.display()
        );
        let mut input = MftEnumData {
            start,
            low: 0,
            high: i64::MAX,
        };
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                volume.0,
                FSCTL_ENUM_USN_DATA,
                (&mut input as *mut MftEnumData).cast(),
                size_of::<MftEnumData>() as u32,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut returned,
                null_mut(),
            )
        };
        if ok == 0 {
            let error = unsafe { GetLastError() };
            if error == ERROR_HANDLE_EOF {
                break;
            }
            bail!(
                "FSCTL_ENUM_USN_DATA failed for {} (Win32 error {error})",
                volume_path.display()
            );
        }
        ensure!(returned >= 8, "USN enumeration returned a truncated buffer");
        let next = get_u64(&buffer, 0)?;
        let page = parse_records(&buffer[8..returned as usize])?;
        if page.is_empty() || next <= start {
            break;
        }
        records.extend(page);
        start = next;
    }
    Ok(records)
}

pub fn enumerate_linked_names(path: &Path, cancel: &AtomicBool) -> Result<Vec<super::NtfsRecord>> {
    let volume_path = volume_root(path)?;
    let volume = open_volume(&volume_path)?;
    let mut buffer = vec![0u8; BUFFER_SIZE];
    let mut names = Vec::new();
    let mut flags = QUERY_FILE_LAYOUT_RESTART | QUERY_FILE_LAYOUT_INCLUDE_NAMES;
    loop {
        ensure!(
            !cancel.load(Ordering::Relaxed),
            "NTFS file layout query of {} was cancelled",
            volume_path.display()
        );
        let mut input = QueryFileLayoutInput {
            filter_entry_count: 0,
            flags,
            filter_type: 0,
            reserved: 0,
            filter: [0; 2],
        };
        let mut returned = 0u32;
        // SAFETY: `volume` is an open volume handle, `input` and
        // `buffer` outlive the synchronous call, and the lengths passed
        // are theirs.
        let ok = unsafe {
            DeviceIoControl(
                volume.0,
                FSCTL_QUERY_FILE_LAYOUT,
                (&mut input as *mut QueryFileLayoutInput).cast(),
                size_of::<QueryFileLayoutInput>() as u32,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut returned,
                null_mut(),
            )
        };
        if ok == 0 {
            let error = unsafe { GetLastError() };
            if error == ERROR_HANDLE_EOF {
                break;
            }
            bail!(
                "FSCTL_QUERY_FILE_LAYOUT failed for {} (Win32 error {error})",
                volume_path.display()
            );
        }
        flags &= !QUERY_FILE_LAYOUT_RESTART;
        let returned = buffer.get(..returned as usize).unwrap_or(&buffer);
        let files = parse_layout(returned, &mut names).with_context(|| {
            format!("invalid file layout returned for {}", volume_path.display())
        })?;
        if files == 0 {
            break;
        }
    }
    Ok(names)
}

fn parse_layout(bytes: &[u8], names: &mut Vec<super::NtfsRecord>) -> Result<usize> {
    // Offsets of QUERY_FILE_LAYOUT_OUTPUT, FILE_LAYOUT_ENTRY and
    // FILE_LAYOUT_NAME_ENTRY; the next entry or name is relative to itself.
    let files = get_u32(bytes, 0)? as usize;
    let mut offset = get_u32(bytes, 4)? as usize;
    let mut own: Vec<(u64, &[u8])> = Vec::new();
    for _ in 0..files {
        let entry = bytes
            .get(offset..)
            .ok_or_else(|| anyhow!("file layout entry outside the buffer"))?;
        let next = get_u32(entry, 4)? as usize;
        let attributes = get_u32(entry, 12)?;
        let id = get_u64(entry, 16)?;
        let mut at = get_u32(entry, 24)? as usize;
        own.clear();
        while at != 0 {
            let name = entry
                .get(at..)
                .ok_or_else(|| anyhow!("file layout name outside the buffer"))?;
            let next_name = get_u32(name, 0)? as usize;
            let flags = get_u32(name, 4)?;
            let parent = get_u64(name, 8)?;
            let length = get_u32(name, 16)? as usize;
            ensure!(length % 2 == 0, "file layout name has odd byte length");
            let units = name
                .get(24..24 + length)
                .ok_or_else(|| anyhow!("file layout name exceeds the buffer"))?;
            if flags != FILE_LAYOUT_NAME_ENTRY_DOS {
                own.push((parent, units));
            }
            at = if next_name == 0 { 0 } else { at + next_name };
        }
        if own.len() > 1 {
            names.extend(own.iter().map(|&(parent, units)| {
                let (name, name_is_unicode) = record_name(units);
                super::NtfsRecord {
                    file_reference_number: id,
                    parent_file_reference_number: parent,
                    name,
                    name_is_unicode,
                    attributes,
                }
            }));
        }
        if next == 0 {
            break;
        }
        offset += next;
    }
    Ok(files)
}

fn build_subtree_entries(
    root: &Path,
    root_id: u64,
    records: Vec<Record>,
) -> Result<Vec<NtfsEntry>> {
    let map = records
        .into_iter()
        .map(|record| (record.id, record))
        .collect::<HashMap<_, _>>();
    let mut cache = HashMap::<u64, Option<PathBuf>>::new();
    let mut entries = Vec::new();
    if let Ok(metadata) = fs::symlink_metadata(root) {
        let root_text = strict_os_string(root.as_os_str())
            .ok_or_else(|| anyhow!("root contains non-Unicode native text"))?;
        let name = root
            .file_name()
            .and_then(strict_os_string)
            .unwrap_or_else(|| root_text.clone());
        entries.push(NtfsEntry {
            entry: entry_from_metadata(root_text, name, &metadata),
            file_reference_number: root_id,
            parent_file_reference_number: 0,
        });
    }
    for (&id, record) in &map {
        if id == root_id {
            continue;
        }
        if let Some(path) = record_path(id, root_id, root, &map, &mut cache, 0) {
            let is_dir = record.attributes & 0x10 != 0;
            entries.push(NtfsEntry {
                entry: Entry {
                    path: strict_os_string(path.as_os_str())
                        .ok_or_else(|| anyhow!("NTFS path contains non-Unicode native text"))?,
                    name: record.name.clone(),
                    size: None,
                    created: None,
                    modified: None,
                    is_dir,
                    attributes: record.attributes,
                },
                file_reference_number: record.id,
                parent_file_reference_number: record.parent,
            });
        }
    }
    Ok(entries)
}

fn record_path(
    id: u64,
    root_id: u64,
    root: &Path,
    records: &HashMap<u64, Record>,
    cache: &mut HashMap<u64, Option<PathBuf>>,
    depth: usize,
) -> Option<PathBuf> {
    if id == root_id {
        return Some(root.to_path_buf());
    }
    if let Some(path) = cache.get(&id) {
        return path.clone();
    }
    if depth > 512 {
        cache.insert(id, None);
        return None;
    }
    let record = records.get(&id)?;
    if !record.name_is_unicode {
        cache.insert(id, None);
        return None;
    }
    let parent = record_path(record.parent, root_id, root, records, cache, depth + 1);
    let path = parent.map(|parent| parent.join(&record.name));
    cache.insert(id, path.clone());
    path
}

pub fn path_from_file_reference(volume_path: &Path, id: u64) -> Result<PathBuf> {
    let hint = open_path(&volume_root(volume_path)?)?;
    let descriptor = FileIdDescriptor {
        size: size_of::<FileIdDescriptor>() as u32,
        kind: FILE_ID_TYPE,
        file_id: id,
        _union_tail: 0,
    };
    let handle = unsafe {
        OpenFileById(
            hint.0,
            &descriptor,
            0,
            SHARE_ALL,
            null_mut(),
            FILE_FLAG_BACKUP_SEMANTICS,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(last_error("OpenFileById"));
    }
    let handle = OwnedHandle(handle);
    let mut buffer = vec![0u16; 512];
    loop {
        let length = unsafe {
            GetFinalPathNameByHandleW(handle.0, buffer.as_mut_ptr(), buffer.len() as u32, 0)
        } as usize;
        if length == 0 {
            return Err(last_error("GetFinalPathNameByHandleW"));
        }
        if length < buffer.len() {
            buffer.truncate(length);
            break;
        }
        // Too small: the return value is the size needed, with the NUL.
        buffer.resize(length, 0);
    }
    let text = String::from_utf16(&buffer)
        .map_err(|_| anyhow!("file ID {id} resolves to a non-Unicode path"))?;
    let path = text
        .strip_prefix(r"\\?\")
        .filter(|path| !path.starts_with(r"UNC\"))
        .ok_or_else(|| anyhow!("file ID {id} resolved to an unexpected path form {text}"))?;
    Ok(PathBuf::from(path))
}

pub fn file_reference_number(path: &Path) -> Result<u64> {
    file_reference(open_path(path)?.0)
}

#[cfg(test)]
mod tests;
