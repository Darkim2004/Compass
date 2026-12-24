use super::*;
use crate::platform::test_support::{limit_to, TestAddress};
use crate::protocol::write_reply;
use crate::test_support::{entry, TestServer};
use crate::{unreachable, Unreachable};
use std::sync::mpsc;

const SHORT: Duration = Duration::from_millis(300);

fn silent_service() -> (TestAddress, mpsc::Sender<()>) {
    let address = TestAddress::new();
    let (release, released) = mpsc::channel::<()>();
    address.serve_one(move |stream| {
        let _ = released.recv();
        drop(stream);
    });
    (address, release)
}

fn assert_gave_up_after_short(error: &anyhow::Error) {
    assert!(
        format!("{error:#}").contains("did not reply within 0.3 s"),
        "{error:#}"
    );
    assert_eq!(unreachable(error), Some(Unreachable::NotResponding));
}

#[test]
fn a_service_that_accepts_and_never_replies_times_out() {
    let (address, release) = silent_service();
    let started = Instant::now();
    let error = address
        .exchange(Request::Status, Limit::total(SHORT))
        .unwrap_err();
    let elapsed = started.elapsed();
    drop(release);
    assert_gave_up_after_short(&error);
    assert!(elapsed < Duration::from_secs(3), "took {elapsed:?}");
}

#[test]
fn the_idle_limit_also_ends_a_request_to_a_silent_service() {
    let (address, release) = silent_service();
    let error = address
        .exchange(Request::Status, Limit::Idle(SHORT))
        .unwrap_err();
    drop(release);
    assert_gave_up_after_short(&error);
}

#[test]
fn a_reply_that_drips_byte_by_byte_still_ends_at_the_total_budget() {
    let address = TestAddress::new();
    address.serve_one(|mut stream| {
        let mut reply = Vec::new();
        write_reply(&mut reply, &Reply::Error("x".repeat(1000))).unwrap();
        for byte in reply {
            if stream.write_all(&[byte]).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    let started = Instant::now();
    let error = address
        .exchange(Request::Status, Limit::total(SHORT))
        .unwrap_err();
    let elapsed = started.elapsed();
    assert_gave_up_after_short(&error);
    assert!(elapsed < Duration::from_secs(3), "took {elapsed:?}");
}

#[test]
fn a_timed_request_still_gets_a_prompt_reply() {
    let server = TestServer::start(vec![entry("C:\\a\\report.txt")]);
    let limit = Limit::total(Duration::from_millis(2000));
    let Reply::Status(status) = server.address.exchange(Request::Status, limit).unwrap() else {
        panic!("expected status");
    };
    assert_eq!(status.indexed_entries, 1);
    server.stop();
}

fn already_expired() -> Limit {
    Limit::Total {
        at: Instant::now() - Duration::from_millis(1),
        after: SHORT,
    }
}

#[test]
fn past_the_deadline_nothing_is_read_or_written_even_when_it_could_be() {
    let server = TestServer::start(vec![entry("C:\\a\\report.txt")]);
    let ample = || Limit::total(Duration::from_secs(2));

    let mut stream = server.address.connect(already_expired());
    let error = write_request(&mut stream, &Request::Status).unwrap_err();
    assert!(format!("{error:#}").contains("in time"), "{error:#}");
    drop(stream);

    let mut stream = server.address.connect(ample());
    write_request(&mut stream, &Request::Status).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    limit_to(&mut stream, already_expired());
    let error = read_reply_frames(&mut stream).unwrap_err();
    assert!(format!("{error:#}").contains("in time"), "{error:#}");
    drop(stream);

    server.stop();
}
