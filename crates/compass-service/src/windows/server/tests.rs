use super::*;
use crate::test_support::entry;
use crate::windows::client::{connect_wakeup_pipe, request_on};
use crate::windows::test_support::{start_test_server, stop_test_server, test_pipe_name};

#[test]
fn accept_reports_a_client_that_left_before_the_wait() {
    let name = test_pipe_name();
    let pipe = create_pipe(&name, true).unwrap();
    connect_wakeup_pipe(&name).unwrap();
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
    let (name, stop, server) = start_test_server(vec![entry("C:\\a\\report.txt")]);
    let clients: Vec<_> = (0..8)
        .map(|_| {
            let name = name.clone();
            thread::spawn(move || {
                for _ in 0..150 {
                    request_on(&name, Request::Status)?;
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

fn failure(error: &str) -> Result<(), String> {
    Err(error.to_owned())
}

#[test]
fn a_lasting_spawn_failure_is_logged_once() {
    let mut reports = ListenerReports::new();
    let (severity, line) = reports
        .record(Operation::StartHandler, failure("no threads"))
        .unwrap();
    assert_eq!(severity, Severity::Warning);
    assert_eq!(
        line,
        "pipe listener: cannot start a client handler: no threads"
    );
    for _ in 0..5 {
        assert!(reports
            .record(Operation::StartHandler, failure("no threads"))
            .is_none());
    }
}

#[test]
fn another_operation_succeeding_does_not_recover_a_spawn_failure() {
    let mut reports = ListenerReports::new();
    assert!(reports
        .record(Operation::StartHandler, failure("no threads"))
        .is_some());
    assert!(reports.record(Operation::AcceptClient, Ok(())).is_none());
    assert!(reports.record(Operation::CreateInstance, Ok(())).is_none());
    assert!(reports
        .record(Operation::StartHandler, failure("no threads"))
        .is_none());
    let (severity, line) = reports.record(Operation::StartHandler, Ok(())).unwrap();
    assert_eq!(severity, Severity::Info);
    assert_eq!(line, "pipe listener: can start client handlers again");
    assert!(reports.record(Operation::StartHandler, Ok(())).is_none());
    assert!(reports
        .record(Operation::StartHandler, failure("no threads"))
        .is_some());
}

#[test]
fn failures_of_two_operations_in_one_iteration_are_both_logged() {
    let mut reports = ListenerReports::new();
    let accept = reports
        .record(Operation::AcceptClient, failure("broken pipe"))
        .unwrap();
    let create = reports
        .record(Operation::CreateInstance, failure("out of memory"))
        .unwrap();
    assert_eq!(
        accept.1,
        "pipe listener: cannot accept a client: broken pipe"
    );
    assert_eq!(
        create.1,
        "pipe listener: cannot create an instance: out of memory"
    );
    assert!(reports
        .record(Operation::AcceptClient, failure("broken pipe"))
        .is_none());
    assert!(reports
        .record(Operation::CreateInstance, failure("out of memory"))
        .is_none());
}

#[test]
fn a_replacement_instance_does_not_recover_a_failing_successor() {
    let mut reports = ListenerReports::new();
    let successor = || failure("no resources");
    assert!(reports
        .record(Operation::CreateSuccessor, successor())
        .is_some());
    assert!(reports.record(Operation::AcceptClient, Ok(())).is_none());
    assert!(reports.record(Operation::CreateInstance, Ok(())).is_none());
    assert!(reports
        .record(Operation::CreateSuccessor, successor())
        .is_none());
    let (_, line) = reports.record(Operation::CreateSuccessor, Ok(())).unwrap();
    assert_eq!(line, "pipe listener: can create the next instance again");
}

#[test]
fn a_changed_error_text_is_logged_again() {
    let mut reports = ListenerReports::new();
    assert!(reports
        .record(Operation::CreateInstance, failure("first"))
        .is_some());
    let (_, line) = reports
        .record(Operation::CreateInstance, failure("second"))
        .unwrap();
    assert_eq!(line, "pipe listener: cannot create an instance: second");
}
