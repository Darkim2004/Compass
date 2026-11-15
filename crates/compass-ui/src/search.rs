//! Searching from the window: the page's text becomes a ranked request to
//! the service, and the answer goes back to the page as an event.
//!
//! One worker thread sends the requests, one at a time. While it waits for
//! a reply only the newest request is kept: typing ahead of the service
//! costs one search, not one per keystroke, and a request overtaken while
//! waiting is never answered (the page ignores stale answers anyway).

use compass_core::{Entry, SearchIndex, SearchRequest};
use compass_service::{Reply, Request};
use serde::Serialize;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// The whole budget of one request: waiting for a pipe instance, sending
/// and reading the reply. Past it the page shows "not responding" and the
/// next request is tried.
const REPLY_DEADLINE: Duration = Duration::from_secs(2);

/// What the page shows of an entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Row {
    pub path: String,
    pub name: String,
    pub is_dir: bool,
    pub attributes: u32,
    pub modified: Option<i64>,
}

impl From<Entry> for Row {
    fn from(entry: Entry) -> Self {
        Self {
            path: entry.path,
            name: entry.name,
            is_dir: entry.is_dir,
            attributes: entry.attributes,
            modified: entry.modified,
        }
    }
}

/// How a search ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Outcome {
    Ok {
        entries: Vec<Row>,
        complete: bool,
        warnings: Vec<String>,
    },
    /// Nothing to search for; nothing was sent.
    Empty,
    /// Refused before sending.
    Invalid { message: String },
    /// The service's pipe does not exist.
    NotRunning { message: String },
    /// No reply within `REPLY_DEADLINE`.
    NotResponding { message: String },
    /// Any other failure, the service's own errors included.
    Failed { message: String },
}

/// The answer to the page's request number `seq`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SearchReply {
    pub seq: u64,
    #[serde(flatten)]
    pub outcome: Outcome,
}

/// The request for what was typed, or `None` when there is nothing to
/// search for. Ranked, files and folders alike. Fuzzy only applies to plain
/// query text: the core refuses it for a wildcard query (and for no query
/// or an exact one, which Step 4's filters will be able to ask for).
pub fn build_request(text: &str, limit: usize, fuzzy: bool) -> Option<SearchRequest> {
    let query = text.trim();
    if query.is_empty() {
        return None;
    }
    Some(SearchRequest {
        query: Some(query.to_owned()),
        fuzzy: fuzzy && !has_wildcard(query),
        kind: "any".into(),
        limit: Some(limit),
        rank: true,
        ..SearchRequest::default()
    })
}

/// The characters that make a query a wildcard pattern in the core
/// (`contains_glob_meta` there; the tests check the two agree).
fn has_wildcard(query: &str) -> bool {
    query
        .chars()
        .any(|character| matches!(character, '*' | '?' | '[' | '{'))
}

/// Build, validate locally and send one search.
fn run(text: &str, limit: usize, fuzzy: bool) -> Outcome {
    let Some(request) = build_request(text, limit, fuzzy) else {
        return Outcome::Empty;
    };
    // The same validation the service runs, without the round trip.
    if let Err(error) = SearchIndex::new(Vec::new()).search(&request) {
        return Outcome::Invalid {
            message: format!("{error:#}"),
        };
    }
    let request = Request::Search(Box::new(request));
    match compass_service::request_with_timeout(request, REPLY_DEADLINE) {
        Ok(Reply::Search(response)) => Outcome::Ok {
            entries: response.entries.into_iter().map(Row::from).collect(),
            complete: response.complete,
            warnings: response.warnings,
        },
        Ok(Reply::Error(message)) => Outcome::Failed { message },
        Ok(_) => Outcome::Failed {
            message: "unexpected reply from the Compass service".into(),
        },
        Err(error) => failure(&error),
    }
}

