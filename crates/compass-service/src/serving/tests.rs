use super::*;
use crate::test_support::{entry, TestServer};

#[test]
fn a_listener_keeps_serving_after_clients_disconnect_early() {
    let server = TestServer::start(vec![entry("C:\\a\\report.txt")]);
    for _ in 0..50 {
        let _ = server.address.touch();
    }
    let Reply::Status(status) = server.request(Request::Status).unwrap() else {
        panic!("expected status");
    };
    assert_eq!(status.indexed_entries, 1);
    assert!(
        !server.is_finished(),
        "listener exited after early disconnects"
    );
    server.stop();
}

#[test]
fn concurrent_clients_are_all_answered() {
    let server = TestServer::start(vec![entry("C:\\a\\report.txt")]);
    thread::scope(|scope| {
        let clients: Vec<_> = (0..16)
            .map(|_| scope.spawn(|| server.request(Request::Status).map(|_| ())))
            .collect();
        for client in clients {
            client.join().unwrap().unwrap();
        }
    });
    server.stop();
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
        format!("{CHANNEL} listener: cannot start a client handler: no threads")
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
    assert_eq!(
        line,
        format!("{CHANNEL} listener: can start client handlers again")
    );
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
        format!("{CHANNEL} listener: cannot accept a client: broken pipe")
    );
    assert_eq!(
        create.1,
        format!("{CHANNEL} listener: cannot create an instance: out of memory")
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
    assert_eq!(
        line,
        format!("{CHANNEL} listener: can create the next instance again")
    );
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
    assert_eq!(
        line,
        format!("{CHANNEL} listener: cannot create an instance: second")
    );
}
