use super::*;

#[test]
fn a_named_folder_counts_only_when_it_is_absolute() {
    let home = || Some(PathBuf::from("/home/a"));
    let folder = |named: Option<&str>, home| chosen(named.map(PathBuf::from), home, ".config");
    assert_eq!(folder(Some("/srv/x"), home()), Some("/srv/x".into()));
    for ignored in [Some("x"), Some(""), None] {
        assert_eq!(folder(ignored, home()), Some("/home/a/.config".into()));
    }
    assert_eq!(folder(None, None), None);
    assert_eq!(folder(None, Some("".into())), None);
}
