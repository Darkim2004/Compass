use super::*;

#[test]
fn a_failure_is_known_by_the_context_it_was_given() {
    let error = anyhow!("access denied")
        .context("create C:\\ProgramData\\Compass")
        .context(HostFailure::DataDirectory);
    assert_eq!(HostFailure::of(&error), HostFailure::DataDirectory);
    assert_eq!(HostFailure::of(&error).exit_code(), 2);
    assert!(format!("{error:#}").starts_with("the data directory is not usable: "));

    let error = anyhow!("first instance taken")
        .context("named pipe listener failed")
        .context(HostFailure::Pipe);
    assert_eq!(HostFailure::of(&error).code(), code::HOST_PIPE);
    assert_eq!(HostFailure::of(&anyhow!("anything")), HostFailure::Other);
    assert_eq!(HostFailure::Other.exit_code(), 1);
}
