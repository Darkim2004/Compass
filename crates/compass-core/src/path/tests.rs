use super::*;

#[test]
fn a_folded_key_unites_the_spellings_windows_takes_for_one_path() {
    let key = |path| PathRule::Folded.key(path);
    assert_eq!(key("C:\\Dir\\ΟΔΟΣ\\"), key("c:/dir/οδος"));
    assert_eq!(key("C:\\"), "c:");
    assert_eq!(key("\\"), "/");
}

#[test]
fn an_exact_key_keeps_all_but_trailing_slashes() {
    let key = |path| PathRule::Exact.key(path);
    assert_eq!(key("/r/Case/README.txt"), "/r/Case/README.txt");
    assert_eq!(key("/r/a\\b"), "/r/a\\b");
    assert_eq!(key("/r/x\\"), "/r/x\\");
    assert_eq!(key("/r/x//"), "/r/x");
    assert_eq!(key("/"), "/");
}

#[test]
fn the_native_rule_is_that_of_the_system_compass_runs_on() {
    let expected = if cfg!(windows) { "c:/dir" } else { "C:\\Dir" };
    assert_eq!(path_identity_key("C:\\Dir"), expected);
}
