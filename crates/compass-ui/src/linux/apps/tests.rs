use super::*;
use gtk::glib::KeyFile;

fn entry(text: &str) -> DesktopAppInfo {
    let keys = KeyFile::new();
    keys.load_from_data(text, glib::KeyFileFlags::NONE).unwrap();
    DesktopAppInfo::from_keyfile(&keys).unwrap()
}

#[test]
fn a_program_that_runs_another_is_not_the_application() {
    assert_eq!(program(Path::new("/bin/sh")), None);
    assert_eq!(program(Path::new("flatpak")), None);
    assert_eq!(program(Path::new("/opt/none/such")), None);
    let program = program(Path::new("ls")).unwrap();
    assert!(
        program.starts_with('/') && program.ends_with("/ls"),
        "{program}"
    );
}

#[test]
fn an_entry_that_is_hidden_from_menus_is_no_application() {
    let shown = |more: &str| {
        entry(&format!(
            "[Desktop Entry]\nType=Application\nName=A\nExec=ls\n{more}"
        ))
        .should_show()
    };
    assert!(shown(""));
    assert!(!shown("NoDisplay=true\n"));
    assert!(!shown("OnlyShowIn=NoSuchDesktop;\n"));
}
