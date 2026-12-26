use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

#[test]
fn work_given_up_never_runs_and_work_begun_is_waited_for() {
    let ran = Arc::new(AtomicBool::new(false));
    let late = Arc::clone(&ran);
    let given_up = ask_within(Duration::from_millis(20), move || {
        late.store(true, Ordering::SeqCst);
    });
    assert_eq!(given_up, Err("the window did not answer".to_owned()));

    let stop = Arc::new(AtomicBool::new(false));
    let stopping = Arc::clone(&stop);
    let ui_thread = std::thread::spawn(move || {
        while !stopping.load(Ordering::SeqCst) {
            MainContext::default().iteration(false);
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    let slow = ask_within(Duration::from_millis(500), || {
        std::thread::sleep(Duration::from_millis(900));
        "done"
    });
    stop.store(true, Ordering::SeqCst);
    ui_thread.join().unwrap();
    assert_eq!(slow, Ok("done"));
    assert!(
        !ran.load(Ordering::SeqCst),
        "given up, and run all the same"
    );
}
