use super::*;

#[test]
fn a_look_that_does_not_end_is_given_up_and_not_started_again_until_it_does() {
    static LONG: Bounded = Bounded::new("long", Duration::from_secs(30));
    static SHORT: Bounded = Bounded::new("short", Duration::from_millis(20));
    assert_eq!(LONG.ask(|| vec![true]), [true]);
    let (release, released) = mpsc::channel::<()>();
    let stuck = SHORT.ask(move || {
        let _ = released.recv();
        vec![true]
    });
    assert!(stuck.is_empty());
    let meanwhile: Vec<bool> = SHORT.ask(|| panic!("asked while the first is stuck"));
    assert!(meanwhile.is_empty());
    assert_eq!(LONG.ask(|| 7), 7, "another question has a gate of its own");
    release.send(()).unwrap();
    while SHORT.asking.load(Ordering::Acquire) {
        thread::yield_now();
    }
    let again = (0..100).find_map(|_| SHORT.ask(|| Some(7)));
    assert_eq!(again, Some(7));
}
