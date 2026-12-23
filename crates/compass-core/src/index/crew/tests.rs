use super::*;

#[test]
fn half_the_processors_search_and_never_more_than_four() {
    let helpers = [1, 2, 3, 4, 6, 8, 12, 64].map(helpers_on);
    assert_eq!(helpers, [0, 0, 0, 1, 2, 3, 3, 3]);
}

#[test]
fn searches_share_the_helpers_and_give_them_back() {
    let busy = AtomicUsize::new(0);
    let crew = Crew::eager(&busy, 3);
    let first = crew.hire();
    assert_eq!(first.count, 3);
    let second = crew.hire();
    assert_eq!(second.count, 0);
    drop(second);
    assert_eq!(busy.load(Ordering::Relaxed), 3);
    drop(first);
    assert_eq!(crew.hire().count, 3);
    assert_eq!(busy.load(Ordering::Relaxed), 0);
}

#[test]
fn no_more_helpers_than_there_are_work_at_once() {
    let (busy, working) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let crew = Crew::eager(&busy, 3);
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for _ in 0..2_000 {
                    let hired = crew.hire();
                    let others = working.fetch_add(hired.count, Ordering::SeqCst);
                    assert!(others + hired.count <= 3);
                    working.fetch_sub(hired.count, Ordering::SeqCst);
                }
            });
        }
    });
    assert_eq!(busy.load(Ordering::Relaxed), 0);
}
