use super::*;
use crate::windows::test_support::test_pipe_name;
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};

/// A pipe server that accepts one client, reads nothing and never
/// replies, holding the connection until `release` is dropped.
fn silent_server(name: &str) -> std::sync::mpsc::Sender<()> {
    let wide_name = wide(name);
    let pipe = unsafe {
        CreateNamedPipeW(
            wide_name.as_ptr(),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            65536,
            65536,
            0,
            null(),
        )
    };
    assert_ne!(pipe, INVALID_HANDLE_VALUE, "{}", io::Error::last_os_error());
    let pipe = pipe as usize;
    let (release, released) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let pipe = pipe as HANDLE;
        unsafe { ConnectNamedPipe(pipe, null_mut()) };
        let _ = released.recv();
        unsafe { CloseHandle(pipe) };
    });
    release
}

#[test]
fn a_service_that_accepts_and_never_replies_times_out() {
    let name = test_pipe_name();
    let release = silent_server(&name);
    let started = Instant::now();
    let error =
        request_on_with_timeout(&name, Request::Status, Duration::from_millis(300)).unwrap_err();
    let elapsed = started.elapsed();
    drop(release);
    assert!(
        format!("{error:#}").contains("did not reply within 0.3 s"),
        "{error:#}"
    );
    assert_eq!(
        crate::unreachable(&error),
        Some(crate::Unreachable::NotResponding)
    );
    assert!(elapsed < Duration::from_secs(3), "took {elapsed:?}");
}

#[test]
fn the_idle_limit_also_ends_a_request_to_a_silent_service() {
    let name = test_pipe_name();
    let release = silent_server(&name);
    let error = exchange(
        &name,
        Request::Status,
        Limit::Idle(Duration::from_millis(300)),
    )
    .unwrap_err();
    drop(release);
    assert!(
        format!("{error:#}").contains("did not reply within 0.3 s"),
        "{error:#}"
    );
    assert_eq!(
        crate::unreachable(&error),
        Some(crate::Unreachable::NotResponding)
    );
}

#[test]
fn a_total_deadline_includes_the_wait_for_a_free_instance() {
    // The only instance is held by another client, so every attempt
    // finds the pipe busy; without a total deadline this waits 5 s.
    let name = test_pipe_name();
    let release = silent_server(&name);
    let holder = open_pipe_client(&name).unwrap();
    let started = Instant::now();
    let error =
        request_on_with_timeout(&name, Request::Status, Duration::from_millis(300)).unwrap_err();
    let elapsed = started.elapsed();
    drop(holder);
    drop(release);
    assert!(
        format!("{error:#}").contains("did not reply within 0.3 s"),
        "{error:#}"
    );
    assert_eq!(
        crate::unreachable(&error),
        Some(crate::Unreachable::NotResponding)
    );
    assert!(elapsed < Duration::from_secs(2), "took {elapsed:?}");
}

#[test]
fn a_timed_request_still_gets_a_prompt_reply() {
    use crate::test_support::entry;
    use crate::windows::test_support::{start_test_server, stop_test_server};
    let (name, stop, server) = start_test_server(vec![entry("C:\\a\\report.txt")]);
    let Reply::Status(status) =
        request_on_with_timeout(&name, Request::Status, Duration::from_millis(2000)).unwrap()
    else {
        panic!("expected status");
    };
    assert_eq!(status.indexed_entries, 1);
    stop_test_server(&name, &stop, server);
}

/// A total limit whose deadline has passed.
fn expired() -> Limit {
    Limit::Total {
        at: Instant::now() - Duration::from_millis(1),
        after: Duration::from_millis(300),
    }
}

#[test]
fn past_the_deadline_nothing_is_read_or_written_even_when_it_could_be() {
    use crate::test_support::entry;
    use crate::windows::test_support::{start_test_server, stop_test_server};
    let (name, stop, server) = start_test_server(vec![entry("C:\\a\\report.txt")]);
    let open = || {
        let deadline = Instant::now() + Duration::from_secs(2);
        TimedPipe::new(
            open_pipe(&name, FILE_FLAG_OVERLAPPED, deadline)
                .unwrap()
                .into(),
            Limit::total(Duration::from_secs(2)),
        )
        .unwrap()
    };

    // A write the pipe would accept at once.
    let mut stream = open();
    stream.limit = expired();
    let error = write_request(&mut stream, &Request::Status).unwrap_err();
    assert!(format!("{error:#}").contains("in time"), "{error:#}");
    drop(stream);

    // A reply already waiting in the pipe.
    let mut stream = open();
    write_request(&mut stream, &Request::Status).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    stream.limit = expired();
    let error = read_reply_frames(&mut stream).unwrap_err();
    assert!(format!("{error:#}").contains("in time"), "{error:#}");
    drop(stream);

    stop_test_server(&name, &stop, server);
}
