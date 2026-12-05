use super::*;

#[test]
fn paths_are_compared_by_identity_not_by_spelling() {
    // The same directory as the configuration and a change
    // notification may spell it.
    let data = Path::new("C:\\ProgramData\\Compass");
    assert!(path_is_under(
        Path::new("c:\\programdata\\COMPASS\\index.db-wal"),
        data
    ));
    assert!(path_is_under(Path::new("C:/ProgramData/Compass/"), data));
    assert!(path_eq(Path::new("c:\\PROGRAMDATA\\compass\\"), data));
    // The standard library compares these components exactly.
    assert!(!Path::new("c:\\programdata\\COMPASS\\index.db").starts_with(data));
    assert!(!path_is_under(
        Path::new("C:\\ProgramData\\Compass-old\\x"),
        data
    ));
    assert!(!path_is_under(Path::new("C:\\ProgramData"), data));
    // A volume root contains everything on it.
    assert!(path_is_under(Path::new("c:\\Users"), Path::new("C:\\")));
}
