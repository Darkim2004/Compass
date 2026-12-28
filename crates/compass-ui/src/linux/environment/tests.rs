use super::*;

#[test]
fn a_launched_program_gets_what_was_taken_from_the_launcher() {
    let _ = CORE_EVENTS_WERE.set("1".into());
    let context = AppLaunchContext::new();
    give_to_launched(&context);
    let expected = format!("{CORE_EVENTS}=1");
    assert!(context.environment().contains(&expected.into()));
}
