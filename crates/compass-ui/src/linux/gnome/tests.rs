use super::*;

#[test]
fn gnome_is_any_of_the_desktops_names() {
    for desktop in ["GNOME", "ubuntu:GNOME", "GNOME-Classic:GNOME"] {
        assert!(is_gnome(desktop), "{desktop}");
    }
    for desktop in ["", "KDE", "X-Cinnamon", "GNOME-Flashback"] {
        assert!(!is_gnome(desktop), "{desktop}");
    }
}

#[test]
fn shortcuts_are_looked_for_where_gnome_keeps_them() {
    for schema in [
        MEDIA_KEYS,
        "org.gnome.desktop.wm.keybindings",
        "org.gnome.mutter.wayland.keybindings",
        "org.gnome.shell.keybindings",
        "org.gnome.shell.extensions.dash-to-dock",
    ] {
        assert!(holds_shortcuts(schema), "{schema}");
    }
    assert!(!holds_shortcuts("org.gnome.desktop.interface"));
    assert!(!holds_shortcuts(CUSTOM));
}

#[test]
fn a_command_runs_while_its_program_is_there() {
    assert!(can_run("sh --toggle", false));
    assert!(can_run("'/bin/sh' --toggle", false));
    assert!(!can_run("'/opt/no such/compass-ui' --toggle", true));
    assert!(!can_run("", true));
    assert!(!can_run("'unfinished", true));
    let through_the_bus = "gapplication action dev.compass.launcher toggle";
    assert!(!can_run(through_the_bus, false));
}
