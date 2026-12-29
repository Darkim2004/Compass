use super::*;

#[test]
fn an_entry_that_gives_the_settings_a_page_opens_one() {
    for (desktop, command) in [
        ("ubuntu:GNOME", "gnome-control-center wifi"),
        ("GNOME", "/usr/bin/gnome-control-center 'user-accounts'"),
        ("KDE", "systemsettings kcm_colors"),
        ("KDE", "kcmshell5 --icon preferences kcm_mouse"),
    ] {
        let command = Path::new(command);
        assert!(opens_a_page(command, programs_of(desktop)), "{command:?}");
    }
}

#[test]
fn the_arguments_come_without_the_program() {
    let command = Path::new("/usr/bin/kcmshell6 --icon 'a b' kcm_mouse");
    assert_eq!(arguments(command), ["--icon", "a b", "kcm_mouse"]);
    assert!(arguments(Path::new("systemsettings")).is_empty());
    assert!(arguments(Path::new("'unfinished")).is_empty());
}

#[test]
fn the_words_of_kde_are_separated_by_commas() {
    let words: Vec<String> = separated("tap to click, two fingers,16:9").collect();
    assert_eq!(words, ["tap to click", "two fingers", "16:9"]);
}

#[test]
fn the_settings_themselves_and_other_programs_are_no_page() {
    for (desktop, command) in [
        ("GNOME", "gnome-control-center"),
        ("GNOME", "gnome-control-center --verbose"),
        ("KDE", "systemsettings %U"),
        ("GNOME", "gnome-text-editor wifi"),
        ("GNOME", "my-gnome-control-center wifi"),
        ("GNOME", "'unfinished"),
        ("GNOME", ""),
        // Of the other desktop, installed beside this one.
        ("ubuntu:GNOME", "systemsettings kcm_colors"),
        ("KDE", "gnome-control-center wifi"),
    ] {
        let command = Path::new(command);
        assert!(!opens_a_page(command, programs_of(desktop)), "{command:?}");
    }
}
