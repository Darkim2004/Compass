use super::*;

#[test]
fn a_saved_quit_leaves_and_one_asked_meanwhile_is_not_a_second_one() {
    let mut quitting = Quitting::default();
    assert_eq!(quitting.asked(3), Next::Save(1));
    assert_eq!(quitting.asked(3), Next::Nothing);
    quitting.answered(4, true);
    assert_eq!(quitting.failed_at, None);
}

#[test]
fn after_a_failed_save_only_a_second_quit_leaves() {
    let mut quitting = Quitting::default();
    assert_eq!(quitting.asked(3), Next::Save(1));
    assert_eq!(quitting.asked(3), Next::Nothing);
    quitting.answered(3, false);
    assert_eq!(quitting.asked(3), Next::Exit);
}

#[test]
fn a_save_in_between_forgets_the_failure() {
    let mut quitting = Quitting::default();
    assert_eq!(quitting.asked(3), Next::Save(1));
    quitting.answered(3, false);
    assert_eq!(quitting.asked(4), Next::Save(2));
    quitting.answered(4, false);
    assert_eq!(quitting.asked(4), Next::Exit);
}
