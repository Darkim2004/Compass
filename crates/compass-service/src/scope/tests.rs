#[cfg(windows)]
use super::*;

#[cfg(windows)]
#[test]
fn paths_are_compared_by_identity_not_by_spelling() {
    let data = Path::new("C:\\ProgramData\\Compass");
    assert!(path_is_under(
        Path::new("c:\\programdata\\COMPASS\\index.db-wal"),
        data
    ));
    assert!(path_is_under(Path::new("C:/ProgramData/Compass/"), data));
    assert!(path_eq(Path::new("c:\\PROGRAMDATA\\compass\\"), data));
    assert!(!Path::new("c:\\programdata\\COMPASS\\index.db").starts_with(data));
    assert!(!path_is_under(
        Path::new("C:\\ProgramData\\Compass-old\\x"),
        data
    ));
    assert!(!path_is_under(Path::new("C:\\ProgramData"), data));
    assert!(path_is_under(Path::new("c:\\Users"), Path::new("C:\\")));
}
