use super::*;

#[test]
fn only_a_full_path_that_is_there_is_acted_on() {
    let refused = |path: &str| existing(path, "Cannot").unwrap_err().to_string();
    assert_eq!(refused("etc"), "Cannot: it is not a full path.");
    assert_eq!(
        refused("/etc\0"),
        "Cannot: the path contains a NUL character."
    );
    assert_eq!(refused("/no/such/file"), "Cannot: it no longer exists.");
    assert_eq!(existing("/etc", "Cannot").unwrap(), Path::new("/etc"));
}

#[test]
fn a_name_that_is_not_text_is_not_copied() {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::OsStr::from_bytes(b"/tmp/\xff");
    let error = copy_text(&native::text(name)).unwrap_err().to_string();
    assert!(error.contains("not valid text"), "{error}");
}

// It is a batch file in recent lists of types, and a program or unknown in others.
#[test]
fn a_dos_program_is_never_handed_to_its_program() {
    let handling = handling("application/x-msdos-program");
    assert_ne!(handling, Handling::ByItsProgram);
}

#[test]
fn a_program_is_refused_and_a_script_is_text() {
    for program in [
        "application/x-executable",
        "application/x-sharedlib",
        "application/x-pie-executable",
        "application/vnd.microsoft.portable-executable",
        "application/x-ms-dos-executable",
        "application/x-msdownload",
        "application/x-msi",
        "application/x-ms-shortcut",
        "application/java-archive",
        "application/x-java-archive",
        "application/x-appimage",
        "application/vnd.appimage",
        "application/x-iso9660-appimage",
    ] {
        assert_eq!(handling(program), Handling::Refused, "{program}");
    }
    for script in [
        "application/x-shellscript",
        "text/x-python",
        "application/x-perl",
        "application/x-desktop",
        "application/x-bat",
        "application/x-java-jnlp-file",
    ] {
        assert_eq!(handling(script), Handling::AsText, "{script}");
    }
    for file in [
        "text/plain",
        "text/html",
        "application/pdf",
        "application/zip",
        FOLDER_TYPE,
    ] {
        assert_eq!(handling(file), Handling::ByItsProgram, "{file}");
    }
}

#[test]
fn a_link_is_what_it_leads_to() {
    let folder = std::env::temp_dir().join(format!("compass-ui-links-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let program = folder.join("setup.exe");
    std::fs::write(&program, b"MZ").unwrap();
    let link = |to: &Path, name: &str| {
        let link = folder.join(name);
        std::os::unix::fs::symlink(to, &link).unwrap();
        kind_of(&link)
    };
    let of_program = link(&program, "notes.txt").unwrap();
    let of_folder = link(&folder, "photos").unwrap();
    let of_nothing = link(Path::new("/no/such/file"), "lost");
    std::fs::remove_dir_all(&folder).unwrap();
    assert_eq!(handling(&of_program), Handling::Refused, "{of_program}");
    assert_eq!(of_folder, FOLDER_TYPE);
    assert!(of_nothing.is_err());
}
