//! IPC messages and their wire framing.
//!
//! Every frame is a four-byte little-endian payload length followed by JSON,
//! at most `MAX_MESSAGE` bytes. Search replies are split into start, chunk
//! and end frames, so the limit applies per frame rather than per result set.
//! The framing does not depend on the transport; so far only the Windows
//! named-pipe host uses it.
#![cfg_attr(not(windows), allow(dead_code))]

use anyhow::{anyhow, bail, Context, Result};
use compass_core::{Condition, Entry, SearchRequest};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};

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
    /// When the last full scan finished (Unix seconds), whatever its coverage.
    pub last_full_scan_unix: Option<i64>,
    /// When the index last changed: a full scan, an early NTFS name publish,
    /// or an incremental journal/watcher update (Unix seconds).
    pub last_update_unix: Option<i64>,
    pub scan_in_progress: bool,
    /// The messages of `conditions`, for clients that predate them.
    pub warnings: Vec<String>,
    /// Why the most recent recovery rescan ran. The rescan itself resolves the
    /// condition, so this is informational and does not affect `complete`.
    #[serde(default)]
    pub last_rescan_reason: Option<String>,
    /// As in a search reply. Absent from older services.
    #[serde(default)]
    pub indexing: bool,
    /// As in a search reply. Absent from older services.
    #[serde(default)]
    pub conditions: Vec<Condition>,
}

/// Why a request reached no service that answers, for clients that must
/// tell these apart (the launcher) without reading the error's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unreachable {
    /// The pipe does not exist: the service is not running.
    NotRunning,
    /// The service did not answer within the deadline.
    NotResponding,
    /// Something holds the pipe that is not the Compass service.
    Refused,
}

/// What `error`, from `request` or `request_with_timeout`, says about the
/// service, if it is one of the `Unreachable` cases.
pub fn unreachable(error: &anyhow::Error) -> Option<Unreachable> {
    let io_kind = |kind: std::io::ErrorKind| {
        error.chain().any(|cause| {
            cause
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == kind)
        })
    };
    // anyhow finds a context value at any depth of the chain.
    if error.downcast_ref::<NoReply>().is_some() || io_kind(std::io::ErrorKind::TimedOut) {
        Some(Unreachable::NotResponding)
    } else if error.downcast_ref::<Refused>().is_some() {
        Some(Unreachable::Refused)
    } else if io_kind(std::io::ErrorKind::NotFound) {
        Some(Unreachable::NotRunning)
    } else {
        None
    }
}

/// The context a client gives an exchange whose deadline ran out.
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

/// The context a client gives a pipe whose owner it does not accept.
#[derive(Debug)]
pub(crate) struct Refused;

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the pipe does not belong to the Compass service")
    }
}

#[derive(Debug, Serialize, Deserialize)]
enum WireReply {
    Single(Reply),
    SearchStart {
        complete: bool,
        warnings: Vec<String>,
        /// Absent from older services.
        #[serde(default)]
        indexing: bool,
        /// Absent from older services.
        #[serde(default)]
        conditions: Vec<Condition>,
    },
    SearchChunk {
        entries: Vec<Entry>,
    },
    SearchEnd,
}

/// Client side: send one request.
pub(crate) fn write_request(stream: &mut impl Write, request: &Request) -> Result<()> {
    let payload = serde_json::to_vec(request).context("serialize service request")?;
    if payload.len() > MAX_MESSAGE {
        bail!("request exceeds the service protocol limit");
    }
    write_payload(stream, &payload).context("write service request")
}

/// Server side: read one request. A request the server cannot accept
/// yields the error reply to send instead.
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
                },
            )?;
            write_search_chunks(stream, &response.entries)?;
            write_frame(stream, &WireReply::SearchEnd)
        }
        other => write_frame(stream, &WireReply::Single(other.clone())),
    }
}

/// The JSON of a `WireReply::SearchChunk` around its entries.
const CHUNK_PREFIX: &[u8] = br#"{"SearchChunk":{"entries":["#;
const CHUNK_SUFFIX: &[u8] = b"]}}";

