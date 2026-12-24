use super::*;
use crate::test_support::{entry, TestServer};
use crate::windows::test_support::TestAddress;
use crate::{Reply, Request};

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
fn rebuild_authorization_works_with_an_identification_level_client() {
    let server = TestServer::start(Vec::new());
    match server.request(Request::Rebuild).unwrap() {
        Reply::Ack => {}
        Reply::Error(message) => assert_eq!(message, "administrator privileges are required"),
        other => panic!("unexpected reply {other:?}"),
    }
    server.stop();
}
