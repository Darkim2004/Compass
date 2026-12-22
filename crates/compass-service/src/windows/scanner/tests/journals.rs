use super::*;
use crate::windows::scanner::journals::caught_up;

#[test]
fn journals_catch_up_on_their_own_whatever_another_did() {
    let keys = || ["b:", "e:", "f:", "g:"].map(String::from).into_iter();
    let unreachable_journals = BTreeSet::from(["g:".to_owned()]);
    let pending = [false, true, false, false];
    assert_eq!(
        caught_up(keys(), &pending, &[2], &unreachable_journals),
        BTreeSet::from(["b:".to_owned()])
    );
    assert_eq!(
        caught_up(keys(), &pending, &[], &unreachable_journals),
        BTreeSet::from(["b:".to_owned(), "f:".to_owned()])
    );
}
