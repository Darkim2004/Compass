use super::*;

#[test]
fn a_search_from_an_older_client_is_unranked_and_a_ranked_one_round_trips() {
    let request: Request =
        serde_json::from_str(r#"{"Search":{"query":"discord","kind":"any","limit":5}}"#).unwrap();
    let Request::Search(request) = request else {
        panic!("not a search: {request:?}");
    };
    assert!(!request.rank);
    assert_eq!(request.limit, Some(5));
    assert!(request.also.is_empty());
    let ranked = SearchRequest {
        rank: true,
        also: vec!["C:\\a\\one.txt".into()],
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
    let entries = vec![entry("C:\\a\\one.txt"), entry("C:\\b\\\"two\".txt")];
    let mut bytes = Vec::new();
    write_search_chunks(&mut bytes, ENTRIES_PREFIX, &entries).unwrap();
    let expected = serde_json::to_vec(&WireReply::SearchChunk {
        entries: entries.clone(),
        also: Vec::new(),
    })
    .unwrap();
    assert_eq!(frames(&bytes), vec![expected.as_slice()]);

    let mut bytes = Vec::new();
    write_search_chunks(&mut bytes, ALSO_PREFIX, &entries).unwrap();
    let expected = serde_json::to_vec(&WireReply::SearchChunk {
        entries: Vec::new(),
        also: entries.clone(),
    })
    .unwrap();
    assert_eq!(frames(&bytes), vec![expected.as_slice()]);

    for prefix in [ENTRIES_PREFIX, ALSO_PREFIX] {
        let mut bytes = Vec::new();
        write_search_chunks(&mut bytes, prefix, &[]).unwrap();
        assert!(bytes.is_empty());
    }
}

#[test]
fn the_extra_entries_fill_frames_of_their_own_after_the_ranked_ones() {
    let big = |tag: usize| entry(&format!("C:\\{tag}\\{}", "x".repeat(1024 * 1024)));
    let sent = compass_core::Response {
        also: (10..15).map(big).collect(),
        ..compass_core::Response::new(vec![entry("C:\\a\\one.txt")])
    };
    let mut bytes = Vec::new();
    write_reply(&mut bytes, &Reply::Search(sent.clone())).unwrap();
    let frames = frames(&bytes);
    // Start, the ranked chunk, extra chunks of 3 + 2 entries, end.
    assert_eq!(frames.len(), 5);
    assert!(frames.iter().all(|frame| frame.len() <= MAX_MESSAGE));
    let Reply::Search(received) = read_reply_frames(&mut std::io::Cursor::new(bytes)).unwrap()
    else {
        panic!("expected search");
    };
    assert_eq!(received, sent);
}

#[derive(Deserialize)]
enum OldWireReply {
    SearchChunk { entries: Vec<Entry> },
}

#[test]
fn an_older_client_reads_extra_chunks_as_empty_and_a_newer_one_reads_old_chunks() {
    let mut bytes = Vec::new();
    write_search_chunks(&mut bytes, ALSO_PREFIX, &[entry("C:\\a\\one.txt")]).unwrap();
    let OldWireReply::SearchChunk { entries } = serde_json::from_slice(frames(&bytes)[0]).unwrap();
    assert!(entries.is_empty());

    let old = br#"{"SearchChunk":{"entries":[]}}"#;
    let WireReply::SearchChunk { entries, also } = serde_json::from_slice(old).unwrap() else {
        panic!("expected a chunk");
    };
    assert!(entries.is_empty() && also.is_empty());
}

#[test]
fn chunks_fill_frames_up_to_the_limit_and_never_beyond() {
    let big = |tag: usize| entry(&format!("C:\\{tag}\\{}", "x".repeat(1024 * 1024)));
    let entries: Vec<_> = (0..7).map(big).collect();
    let mut bytes = Vec::new();
    write_reply(
        &mut bytes,
        &Reply::Search(compass_core::Response::new(entries.clone())),
    )
    .unwrap();
    let frames = frames(&bytes);
    // Start, chunks of 3 + 3 + 1 entries (three of 1 MiB fit a frame), end.
    assert_eq!(frames.len(), 5);
    assert!(frames.iter().all(|frame| frame.len() <= MAX_MESSAGE));
    let Reply::Search(response) = read_reply_frames(&mut std::io::Cursor::new(bytes)).unwrap()
    else {
        panic!("expected search");
    };
    assert_eq!(response.entries, entries);

    let huge = entry(&"y".repeat(MAX_MESSAGE));
    assert!(
        write_search_chunks(&mut Vec::new(), ENTRIES_PREFIX, std::slice::from_ref(&huge)).is_err()
    );
    assert!(
        write_search_chunks(&mut Vec::new(), ENTRIES_PREFIX, &[entry("C:\\ok"), huge]).is_err()
    );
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
        also: Vec::new(),
        unopened: Some(Unopened {
            drives: vec![compass_core::UnopenedDrive {
                path: "G:\\".into(),
                device: "\\Device\\Volume{1}".into(),
            }],
            complete_without: true,
        }),
    };
    let mut bytes = Vec::new();
    write_reply(&mut bytes, &Reply::Search(sent.clone())).unwrap();
    let Reply::Search(received) = read_reply_frames(&mut std::io::Cursor::new(bytes)).unwrap()
    else {
        panic!("expected search");
    };
    assert_eq!(received, sent);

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
    let stale = anyhow::Error::from(Error::from(ErrorKind::ConnectionRefused))
        .context("connect to /run/compass/compass.sock");
    assert_eq!(unreachable(&stale), Some(Unreachable::NotRunning));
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
fn a_status_of_another_version_is_read_with_what_it_says_of_its_volumes() {
    let older = r#"{"Status":{"indexed_entries":3,"complete":true,"last_full_scan_unix":null,
        "last_update_unix":null,"scan_in_progress":false,"warnings":[]}}"#;
    let Reply::Status(status) = serde_json::from_str(older).unwrap() else {
        panic!("not a status");
    };
    assert!(status.volumes.is_empty());

    let newer = older.replace(
        r#""warnings":[]"#,
        r#""warnings":[],"volumes":[
            {"path":"C:/","state":"ready","complete":true,"followed":"journal","files":2},
            {"path":"D:/","state":"dreaming","followed":"telepathy","mood":"calm"}]"#,
    );
    let Reply::Status(status) = serde_json::from_str(&newer).unwrap() else {
        panic!("not a status");
    };
    let read: Vec<_> = status
        .volumes
        .iter()
        .map(|volume| (volume.state, volume.followed, volume.files))
        .collect();
    assert_eq!(
        read,
        [
            (VolumeState::Ready, Followed::Journal, 2),
            (VolumeState::Unknown, Followed::Unknown, 0)
        ]
    );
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

    assert!(read_request(&mut std::io::Cursor::new([1u8, 0])).is_err());
}

#[test]
fn a_status_carries_the_drives_not_opened_and_an_older_one_lacks_them() {
    let older = r#"{"Status":{"indexed_entries":1,"complete":true,"last_full_scan_unix":null,"last_update_unix":null,"scan_in_progress":false,"warnings":[]}}"#;
    let Reply::Status(status) = serde_json::from_str(older).unwrap() else {
        panic!("not a status");
    };
    assert_eq!(status.unopened, None);
    assert!(!serde_json::to_string(&status).unwrap().contains("unopened"));
    let unopened = Some(Unopened {
        drives: Vec::new(),
        complete_without: true,
    });
    let sent = Reply::Status(Status {
        unopened: unopened.clone(),
        ..status
    });
    let mut bytes = Vec::new();
    write_reply(&mut bytes, &sent).unwrap();
    let Reply::Status(received) = read_reply_frames(&mut std::io::Cursor::new(bytes)).unwrap()
    else {
        panic!("expected a status");
    };
    assert_eq!(received.unopened, unopened);
}
