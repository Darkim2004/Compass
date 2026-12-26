use anyhow::{anyhow, bail, Context, Result};
use compass_core::{Condition, Entry, SearchRequest, Unopened};
use serde::{Deserialize, Serialize};
use std::io::{ErrorKind, Read, Write};

const MAX_MESSAGE: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Request {
    Search(Box<SearchRequest>),
    Status,
    Rebuild,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Reply {
    Search(compass_core::Response),
    Status(Status),
    Ack,
    Error(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Status {
    pub indexed_entries: usize,
    pub complete: bool,
    pub last_full_scan_unix: Option<i64>,
    pub last_update_unix: Option<i64>,
    pub scan_in_progress: bool,
    pub warnings: Vec<String>,
    #[serde(default)]
    pub last_rescan_reason: Option<String>,
    #[serde(default)]
    pub indexing: bool,
    #[serde(default)]
    pub conditions: Vec<Condition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unopened: Option<Unopened>,
    #[serde(default)]
    pub volumes: Vec<VolumeStatus>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(default)]
pub struct VolumeStatus {
    pub path: String,
    pub state: VolumeState,
    pub complete: bool,
    pub files: usize,
    pub folders: usize,
    pub metadata_pending: bool,
    pub followed: Followed,
    pub denied: usize,
    pub last_caught_up_unix: Option<i64>,
    pub last_update_unix: Option<i64>,
    pub last_scan_unix: Option<i64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum VolumeState {
    Ready,
    Indexing,
    Unreadable,
    Unsupported,
    Missing,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum Followed {
    Journal,
    Watch,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unreachable {
    NotRunning,
    NotResponding,
    Refused,
    NotAdmitted,
}

pub fn unreachable(error: &anyhow::Error) -> Option<Unreachable> {
    let io_kind = |kind: ErrorKind| {
        error.chain().any(|cause| {
            cause
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == kind)
        })
    };
    if error.downcast_ref::<NoReply>().is_some() || io_kind(ErrorKind::TimedOut) {
        Some(Unreachable::NotResponding)
    } else if error.downcast_ref::<Refused>().is_some() {
        Some(Unreachable::Refused)
    } else if error.downcast_ref::<NotAdmitted>().is_some() {
        Some(Unreachable::NotAdmitted)
    } else if io_kind(ErrorKind::NotFound) || io_kind(ErrorKind::ConnectionRefused) {
        Some(Unreachable::NotRunning)
    } else {
        None
    }
}

#[derive(Debug)]
pub(crate) struct NoReply(pub(crate) std::time::Duration);

impl std::fmt::Display for NoReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the Compass service did not reply within {} s",
            self.0.as_secs_f64()
        )
    }
}

#[derive(Debug)]
pub(crate) struct Refused;

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the connection does not belong to the Compass service")
    }
}

#[cfg_attr(windows, allow(dead_code))]
#[derive(Debug)]
pub(crate) struct NotAdmitted;

impl std::fmt::Display for NotAdmitted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(
            "only root and members of the `compass` group may search; an administrator can add \
             an account with `usermod -aG compass NAME`, which takes effect at the next sign-in",
        )
    }
}

#[derive(Debug, Serialize, Deserialize)]
enum WireReply {
    Single(Reply),
    SearchStart {
        complete: bool,
        warnings: Vec<String>,
        #[serde(default)]
        indexing: bool,
        #[serde(default)]
        conditions: Vec<Condition>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unopened: Option<Unopened>,
    },
    SearchChunk {
        entries: Vec<Entry>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        also: Vec<Entry>,
    },
    SearchEnd,
}

pub(crate) fn write_request(stream: &mut impl Write, request: &Request) -> Result<()> {
    let payload = serde_json::to_vec(request).context("serialize service request")?;
    if payload.len() > MAX_MESSAGE {
        bail!("request exceeds the service protocol limit");
    }
    write_payload(stream, &payload).context("write service request")
}

pub(crate) fn read_request(stream: &mut impl Read) -> Result<std::result::Result<Request, Reply>> {
    let size = read_size(stream).context("read request size")?;
    if size > MAX_MESSAGE {
        return Ok(Err(Reply::Error("request exceeds protocol limit".into())));
    }
    let body = read_payload(stream, size).context("read request")?;
    Ok(
        serde_json::from_slice(&body)
            .map_err(|err| Reply::Error(format!("invalid request: {err}"))),
    )
}

