//! IPC messages and their wire framing.
//!
//! Every frame is a four-byte little-endian payload length followed by JSON,
//! at most `MAX_MESSAGE` bytes. Search replies are split into start, chunk
//! and end frames, so the limit applies per frame rather than per result set.
//! The framing does not depend on the transport; so far only the Windows
//! named-pipe host uses it.
#![cfg_attr(not(windows), allow(dead_code))]

use anyhow::{anyhow, bail, Context, Result};
use compass_core::{Entry, SearchRequest};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};

pub(crate) const MAX_MESSAGE: usize = 4 * 1024 * 1024;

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
    pub last_scan_unix: Option<i64>,
    pub scan_in_progress: bool,
    pub warnings: Vec<String>,
    /// Why the most recent recovery rescan ran. The rescan itself resolves the
    /// condition, so this is informational and does not affect `complete`.
    #[serde(default)]
    pub last_rescan_reason: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum WireReply {
    Single(Reply),
    SearchStart {
        complete: bool,
        warnings: Vec<String>,
    },
    SearchChunk {
        entries: Vec<Entry>,
    },
    SearchEnd,
}

pub(crate) fn write_reply(stream: &mut impl Write, reply: &Reply) -> Result<()> {
    match reply {
        Reply::Search(response) => {
            write_frame(
                stream,
                &WireReply::SearchStart {
                    complete: response.complete,
                    warnings: response.warnings.clone(),
                },
            )?;
            let empty_size = serde_json::to_vec(&WireReply::SearchChunk { entries: vec![] })?.len();
            let mut batch = Vec::new();
            let mut batch_bytes = 0usize;
            for entry in &response.entries {
                let entry_bytes = serde_json::to_vec(entry)?.len();
                let added = entry_bytes + usize::from(!batch.is_empty());
                if empty_size + batch_bytes + added > MAX_MESSAGE {
                    if batch.is_empty() {
                        return Err(anyhow!("a search entry exceeds the IPC frame limit"));
                    }
                    write_frame(
                        stream,
                        &WireReply::SearchChunk {
                            entries: std::mem::take(&mut batch),
                        },
                    )?;
                    batch_bytes = 0;
                }
                if empty_size + entry_bytes > MAX_MESSAGE {
                    return Err(anyhow!("a search entry exceeds the IPC frame limit"));
                }
                batch_bytes += entry_bytes + usize::from(!batch.is_empty());
                batch.push(entry.clone());
            }
            if !batch.is_empty() {
                write_frame(stream, &WireReply::SearchChunk { entries: batch })?;
            }
            write_frame(stream, &WireReply::SearchEnd)
        }
        other => write_frame(stream, &WireReply::Single(other.clone())),
    }
}

pub(crate) fn write_frame(stream: &mut impl Write, frame: &WireReply) -> Result<()> {
    let payload = serde_json::to_vec(frame).context("serialize service reply frame")?;
    if payload.len() > MAX_MESSAGE {
        return Err(anyhow!("service reply frame exceeds the protocol limit"));
    }
    stream.write_all(&(payload.len() as u32).to_le_bytes())?;
    stream.write_all(&payload)?;
    Ok(())
}

pub(crate) fn read_reply_frames(stream: &mut impl Read) -> Result<Reply> {
    let mut search: Option<(Vec<Entry>, bool, Vec<String>)> = None;
    loop {
        let mut size = [0u8; 4];
        stream
            .read_exact(&mut size)
            .context("read service reply size")?;
        let size = u32::from_le_bytes(size) as usize;
        if size > MAX_MESSAGE {
            bail!("service reply frame exceeds the protocol limit");
        }
        let mut data = vec![0; size];
        stream
            .read_exact(&mut data)
            .context("read service reply frame")?;
        let frame: WireReply =
            serde_json::from_slice(&data).context("decode service reply frame")?;
        match frame {
            WireReply::Single(reply) if search.is_none() => return Ok(reply),
            WireReply::SearchStart { complete, warnings } if search.is_none() => {
                search = Some((Vec::new(), complete, warnings));
            }
            WireReply::SearchChunk { entries } => {
                let Some((results, _, _)) = search.as_mut() else {
                    bail!("received a search chunk before its start frame");
                };
                results.extend(entries);
            }
            WireReply::SearchEnd => {
                let Some((entries, complete, warnings)) = search.take() else {
                    bail!("received a search end frame without a start frame");
                };
                return Ok(Reply::Search(compass_core::Response {
                    entries,
                    complete,
                    warnings,
                }));
            }
            _ => bail!("invalid service reply frame sequence"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::entry;

    #[test]
    fn large_search_round_trips_across_frames() {
        let entries = (0..25_000)
            .map(|i| {
                entry(&format!(
                    "C:\\{}\\{i}\\report.txt",
                    "long-directory".repeat(15)
                ))
            })
            .collect::<Vec<_>>();
        let expected = entries.clone();
        let mut bytes = Vec::new();
        write_reply(
            &mut bytes,
            &Reply::Search(compass_core::Response::new(entries)),
        )
        .unwrap();
        assert!(bytes.len() > MAX_MESSAGE);
        let Reply::Search(response) = read_reply_frames(&mut std::io::Cursor::new(bytes)).unwrap()
        else {
            panic!("expected search");
        };
        assert_eq!(response.entries, expected);
        assert!(response.complete);
    }

    #[test]
    fn malformed_frame_order_is_rejected() {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &WireReply::SearchEnd).unwrap();
        assert!(read_reply_frames(&mut std::io::Cursor::new(bytes)).is_err());
    }
}
