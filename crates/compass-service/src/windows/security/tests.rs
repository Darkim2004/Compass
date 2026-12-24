use super::*;
use crate::test_support::TestServer;
use crate::windows::client::open_pipe_client;
use std::os::windows::io::AsRawHandle;

#[test]
fn clients_refuse_pipes_owned_by_untrusted_accounts() {
    let server = TestServer::start(Vec::new());
    let name = server.address.name();
    let client = open_pipe_client(name).unwrap();
    let handle = client.as_raw_handle() as HANDLE;
    verify_server_owner(handle, true, name).unwrap();

    let privileged_owner = ObjectOwner::of(handle).unwrap().is_privileged();
    let strict = verify_server_owner(handle, false, name);
    assert_eq!(strict.is_ok(), privileged_owner, "{strict:?}");
    if let Err(err) = strict {
        assert!(err.to_string().contains("refusing to use"));
    }
    drop(client);
    server.stop();
}
