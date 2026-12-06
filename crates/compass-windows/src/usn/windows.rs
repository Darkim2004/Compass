use super::{UsnChange, UsnCursor};
use crate::ffi::{
    get_i64, get_u16, get_u32, get_u64, last_error, open_handle, open_volume, record_name,
    volume_root, wide_null, CreateJournalData, DeviceIoControl, GetDriveTypeW, GetLastError,
    GetVolumeInformationByHandleW, Handle, ReadJournalData, BUFFER_SIZE, DRIVE_FIXED,
    ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, FILE_ATTRIBUTE_NORMAL, FSCTL_CREATE_USN_JOURNAL,
    FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL, GENERIC_READ,
};
use crate::volume::JournalState;
use anyhow::{ensure, Context, Result};
use std::mem::size_of;
use std::path::Path;
use std::ptr::null_mut;

const ERROR_JOURNAL_DELETE_IN_PROGRESS: i32 = 1178;
const ERROR_JOURNAL_NOT_ACTIVE: i32 = 1179;

const V2_HEADER: usize = 60;

#[derive(Clone, Debug)]
pub(crate) struct Record {
    pub(crate) id: u64,
    pub(crate) parent: u64,
    pub(crate) usn: i64,
    pub(crate) reason: u32,
    pub(crate) attributes: u32,
    pub(crate) name: String,
    pub(crate) name_is_unicode: bool,
}

pub(crate) fn journal_state(root: &Path) -> JournalState {
    let volume = match open_volume(root) {
        Ok(volume) => volume,
        Err(error) => return JournalState::Unknown(format!("{error:#}")),
    };
    match query_journal_data(volume.0) {
        Ok(data) => match parse_journal(&data) {
            Ok(journal) => JournalState::Active(journal.journal_id),
            Err(error) => JournalState::Unknown(format!("{error:#}")),
        },
        Err(code) => journal_error_state(code),
    }
}

fn journal_error_state(code: u32) -> JournalState {
    match code as i32 {
        ERROR_JOURNAL_NOT_ACTIVE
        | ERROR_JOURNAL_DELETE_IN_PROGRESS
        | ERROR_INVALID_FUNCTION
        | ERROR_NOT_SUPPORTED => JournalState::Absent,
        _ => JournalState::Unknown(format!(
            "FSCTL_QUERY_USN_JOURNAL failed with Win32 error {code}"
        )),
    }
}

pub fn query_usn_journal(root: &Path) -> Result<super::UsnJournal> {
    let volume = open_volume(&volume_root(root)?)?;
    let data = query_journal_data(volume.0)
        .map_err(|code| anyhow::Error::new(super::UsnQueryError { code }))?;
    parse_journal(&data)
}

