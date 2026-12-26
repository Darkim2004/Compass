use super::*;
use crate::linux::test_support::TestAddress;
use crate::test_support::TestServer;
use crate::{unreachable, Unreachable};
use nix::sys::socket::{bind, listen, Backlog};
use std::io::Read;
use std::os::unix::net::UnixListener;
use std::sync::mpsc;
use std::thread;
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
fn a_service_run_by_an_account_that_does_not_own_its_folder_is_sent_nothing() {
    let folder = std::env::temp_dir();
    if std::fs::metadata(&folder).unwrap().uid() == geteuid().as_raw() {
        eprintln!("this account may be the service there");
        return;
    }
    let path = folder.join(format!("compass-refused-{}.sock", std::process::id()));
    let listener = UnixListener::bind(&path).unwrap();
    let request = thread::spawn(move || {
        let mut request = Vec::new();
        let _ = listener.accept().unwrap().0.read_to_end(&mut request);
        request
    });
    let service = Endpoint {
        path: path.clone(),
        is_service: true,
    };
    let error = ask(&[service], Limit::total(Duration::from_secs(2))).unwrap_err();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(unreachable(&error), Some(Unreachable::Refused));
    assert!(request.join().unwrap().is_empty());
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
    let service = explained(&endpoint(true), denied(), limit);
    assert_eq!(unreachable(&service), Some(Unreachable::NotAdmitted));
    let told = format!("{service:#}");
    assert!(told.contains("usermod -aG compass NAME"), "{told}");
    let other = explained(&endpoint(false), denied(), limit);
    assert_eq!(unreachable(&other), None);
    assert!(!format!("{other:#}").contains("usermod"), "{other:#}");
}

#[test]
fn only_root_and_the_host_expected_there_are_trusted() {
    const HOST: u32 = 1000;
    assert!(is_trusted(0, HOST));
    assert!(is_trusted(HOST, HOST));
    assert!(!is_trusted(1001, HOST));
}

#[test]
fn who_owns_the_folder_counts_only_for_the_services_socket() {
    let host = |is_service| {
        let path = "/compass.sock".into();
        host_of(&Endpoint { path, is_service }).unwrap()
    };
    assert_eq!(host(true), std::fs::metadata("/").unwrap().uid());
    assert_eq!(host(false), geteuid().as_raw());
}
