use super::*;
use crate::windows::test_support::TestAddress;
use crate::Unreachable;

#[test]
fn a_total_deadline_includes_the_wait_for_a_free_instance() {
    let address = TestAddress::new();
    let (release, released) = std::sync::mpsc::channel::<()>();
    address.serve_one(move |pipe| {
        let _ = released.recv();
        drop(pipe);
    });
    let holder = open_pipe_client(address.name()).unwrap();
    let started = Instant::now();
    let error =
        request_on_with_timeout(address.name(), Request::Status, Duration::from_millis(300))
            .unwrap_err();
    let elapsed = started.elapsed();
    drop(holder);
    drop(release);
    assert!(
        format!("{error:#}").contains("did not reply within 0.3 s"),
        "{error:#}"
    );
    assert_eq!(crate::unreachable(&error), Some(Unreachable::NotResponding));
    assert!(elapsed < Duration::from_secs(2), "took {elapsed:?}");
}