/// Tell a missing pipe and a silent service from every other failure.
fn failure(error: &anyhow::Error) -> Outcome {
    let message = format!("{error:#}");
    let io_kind = |kind: std::io::ErrorKind| {
        error.chain().any(|cause| {
            cause
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == kind)
        })
    };
    // The client names a spent deadline this way whatever was underway.
    if message.contains("did not reply within") || io_kind(std::io::ErrorKind::TimedOut) {
        Outcome::NotResponding { message }
    } else if io_kind(std::io::ErrorKind::NotFound) {
        Outcome::NotRunning { message }
    } else {
        Outcome::Failed { message }
    }
}

struct Job {
    seq: u64,
    text: String,
}

/// The newest request not yet started, and the signal that one arrived.
type Slot = Arc<(Mutex<Option<Job>>, Condvar)>;

/// Hands the page's searches to the worker thread.
pub struct Searcher {
    slot: Slot,
}

impl Searcher {
    /// Start the worker. `deliver` is called on it with each answer.
    pub fn start(
        limit: usize,
        fuzzy: bool,
        deliver: impl Fn(SearchReply) + Send + 'static,
    ) -> std::io::Result<Self> {
        Self::with(move |text| run(text, limit, fuzzy), deliver)
    }

    fn with(
        run: impl Fn(&str) -> Outcome + Send + 'static,
        deliver: impl Fn(SearchReply) + Send + 'static,
    ) -> std::io::Result<Self> {
        let slot: Slot = Arc::default();
        let worker = Arc::clone(&slot);
        // The worker lives as long as the process, like the window.
        std::thread::Builder::new()
            .name("search".into())
            .spawn(move || loop {
                let job = {
                    let (waiting, arrived) = &*worker;
                    let mut waiting = waiting.lock().unwrap_or_else(|lock| lock.into_inner());
                    loop {
                        if let Some(job) = waiting.take() {
                            break job;
                        }
                        waiting = arrived
                            .wait(waiting)
                            .unwrap_or_else(|lock| lock.into_inner());
                    }
                };
                deliver(SearchReply {
                    seq: job.seq,
                    outcome: run(&job.text),
                });
            })?;
        Ok(Self { slot })
    }

