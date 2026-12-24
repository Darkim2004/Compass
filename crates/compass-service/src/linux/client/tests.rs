use super::*;
use crate::linux::test_support::TestAddress;
use crate::test_support::TestServer;
use crate::{unreachable, Unreachable};
use nix::sys::socket::{bind, listen, Backlog};
use std::io::Read;
use std::sync::mpsc;
use std::time::Instant;

const SHORT: Duration = Duration::from_millis(300);

fn ask(endpoints: &[Endpoint], limit: Limit) -> Result<Reply> {
    exchange(endpoints, &Request::Status, limit)
}

#[test]
fn without_a_socket_or_with_a_stale_one_the_service_is_not_running() {
    let address = TestAddress::new();
    let assert_not_running = || {
        let error = address
            .exchange(Request::Status, Limit::total(Duration::from_secs(2)))
            .unwrap_err();
        assert_eq!(unreachable(&error), Some(Unreachable::NotRunning));
        let text = format!("{error:#}");
        assert!(
            text.starts_with("the Compass service is not running: connect to /"),
            "{text}"
        );
    };
    assert_not_running();
    address.leave_stale();
    assert_not_running();
}

#[test]
fn a_client_goes_on_from_a_stale_own_socket_to_the_next() {
    let own = TestAddress::new();
    own.leave_stale();
    let server = TestServer::start(Vec::new());
    let endpoints = [
        Endpoint::at(own.path()),
        Endpoint::at(server.address.path()),
    ];
    let reply = ask(&endpoints, Limit::total(Duration::from_secs(2))).unwrap();
    assert!(matches!(reply, Reply::Status(_)));
    server.stop();
}

#[test]
fn a_client_does_not_go_on_from_a_host_that_runs_without_replying() {
    let own = TestAddress::new();
    let (release, released) = mpsc::channel::<()>();
    own.serve_one(move |stream| {
        let _ = released.recv();
        drop(stream);
    });
    let server = TestServer::start(Vec::new());
    let endpoints = [
        Endpoint::at(own.path()),
        Endpoint::at(server.address.path()),
    ];
    let error = ask(&endpoints, Limit::total(SHORT)).unwrap_err();
    drop(release);
    assert_eq!(unreachable(&error), Some(Unreachable::NotResponding));
    server.stop();
}

#[test]
fn a_service_run_by_another_account_than_root_is_sent_nothing() {
    if geteuid().is_root() {
        eprintln!("root may be the service");
        return;
    }
    let address = TestAddress::new();
    let (sender, received) = mpsc::channel();
    address.serve_one(move |mut stream| {
        let mut request = Vec::new();
        let _ = stream.read_to_end(&mut request);
        let _ = sender.send(request);
    });
    let service = Endpoint {
        path: address.path(),
        is_service: true,
    };
    let error = ask(&[service], Limit::total(Duration::from_secs(2))).unwrap_err();
    assert_eq!(unreachable(&error), Some(Unreachable::Refused));
    assert!(received.recv().unwrap().is_empty());
}

#[test]
fn a_full_queue_ends_at_the_deadline() {
    let address = TestAddress::new();
    let listener = socket::socket(
        AddressFamily::Unix,
        SockType::Stream,
        SockFlag::SOCK_CLOEXEC,
        None,
    )
    .unwrap();
    let path = address.path();
    bind(listener.as_raw_fd(), &UnixAddr::new(&path).unwrap()).unwrap();
    listen(&listener, Backlog::new(1).unwrap()).unwrap();
    let mut queued = Vec::new();
    while let Ok(waiting) = connect(&path, Limit::total(Duration::from_millis(100))) {
        queued.push(waiting);
    }
    assert!(!queued.is_empty());

    let started = Instant::now();
    let error = address
        .exchange(Request::Status, Limit::total(SHORT))
        .unwrap_err();
    let elapsed = started.elapsed();
    assert!(
        format!("{error:#}").contains("did not reply within 0.3 s"),
        "{error:#}"
    );
    assert_eq!(unreachable(&error), Some(Unreachable::NotResponding));
    assert!(elapsed < Duration::from_secs(3), "took {elapsed:?}");
}

#[test]
fn a_path_too_long_for_a_socket_is_named_in_the_error() {
    let path = std::env::temp_dir().join("x".repeat(120));
    let error = ask(&[Endpoint::at(path.clone())], Limit::total(SHORT)).unwrap_err();
    assert!(
        format!("{error:#}").contains(path.to_str().unwrap()),
        "{error:#}"
    );
    assert_eq!(unreachable(&error), None);
}

#[test]
fn an_account_outside_the_group_is_told_how_to_get_in() {
    let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
    let limit = Limit::total(Duration::from_secs(2));
    let endpoint = |is_service| Endpoint {
        path: "/run/compass/compass.sock".into(),
        is_service,
    };
    let service = format!("{:#}", explained(&endpoint(true), denied(), limit));
    assert!(service.contains("usermod -aG compass NAME"), "{service}");
    let other = format!("{:#}", explained(&endpoint(false), denied(), limit));
    assert!(!other.contains("usermod"), "{other}");
}

#[test]
fn only_root_may_be_the_service_and_the_account_itself_a_host_of_its_own() {
    const ME: u32 = 1000;
    assert!(is_trusted(true, 0, ME));
    assert!(!is_trusted(true, ME, ME));
    assert!(!is_trusted(true, 1001, ME));
    assert!(is_trusted(false, 0, ME));
    assert!(is_trusted(false, ME, ME));
    assert!(!is_trusted(false, 1001, ME));
}
