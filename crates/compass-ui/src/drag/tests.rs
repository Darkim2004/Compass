use super::*;

#[test]
fn a_press_is_admitted_once_and_only_after_older_ones() {
    let mut presses = Presses::default();
    let first = presses.admit(5).unwrap().unwrap();
    assert!(presses.is_current(first));
    assert!(presses.admit(5).unwrap().is_none());
    assert!(presses.admit(4).unwrap().is_none());
    let second = presses.admit(6).unwrap().unwrap();
    assert!(!presses.is_current(first));
    assert!(presses.is_current(second));
}

#[test]
fn a_cancellation_that_arrives_first_stops_the_drag() {
    let mut presses = Presses::default();
    presses.cancel(5);
    assert!(presses.admit(5).unwrap().is_none());
    assert!(presses.admit(6).unwrap().is_some());
}

#[test]
fn a_late_cancellation_of_an_older_press_leaves_the_newer_drag() {
    let mut presses = Presses::default();
    presses.admit(5).unwrap();
    let newer = presses.admit(6).unwrap().unwrap();
    presses.cancel(5);
    assert!(presses.is_current(newer));
    presses.cancel(6);
    assert!(!presses.is_current(newer));
}

#[test]
fn a_hide_or_show_and_a_running_drag_stop_others() {
    let mut presses = Presses::default();
    let ticket = presses.admit(1).unwrap().unwrap();
    presses.invalidate();
    assert!(!presses.is_current(ticket));
    let ticket = presses.admit(2).unwrap().unwrap();
    presses.running = true;
    assert!(!presses.is_current(ticket));
}

#[test]
fn a_new_press_during_a_drop_is_refused_for_good_and_a_stale_one_is_quiet() {
    let mut presses = Presses::default();
    presses.admit(2).unwrap();
    presses.running = true;
    presses.cancel(3);
    assert!(presses.admit(2).unwrap().is_none());
    assert!(presses.admit(3).unwrap().is_none());
    assert_eq!(presses.admit(4).unwrap_err(), BUSY);
    presses.running = false;
    assert!(presses.admit(4).unwrap().is_none());
    assert!(presses.admit(5).unwrap().is_some());
}

#[test]
fn apps_and_settings_pages_are_not_dragged() {
    assert!(draggable("C:\\Users\\me\\notes.txt"));
    assert!(draggable("\\\\server\\share\\folder"));
    let app = if cfg!(windows) {
        "shell:AppsFolder\\Some.App!App"
    } else {
        "app:org.gnome.Nautilus.desktop"
    };
    assert!(!draggable(app));
    let setting = format!("{}SystemSettings_Display", windows_settings::PATH_PREFIX);
    assert!(!draggable(&setting));
}
