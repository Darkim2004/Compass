use super::*;
use crate::test_support::entry;
use crate::windows::client::{connect_wakeup_pipe, request_on};
use crate::windows::test_support::{start_test_server, stop_test_server, test_pipe_name};

#[test]
fn accept_reports_a_client_that_left_before_the_wait() {
    let name = test_pipe_name();
    let pipe = create_pipe(&name, true).unwrap();
    connect_wakeup_pipe(&name).unwrap(); // connects, then closes immediately
    assert!(!accept_client(&pipe).unwrap());
}

#[test]
fn listener_keeps_serving_after_clients_disconnect_early() {
    let (name, stop, server) = start_test_server(vec![entry("C:\\a\\report.txt")]);
    for _ in 0..50 {
        let _ = connect_wakeup_pipe(&name);
    }
    let Reply::Status(status) = request_on(&name, Request::Status).unwrap() else {
        panic!("expected status");
    };
    assert_eq!(status.indexed_entries, 1);
    assert!(
        !server.is_finished(),
        "listener exited after early disconnects"
    );
    stop_test_server(&name, &stop, server);
}

#[test]
fn concurrent_clients_wait_for_a_free_instance_instead_of_failing() {
    let (name, stop, server) = start_test_server(vec![entry("C:\\a\\report.txt")]);
    let clients: Vec<_> = (0..16)
        .map(|_| {
            let name = name.clone();
            thread::spawn(move || request_on(&name, Request::Status).map(|_| ()))
        })
        .collect();
    for client in clients {
        client.join().unwrap().unwrap();
    }
    stop_test_server(&name, &stop, server);
}

#[test]
fn the_pipe_name_never_disappears_under_a_stream_of_short_requests() {
    // A launcher sends a request per keystroke. With the next instance
    // created only after the current one was handed off, a reply that
    // closed its instance first left no instance at all, and a client
    // then failed with "file not found" instead of waiting.
    let (name, stop, server) = start_test_server(vec![entry("C:\\a\\report.txt")]);
    let clients: Vec<_> = (0..8)
        .map(|_| {
            let name = name.clone();
            thread::spawn(move || {
                for _ in 0..150 {
                    request_on(&name, Request::Status)?;
                    // Some clients leave before being served.
                    let _ = connect_wakeup_pipe(&name);
                }
                anyhow::Ok(())
            })
        })
        .collect();
    for client in clients {
        client.join().unwrap().unwrap();
    }
    assert!(!server.is_finished(), "listener exited");
    stop_test_server(&name, &stop, server);
}

#[test]
fn rebuild_authorization_works_with_an_identification_level_client() {
    let (name, stop, server) = start_test_server(Vec::new());
    match request_on(&name, Request::Rebuild).unwrap() {
        Reply::Ack => {}
        Reply::Error(message) => assert_eq!(message, "administrator privileges are required"),
        other => panic!("unexpected reply {other:?}"),
    }
    stop_test_server(&name, &stop, server);
}
