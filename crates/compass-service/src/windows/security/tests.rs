use super::*;
use crate::windows::client::open_pipe_client;
use crate::windows::test_support::{start_test_server, stop_test_server};
use std::os::windows::io::AsRawHandle;

#[test]
fn clients_refuse_pipes_owned_by_untrusted_accounts() {
    let (name, stop, server) = start_test_server(Vec::new());
    let client = open_pipe_client(&name).unwrap();
    let handle = client.as_raw_handle() as HANDLE;
    // Foreground overrides accept a pipe owned by the current user.
    verify_server_owner(handle, true, &name).unwrap();

    // Without that allowance only SYSTEM or Administrators may own the pipe.
    // This test process owns it, so the outcome depends on its elevation.
    let privileged_owner = ObjectOwner::of(handle).unwrap().is_privileged();
    let strict = verify_server_owner(handle, false, &name);
    assert_eq!(strict.is_ok(), privileged_owner, "{strict:?}");
    if let Err(err) = strict {
        assert!(err.to_string().contains("refusing to use"));
    }
    drop(client);
    stop_test_server(&name, &stop, server);
}