/// Send `entries` as chunk frames. Each entry is serialized once,
/// straight into the frame being filled; one that would push the frame
/// past the limit is moved to the start of the next frame instead.
fn write_search_chunks(stream: &mut impl Write, entries: &[Entry]) -> Result<()> {
    let mut frame = Vec::with_capacity(64 * 1024);
    frame.extend_from_slice(CHUNK_PREFIX);
    for entry in entries {
        let start = frame.len();
        let first = start == CHUNK_PREFIX.len();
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
        frame.truncate(CHUNK_PREFIX.len());
        // Without the comma that joined it to the previous entry.
        frame.extend_from_slice(&moved[1..]);
        if frame.len() + CHUNK_SUFFIX.len() > MAX_MESSAGE {
            bail!("a search entry exceeds the IPC frame limit");
        }
    }
    if frame.len() > CHUNK_PREFIX.len() {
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
    // The reply being assembled, from its start frame on.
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
            } if search.is_none() => {
                search = Some(compass_core::Response {
                    entries: Vec::new(),
                    complete,
                    warnings,
                    indexing,
                    conditions,
                });
            }
            WireReply::SearchChunk { entries } => {
                let Some(response) = search.as_mut() else {
                    bail!("received a search chunk before its start frame");
                };
                response.entries.extend(entries);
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

/// Callers check `payload` against `MAX_MESSAGE` first.
fn write_payload(stream: &mut impl Write, payload: &[u8]) -> std::io::Result<()> {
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
mod tests {
    use super::*;

    #[test]
    fn a_search_from_an_older_client_is_unranked_and_a_ranked_one_round_trips() {
        let request: Request =
            serde_json::from_str(r#"{"Search":{"query":"discord","kind":"any","limit":5}}"#)
                .unwrap();
        let Request::Search(request) = request else {
            panic!("not a search: {request:?}");
        };
        assert!(!request.rank);
        assert_eq!(request.limit, Some(5));
        let ranked = SearchRequest {
            rank: true,
            ..*request
        };
        let text = serde_json::to_string(&Request::Search(Box::new(ranked.clone()))).unwrap();
        let Request::Search(decoded) = serde_json::from_str(&text).unwrap() else {
            panic!("not a search: {text}");
        };
        assert_eq!(*decoded, ranked);
    }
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

    /// The payload of every frame in `bytes`.
    fn frames(mut bytes: &[u8]) -> Vec<&[u8]> {
        let mut frames = Vec::new();
        while !bytes.is_empty() {
            let size = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
            frames.push(&bytes[4..4 + size]);
            bytes = &bytes[4 + size..];
        }
        frames
    }

    #[test]
    fn chunk_frames_are_the_json_of_the_chunk_message() {
        // Chunks are assembled by hand around entries serialized once, so
        // they must be exactly what the message type serializes to.
        let entries = vec![entry("C:\\a\\one.txt"), entry("C:\\b\\\"two\".txt")];
        let mut bytes = Vec::new();
        write_search_chunks(&mut bytes, &entries).unwrap();
        let expected = serde_json::to_vec(&WireReply::SearchChunk {
            entries: entries.clone(),
        })
        .unwrap();
        assert_eq!(frames(&bytes), vec![expected.as_slice()]);

        // No entries, no chunk.
        let mut bytes = Vec::new();
        write_search_chunks(&mut bytes, &[]).unwrap();
        assert!(bytes.is_empty());
    }

    #[test]
    fn chunks_fill_frames_up_to_the_limit_and_never_beyond() {
        // Entries of about 1 MiB: three fit a frame, the fourth does not.
        let big = |tag: usize| entry(&format!("C:\\{tag}\\{}", "x".repeat(1024 * 1024)));
        let entries: Vec<_> = (0..7).map(big).collect();
        let mut bytes = Vec::new();
        write_reply(
            &mut bytes,
            &Reply::Search(compass_core::Response::new(entries.clone())),
        )
        .unwrap();
        let frames = frames(&bytes);
        // Start, three chunks (3 + 3 + 1 entries), end.
        assert_eq!(frames.len(), 5);
        assert!(frames.iter().all(|frame| frame.len() <= MAX_MESSAGE));
        let Reply::Search(response) = read_reply_frames(&mut std::io::Cursor::new(bytes)).unwrap()
        else {
            panic!("expected search");
        };
        assert_eq!(response.entries, entries);

        // An entry that cannot fit any frame is an error, not a broken frame.
        let huge = entry(&"y".repeat(MAX_MESSAGE));
        assert!(write_search_chunks(&mut Vec::new(), std::slice::from_ref(&huge)).is_err());
        assert!(write_search_chunks(&mut Vec::new(), &[entry("C:\\ok"), huge]).is_err());
    }

    #[test]
    fn completeness_indexing_and_conditions_round_trip_and_an_older_start_frame_lacks_them() {
        let sent = compass_core::Response {
            entries: vec![entry("C:\\a\\one.txt")],
            complete: false,
            warnings: vec!["scanning".into()],
            indexing: true,
            conditions: vec![compass_core::Condition::info(
                compass_core::condition::code::INDEX_LOADING,
                "scanning",
            )],
        };
        let mut bytes = Vec::new();
        write_reply(&mut bytes, &Reply::Search(sent.clone())).unwrap();
        let Reply::Search(received) = read_reply_frames(&mut std::io::Cursor::new(bytes)).unwrap()
        else {
            panic!("expected search");
        };
        assert_eq!(received, sent);

        // A service from before issue #5 sends no `indexing`.
        let mut bytes = Vec::new();
        let start = br#"{"SearchStart":{"complete":false,"warnings":["denied"]}}"#;
        write_payload(&mut bytes, start).unwrap();
        write_frame(&mut bytes, &WireReply::SearchEnd).unwrap();
        let Reply::Search(received) = read_reply_frames(&mut std::io::Cursor::new(bytes)).unwrap()
        else {
            panic!("expected search");
        };
        assert!(!received.complete && !received.indexing);
        assert_eq!(received.warnings, ["denied"]);
        // Nor `conditions`: a newer client reads its warnings as legacy ones.
        assert!(received.conditions.is_empty());
        assert_eq!(
            received.conditions(),
            [compass_core::Condition::legacy("denied")]
        );
    }

    #[test]
    fn unreachable_services_are_told_apart_by_type_not_text() {
        use std::io::{Error, ErrorKind};
        let missing = anyhow::Error::from(Error::from(ErrorKind::NotFound))
            .context("connect to Compass service pipe");
        assert_eq!(unreachable(&missing), Some(Unreachable::NotRunning));
        // Whatever the text and however deep the context.
        let silent = anyhow!("the reply was complete only after the deadline")
            .context(NoReply(std::time::Duration::from_secs(2)))
            .context("search");
        assert_eq!(unreachable(&silent), Some(Unreachable::NotResponding));
        assert!(format!("{silent:#}").contains("did not reply within 2 s"));
        let stalled = anyhow::Error::from(Error::from(ErrorKind::TimedOut));
        assert_eq!(unreachable(&stalled), Some(Unreachable::NotResponding));
        let squatted = anyhow!("owned by another user").context(Refused);
        assert_eq!(unreachable(&squatted), Some(Unreachable::Refused));
        let renamed = anyhow!("the Compass service did not reply within 2 s");
        assert_eq!(unreachable(&renamed), None, "the text alone means nothing");
    }

    #[test]
    fn malformed_frame_order_is_rejected() {
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &WireReply::SearchEnd).unwrap();
        assert!(read_reply_frames(&mut std::io::Cursor::new(bytes)).is_err());
    }

    #[test]
    fn requests_round_trip_and_unacceptable_ones_get_an_error_reply() {
        let mut bytes = Vec::new();
        write_request(&mut bytes, &Request::Status).unwrap();
        let request = read_request(&mut std::io::Cursor::new(bytes)).unwrap();
        assert!(matches!(request, Ok(Request::Status)));

        let oversized = ((MAX_MESSAGE + 1) as u32).to_le_bytes();
        let rejected = read_request(&mut std::io::Cursor::new(oversized)).unwrap();
        assert!(matches!(rejected, Err(Reply::Error(message)) if message.contains("limit")));

        let mut garbage = Vec::new();
        write_payload(&mut garbage, b"not json").unwrap();
        let rejected = read_request(&mut std::io::Cursor::new(garbage)).unwrap();
        assert!(matches!(rejected, Err(Reply::Error(message)) if message.starts_with("invalid")));

        // A truncated stream is a transport failure, not a reply.
        assert!(read_request(&mut std::io::Cursor::new([1u8, 0])).is_err());
    }
}
