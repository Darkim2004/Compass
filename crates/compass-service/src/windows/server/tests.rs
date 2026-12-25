use super::*;
use crate::state::State;
use crate::test_support::{entry, TestServer};
use crate::windows::test_support::TestAddress;
use crate::{Reply, Request};
use std::io::Read;
use std::sync::{mpsc, RwLock};
use std::time::Instant;

#[test]
fn accept_reports_a_client_that_left_before_the_wait() {
    let address = TestAddress::new();
    let pipe = create_pipe(address.name(), true).unwrap();
    connect_wakeup_pipe(address.name()).unwrap();
    assert!(!accept_client(&pipe).unwrap());
}

#[test]
fn the_pipe_name_never_disappears_under_a_stream_of_short_requests() {
    let server = TestServer::start(vec![entry("C:\\a\\report.txt")]);
    thread::scope(|scope| {
        let clients: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    for _ in 0..150 {
                        server.request(Request::Status)?;
                        let _ = server.address.touch();
                    }
                    anyhow::Ok(())
                })
            })
            .collect();
        for client in clients {
            client.join().unwrap().unwrap();
        }
    });
    assert!(!server.is_finished(), "listener exited");
    server.stop();
}

#[test]
fn a_second_host_is_refused_before_the_first_serves_and_the_first_still_answers() {
    let address = TestAddress::new();
    let first = address.listener();
    assert!(Listener::claim(address.name().to_owned()).is_err());
    let server = TestServer::serving(address, first, Vec::new());
    assert!(Listener::claim(server.address.name().to_owned()).is_err());
    assert!(matches!(
        server.request(Request::Status),
        Ok(Reply::Status(_))
    ));
    server.stop();
}

fn answer_within(pipe: Handle, patience: Duration) -> Result<()> {
    let entries = (0..20_000)
        .map(|i| entry(&format!("C:\\{}\\{i}", "long".repeat(20))))
        .collect();
    let (scan_tx, _scan_rx) = mpsc::channel();
    let shared = Arc::new(RwLock::new(State::new(entries)));
    answer(pipe, shared, scan_tx, patience)
}

fn assert_dropped_in_time(outcome: Result<()>, started: Instant) {
    let elapsed = started.elapsed();
    let error = format!("{:#}", outcome.unwrap_err());
    assert!(error.contains("in time"), "{error}");
    assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
}

fn connected(address: &TestAddress) -> (Handle, TimedPipe) {
    let pipe = create_pipe(address.name(), true).unwrap();
    let client = address.connect(Limit::Idle(Duration::from_secs(5)));
    assert!(accept_client(&pipe).unwrap());
    (pipe, client)
}

#[test]
fn a_client_that_sends_nothing_is_dropped() {
    let (host, mut client) = connected(&TestAddress::new());
    let started = Instant::now();
    let outcome = answer_within(host, Duration::from_millis(200));
    assert_dropped_in_time(outcome, started);
    assert_eq!(client.read(&mut [0; 1]).unwrap(), 0);
}

#[test]
fn a_client_that_does_not_read_its_reply_is_dropped() {
    let (host, mut client) = connected(&TestAddress::new());
    let everything = Request::Search(Box::default());
    crate::protocol::write_request(&mut client, &everything).unwrap();
    let started = Instant::now();
    let outcome = answer_within(host, Duration::from_millis(200));
    assert_dropped_in_time(outcome, started);
}

#[test]
fn rebuild_authorization_works_with_an_identification_level_client() {
    let server = TestServer::start(Vec::new());
    match server.request(Request::Rebuild).unwrap() {
        Reply::Ack => {}
        Reply::Error(message) => assert_eq!(message, "administrator privileges are required"),
        other => panic!("unexpected reply {other:?}"),
    }
    server.stop();
}