pub(crate) fn write_reply(stream: &mut impl Write, reply: &Reply) -> Result<()> {
    match reply {
        Reply::Search(response) => {
            write_frame(
                stream,
                &WireReply::SearchStart {
                    complete: response.complete,
                    warnings: response.warnings.clone(),
                    indexing: response.indexing,
                    conditions: response.conditions.clone(),
                    unopened: response.unopened.clone(),
                },
            )?;
            write_search_chunks(stream, ENTRIES_PREFIX, &response.entries)?;
            write_search_chunks(stream, ALSO_PREFIX, &response.also)?;
            write_frame(stream, &WireReply::SearchEnd)
        }
        other => write_frame(stream, &WireReply::Single(other.clone())),
    }
}

const ENTRIES_PREFIX: &[u8] = br#"{"SearchChunk":{"entries":["#;
const ALSO_PREFIX: &[u8] = br#"{"SearchChunk":{"entries":[],"also":["#;
const CHUNK_SUFFIX: &[u8] = b"]}}";

fn write_search_chunks(stream: &mut impl Write, prefix: &[u8], entries: &[Entry]) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let mut frame = Vec::with_capacity(64 * 1024);
    frame.extend_from_slice(prefix);
    for entry in entries {
        let start = frame.len();
        let first = start == prefix.len();
        if !first {
            frame.push(b',');
        }
        serde_json::to_writer(&mut frame, entry).context("serialize search entry")?;
        if frame.len() + CHUNK_SUFFIX.len() <= MAX_MESSAGE {
            continue;
        }
        if first {
            bail!("a search entry exceeds the IPC frame limit");
        }
        let moved = frame.split_off(start);
        frame.extend_from_slice(CHUNK_SUFFIX);
        write_payload(stream, &frame)?;
        frame.truncate(prefix.len());
        let moved_without_comma = &moved[1..];
        frame.extend_from_slice(moved_without_comma);
        if frame.len() + CHUNK_SUFFIX.len() > MAX_MESSAGE {
            bail!("a search entry exceeds the IPC frame limit");
        }
    }
    if frame.len() > prefix.len() {
        frame.extend_from_slice(CHUNK_SUFFIX);
        write_payload(stream, &frame)?;
    }
    Ok(())
}

fn write_frame(stream: &mut impl Write, frame: &WireReply) -> Result<()> {
    let payload = serde_json::to_vec(frame).context("serialize service reply frame")?;
    if payload.len() > MAX_MESSAGE {
        return Err(anyhow!("service reply frame exceeds the protocol limit"));
    }
    write_payload(stream, &payload)?;
    Ok(())
}

pub(crate) fn read_reply_frames(stream: &mut impl Read) -> Result<Reply> {
    let mut search: Option<compass_core::Response> = None;
    loop {
        let size = read_size(stream).context("read service reply size")?;
        if size > MAX_MESSAGE {
            bail!("service reply frame exceeds the protocol limit");
        }
        let data = read_payload(stream, size).context("read service reply frame")?;
        let frame: WireReply =
            serde_json::from_slice(&data).context("decode service reply frame")?;
        match frame {
            WireReply::Single(reply) if search.is_none() => return Ok(reply),
            WireReply::SearchStart {
                complete,
                warnings,
                indexing,
                conditions,
                unopened,
            } if search.is_none() => {
                search = Some(compass_core::Response {
                    entries: Vec::new(),
                    complete,
                    warnings,
                    indexing,
                    conditions,
                    also: Vec::new(),
                    unopened,
                });
            }
            WireReply::SearchChunk { entries, also } => {
                let Some(response) = search.as_mut() else {
                    bail!("received a search chunk before its start frame");
                };
                response.entries.extend(entries);
                response.also.extend(also);
            }
            WireReply::SearchEnd => {
                let Some(response) = search.take() else {
                    bail!("received a search end frame without a start frame");
                };
                return Ok(Reply::Search(response));
            }
            _ => bail!("invalid service reply frame sequence"),
        }
    }
}

fn write_payload(stream: &mut impl Write, payload: &[u8]) -> std::io::Result<()> {
    // Callers have checked `payload` against `MAX_MESSAGE`, so the length fits a u32.
    stream.write_all(&(payload.len() as u32).to_le_bytes())?;
    stream.write_all(payload)
}

fn read_size(stream: &mut impl Read) -> std::io::Result<usize> {
    let mut size = [0u8; 4];
    stream.read_exact(&mut size)?;
    Ok(u32::from_le_bytes(size) as usize)
}

fn read_payload(stream: &mut impl Read, size: usize) -> std::io::Result<Vec<u8>> {
    let mut data = vec![0; size];
    stream.read_exact(&mut data)?;
    Ok(data)
}

#[cfg(test)]
mod tests;
