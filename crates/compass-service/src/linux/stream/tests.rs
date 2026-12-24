use super::*;
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::time::Instant;

const BLOCK: usize = 32 * 1024;

fn fill(socket: &mut UnixStream) {
    let moment = Duration::from_millis(20);
    socket.set_write_timeout(Some(moment)).unwrap();
    while socket.write(&[0; BLOCK]).is_ok() {}
}

#[test]
fn a_reader_that_is_slow_to_take_a_large_write_still_ends_at_the_deadline() {
    let limit = Duration::from_secs(1);
    let (mut ours, mut theirs) = UnixStream::pair().unwrap();
    fill(&mut ours);
    let (done, finished) = channel::<()>();
    let reader = std::thread::spawn(move || {
        while finished.recv_timeout(limit * 9 / 10) == Err(RecvTimeoutError::Timeout) {
            theirs.read_exact(&mut [0; BLOCK]).unwrap();
        }
    });
    let mut stream = TimedSocket::new(ours, Limit::total(limit));
    let started = Instant::now();
    let outcome = stream.write_all(&[0; 8 * BLOCK]);
    let elapsed = started.elapsed();
    drop(done);
    reader.join().unwrap();
    assert!(elapsed < limit * 8 / 5, "took {elapsed:?}");
    assert_eq!(outcome.unwrap_err().kind(), io::ErrorKind::TimedOut);
}