    /// Search for `text`; a request still waiting for the worker is
    /// replaced and never answered.
    pub fn submit(&self, seq: u64, text: String) {
        let (waiting, arrived) = &*self.slot;
        *waiting.lock().unwrap_or_else(|lock| lock.into_inner()) = Some(Job { seq, text });
        arrived.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn typed_text_becomes_a_ranked_request_for_files_and_folders() {
        let request = build_request("  discord ", 50, true).unwrap();
        assert_eq!(
            request,
            SearchRequest {
                query: Some("discord".into()),
                fuzzy: true,
                kind: "any".into(),
                limit: Some(50),
                rank: true,
                ..SearchRequest::default()
            }
        );
        assert!(!build_request("discord", 8, false).unwrap().fuzzy);
        assert_eq!(
            build_request("my file", 8, true).unwrap().query.unwrap(),
            "my file"
        );
    }

    #[test]
    fn nothing_typed_sends_nothing() {
        assert_eq!(build_request("", 50, true), None);
        assert_eq!(build_request("  \t ", 50, true), None);
    }

    /// Whatever is typed, the request must pass the core's validation with
    /// the fuzzy setting on: the core refuses fuzzy for wildcard queries.
    #[test]
    fn every_built_request_passes_the_core_validation() {
        let index = SearchIndex::new(Vec::new());
        for text in [
            "a",
            "ab",
            "abc",
            "*.rs",
            "repo?t",
            "[ab]c",
            "{a,b}",
            "a*b?c",
            "C:\\x",
            ":)",
            "\"q\"",
            "caf\u{e9}",
            "a b c",
            "]",
            "}",
        ] {
            for fuzzy in [true, false] {
                let request = build_request(text, 50, fuzzy).unwrap();
                assert_eq!(request.fuzzy, fuzzy && !has_wildcard(text), "{text}");
                if let Err(error) = index.search(&request) {
                    panic!("{text:?} (fuzzy {fuzzy}) was refused: {error:#}");
                }
            }
        }
        // And the wildcard test is the core's: a fuzzy request the builder
        // would not have made is refused for exactly these characters.
        for character in ['*', '?', '[', '{'] {
            let mut request = build_request("abc", 50, true).unwrap();
            request.query = Some(format!("ab{character}c"));
            assert!(index.search(&request).is_err(), "{character}");
        }
    }

    #[test]
    fn failures_are_told_apart() {
        let missing = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::NotFound))
            .context("connect to Compass service pipe");
        assert!(matches!(failure(&missing), Outcome::NotRunning { .. }));
        let silent = anyhow::anyhow!("the reply was complete only after the deadline")
            .context("the Compass service did not reply within 2 s");
        assert!(matches!(failure(&silent), Outcome::NotResponding { .. }));
        let stalled = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::TimedOut));
        assert!(matches!(failure(&stalled), Outcome::NotResponding { .. }));
        let denied =
            anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert!(matches!(failure(&denied), Outcome::Failed { .. }));
    }

    #[test]
    fn a_reply_is_one_flat_object_tagged_with_its_status() {
        let reply = SearchReply {
            seq: 7,
            outcome: Outcome::Ok {
                entries: vec![Row {
                    path: r"C:\a\b.txt".into(),
                    name: "b.txt".into(),
                    is_dir: false,
                    attributes: 2,
                    modified: None,
                }],
                complete: false,
                warnings: vec!["scanning".into()],
            },
        };
        assert_eq!(
            serde_json::to_value(&reply).unwrap(),
            serde_json::json!({
                "seq": 7,
                "status": "ok",
                "entries": [{
                    "path": r"C:\a\b.txt", "name": "b.txt", "is_dir": false,
                    "attributes": 2, "modified": null
                }],
                "complete": false,
                "warnings": ["scanning"],
            })
        );
        let reply = SearchReply {
            seq: 8,
            outcome: Outcome::NotRunning {
                message: "no pipe".into(),
            },
        };
        assert_eq!(
            serde_json::to_value(&reply).unwrap(),
            serde_json::json!({ "seq": 8, "status": "not_running", "message": "no pipe" })
        );
        let reply = SearchReply {
            seq: 9,
            outcome: Outcome::Empty,
        };
        assert_eq!(
            serde_json::to_value(&reply).unwrap(),
            serde_json::json!({ "seq": 9, "status": "empty" })
        );
    }

    #[test]
    fn only_the_newest_waiting_request_is_run() {
        let (started, starts) = mpsc::channel::<String>();
        let (release, released) = mpsc::channel::<()>();
        let (delivered, deliveries) = mpsc::channel::<SearchReply>();
        let searcher = Searcher::with(
            move |text| {
                started.send(text.to_owned()).unwrap();
                released.recv().unwrap();
                Outcome::Invalid {
                    message: text.to_owned(),
                }
            },
            move |reply| delivered.send(reply).unwrap(),
        )
        .unwrap();
        let wait = Duration::from_secs(10);

        searcher.submit(1, "d".into());
        assert_eq!(starts.recv_timeout(wait).unwrap(), "d");
        // Typed while the first is with the service: only the last waits.
        searcher.submit(2, "di".into());
        searcher.submit(3, "dis".into());
        release.send(()).unwrap();
        assert_eq!(deliveries.recv_timeout(wait).unwrap().seq, 1);
        assert_eq!(starts.recv_timeout(wait).unwrap(), "dis");
        release.send(()).unwrap();
        let reply = deliveries.recv_timeout(wait).unwrap();
        assert_eq!(
            (reply.seq, reply.outcome),
            (
                3,
                Outcome::Invalid {
                    message: "dis".into()
                }
            )
        );
        // Nothing ran for the request that was overtaken.
        assert!(starts.try_recv().is_err());
        assert!(deliveries.try_recv().is_err());
    }
}
