use super::*;

#[test]
fn what_began_in_one_showing_does_not_belong_to_the_next() {
    let showing = Showing::current();
    assert!(showing.is_current());
    Showing::end();
    assert!(!showing.is_current());
    assert!(Showing::current().is_current());
}