pub fn create_usn_journal(
    guid: &str,
    serial: u32,
    maximum: u64,
    delta: u64,
    proceed: &dyn Fn() -> bool,
) -> Result<super::JournalCreation> {
    use super::JournalCreation::{Created, Existing, NotAbsent, Refused, Withdrawn};
    let (device, root) = super::volume_device(guid)?;
    let wide_root = wide_null(&root);
    // SAFETY: `wide_root` is null-terminated.
    let kind = unsafe { GetDriveTypeW(wide_root.as_ptr()) };
    if kind != DRIVE_FIXED {
        return Ok(Refused(format!(
            "it is not a fixed drive (drive type {kind})"
        )));
    }
    let volume = open_handle(&device, GENERIC_READ, FILE_ATTRIBUTE_NORMAL)
        .with_context(|| format!("open volume {guid}"))?;
    let facts = volume_facts(volume.0).with_context(|| format!("read volume {guid}"))?;
    if facts.serial != serial {
        return Ok(Refused(format!(
            "its serial is {:08X}, not {serial:08X}: another volume",
            facts.serial
        )));
    }
    if !facts.file_system.eq_ignore_ascii_case("NTFS") {
        return Ok(Refused(format!("its file system is {}", facts.file_system)));
    }
    if facts.read_only {
        return Ok(Refused("it is read-only".to_string()));
    }
    match query_journal_data(volume.0) {
        Ok(_) => return Ok(Existing),
        Err(code) if code as i32 == ERROR_JOURNAL_NOT_ACTIVE => {}
        Err(code) => return Ok(NotAbsent(code)),
    }
    if !proceed() {
        return Ok(Withdrawn);
    }
    let mut input = CreateJournalData {
        maximum_size: maximum,
        allocation_delta: delta,
    };
    let mut returned = 0u32;
    // SAFETY: `volume` is open; `input` outlives the synchronous call and
    // its size is the one passed; the control code returns no output.
    let ok = unsafe {
        DeviceIoControl(
            volume.0,
            FSCTL_CREATE_USN_JOURNAL,
            (&mut input as *mut CreateJournalData).cast(),
            size_of::<CreateJournalData>() as u32,
            null_mut(),
            0,
            &mut returned,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(last_error("FSCTL_CREATE_USN_JOURNAL"));
    }
    let sizes = query_journal_data(volume.0)
        .map_err(|code| format!("FSCTL_QUERY_USN_JOURNAL failed with Win32 error {code}"))
        .and_then(|data| parse_sizes(&data).map_err(|error| format!("{error:#}")));
    Ok(Created(sizes))
}

struct VolumeFacts {
    #[cfg_attr(not(test), allow(dead_code))]
    label: String,
    serial: u32,
    file_system: String,
    read_only: bool,
}

fn volume_facts(handle: Handle) -> Result<VolumeFacts> {
    const FILE_READ_ONLY_VOLUME: u32 = 0x0008_0000;
    const NAME_CHARS: usize = 261;
    let mut label = [0u16; NAME_CHARS];
    let mut file_system = [0u16; NAME_CHARS];
    let (mut serial, mut component, mut flags) = (0u32, 0u32, 0u32);
    // SAFETY: `handle` is open and each buffer is as long as the length
    // passed with it.
    let ok = unsafe {
        GetVolumeInformationByHandleW(
            handle,
            label.as_mut_ptr(),
            NAME_CHARS as u32,
            &mut serial,
            &mut component,
            &mut flags,
            file_system.as_mut_ptr(),
            NAME_CHARS as u32,
        )
    };
    if ok == 0 {
        return Err(last_error("GetVolumeInformationByHandleW"));
    }
    let text = |units: &[u16]| {
        let end = units
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(units.len());
        String::from_utf16_lossy(&units[..end])
    };
    Ok(VolumeFacts {
        label: text(&label),
        serial,
        file_system: text(&file_system),
        read_only: flags & FILE_READ_ONLY_VOLUME != 0,
    })
}

fn parse_sizes(data: &[u8]) -> Result<super::JournalSizes> {
    // MaximumSize and AllocationDelta follow the ID and four USNs.
    ensure!(data.len() >= 56, "USN query returned a truncated buffer");
    Ok(super::JournalSizes {
        maximum: get_u64(data, 40)?,
        allocation_delta: get_u64(data, 48)?,
    })
}

fn query_journal_data(volume: Handle) -> std::result::Result<Vec<u8>, u32> {
    let mut output = [0u8; 80];
    let mut returned = 0u32;
    // SAFETY: `volume` is open, `output` outlives the synchronous call and
    // its length is the one passed; the control code takes no input.
    let ok = unsafe {
        DeviceIoControl(
            volume,
            FSCTL_QUERY_USN_JOURNAL,
            null_mut(),
            0,
            output.as_mut_ptr().cast(),
            output.len() as u32,
            &mut returned,
            null_mut(),
        )
    };
    if ok == 0 {
        // SAFETY: no call has run since the failing one.
        return Err(unsafe { GetLastError() });
    }
    Ok(output[..(returned as usize).min(output.len())].to_vec())
}

fn parse_journal(data: &[u8]) -> Result<super::UsnJournal> {
    ensure!(data.len() >= 24, "USN query returned a truncated buffer");
    Ok(super::UsnJournal {
        journal_id: get_u64(data, 0)?,
        first_usn: get_i64(data, 8)?,
        next_usn: get_i64(data, 16)?,
    })
}

pub fn replay_usn_journal(root: &Path, cursor: &mut UsnCursor) -> Result<Vec<UsnChange>> {
    let volume = open_volume(&volume_root(root)?)?;
    let current = query_usn_journal(root)?;
    ensure!(
        current.journal_id == cursor.journal_id,
        "USN journal changed; a fresh enumeration is required"
    );
    let mut input = ReadJournalData {
        start: cursor.next_usn,
        reason_mask: u32::MAX,
        return_only_on_close: 0,
        timeout: 0,
        bytes_to_wait: 0,
        journal_id: cursor.journal_id,
    };
    let mut output = vec![0u8; BUFFER_SIZE];
    let mut returned = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            volume.0,
            FSCTL_READ_USN_JOURNAL,
            (&mut input as *mut ReadJournalData).cast(),
            size_of::<ReadJournalData>() as u32,
            output.as_mut_ptr().cast(),
            output.len() as u32,
            &mut returned,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(last_error("FSCTL_READ_USN_JOURNAL"));
    }
    ensure!(returned >= 8, "USN read returned a truncated buffer");
    let next = get_i64(&output, 0)?;
    let changes = parse_records(&output[8..returned as usize])?
        .into_iter()
        .map(|record| UsnChange {
            file_reference_number: record.id,
            parent_file_reference_number: record.parent,
            usn: record.usn,
            reason: record.reason,
            file_attributes: record.attributes,
            name: record.name,
            name_is_unicode: record.name_is_unicode,
        })
        .collect();
    cursor.next_usn = next;
    Ok(changes)
}

pub(crate) fn parse_records(bytes: &[u8]) -> Result<Vec<Record>> {
    let mut output = Vec::new();
    let mut offset = 0usize;
    while offset < bytes.len() {
        ensure!(bytes.len() - offset >= 8, "truncated USN record header");
        let len = get_u32(bytes, offset)? as usize;
        ensure!(len >= V2_HEADER, "invalid USN record length {len}");
        ensure!(
            len <= bytes.len() - offset,
            "USN record exceeds returned buffer"
        );
        let record = &bytes[offset..offset + len];
        if get_u16(record, 4)? == 2 {
            let name_len = get_u16(record, 56)? as usize;
            let name_offset = get_u16(record, 58)? as usize;
            ensure!(name_offset >= V2_HEADER, "invalid USN filename offset");
            ensure!(name_len % 2 == 0, "USN filename has odd byte length");
            ensure!(
                name_offset <= len && name_len <= len - name_offset,
                "USN filename exceeds record"
            );
            let (name, name_is_unicode) = record_name(&record[name_offset..name_offset + name_len]);
            output.push(Record {
                id: get_u64(record, 8)?,
                parent: get_u64(record, 16)?,
                usn: get_i64(record, 24)?,
                reason: get_u32(record, 40)?,
                attributes: get_u32(record, 52)?,
                name,
                name_is_unicode,
            });
        }
        offset += len;
    }
    Ok(output)
}

#[cfg(test)]
mod tests;
