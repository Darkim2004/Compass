use super::*;

const ROOM: Room = Room {
    side: 32.0,
    top: 30.0,
    bottom: 8.0,
};

fn shown(height: f64) -> Cut {
    let mut cut = Cut::new();
    cut.reserve(432.0, ROOM);
    let surface = cut.change(true, height, false);
    assert!(cut.painted(surface.serial, 1, height));
    cut
}

#[test]
fn nothing_is_blurred_before_the_page_has_drawn_and_the_bar_takes_clicks() {
    let mut cut = Cut::new();
    cut.reserve(432.0, ROOM);
    cut.change(true, 56.0, false);
    assert_eq!(cut.blur_height(), Some(0.0));
    assert_eq!(cut.input_height(), Some(BAR_HEIGHT));
    assert_eq!(cut.window_height(), 432.0);
}

#[test]
fn a_growth_waits_for_the_page() {
    let mut cut = shown(56.0);
    let surface = cut.change(true, 432.0, true);
    assert_eq!(cut.blur_height(), Some(56.0));
    assert!(cut.painted(surface.serial, 1, 200.0));
    assert_eq!(cut.blur_height(), Some(200.0));
    assert_eq!(cut.input_height(), Some(200.0));
}

#[test]
fn a_shrink_is_applied_at_once() {
    let mut cut = shown(432.0);
    cut.change(true, 56.0, true);
    assert_eq!(cut.blur_height(), Some(56.0));
    assert_eq!(cut.input_height(), Some(56.0));
}

#[test]
fn a_reversal_keeps_what_both_showings_have() {
    let mut cut = shown(432.0);
    cut.change(true, 56.0, true);
    cut.change(true, 432.0, true);
    assert_eq!(cut.blur_height(), Some(56.0));
}

#[test]
fn a_late_report_is_dropped() {
    let mut cut = shown(56.0);
    let old = cut.change(true, 432.0, true);
    let new = cut.change(true, 300.0, true);
    assert!(!cut.painted(old.serial, 9, 400.0));
    assert!(cut.painted(new.serial, 2, 200.0));
    assert!(!cut.painted(new.serial, 1, 100.0));
    assert_eq!(cut.blur_height(), Some(200.0));
}

#[test]
fn a_report_is_held_to_the_height_asked_for() {
    let mut cut = shown(56.0);
    let surface = cut.change(true, 432.0, true);
    assert!(!cut.painted(surface.serial, 1, f64::NAN));
    assert!(cut.painted(surface.serial, 1, 9000.0));
    assert_eq!(cut.blur_height(), Some(432.0));
}

#[test]
fn a_window_of_the_page_size_has_no_cut_and_takes_no_report() {
    let mut cut = shown(432.0);
    let surface = cut.change(false, 432.0, false);
    assert_eq!(cut.blur_height(), None);
    assert_eq!(cut.input_height(), None);
    assert_eq!(cut.window_height(), 432.0);
    assert!(!cut.painted(surface.serial, 1, 56.0));
}

#[test]
fn what_the_window_showed_stays_drawn_when_it_is_cut_again() {
    let mut cut = shown(432.0);
    cut.change(false, 432.0, false);
    cut.change(true, 432.0, false);
    assert_eq!(cut.blur_height(), Some(432.0));
}

#[test]
fn the_shadow_has_room_only_in_a_window_that_is_cut() {
    let mut cut = Cut::new();
    cut.reserve(432.0, ROOM);
    assert_eq!(cut.room(), Room::NONE);
    let surface = cut.change(true, 56.0, false);
    assert_eq!(cut.room(), ROOM);
    assert_eq!((surface.side, surface.top), (32.0, 30.0));
    let surface = cut.change(false, 56.0, false);
    assert_eq!(cut.room(), Room::NONE);
    assert_eq!((surface.side, surface.top), (0.0, 0.0));
}

fn room(bar: [i32; 4], area: [i32; 4], zoom: f64) -> [f64; 3] {
    let rectangle = |[x, y, width, height]: [i32; 4]| Rectangle::new(x, y, width, height);
    let Room { side, top, bottom } = Room::around(&rectangle(bar), &rectangle(area), zoom);
    [side, top, bottom]
}

#[test]
fn the_shadow_has_all_its_room_on_an_ordinary_screen() {
    let bar = [620, 229, 680, 432];
    assert_eq!(room(bar, [0, 0, 1920, 1040], 1.0), [32.0; 3]);
    let beside = [2540, 229, 680, 432];
    assert_eq!(room(beside, [1920, 0, 1920, 1040], 1.0), [32.0; 3]);
    let zoomed = [416, 229, 1088, 692];
    assert_eq!(room(zoomed, [0, 0, 1920, 1040], 1.6), [51.0 / 1.6; 3]);
}

#[test]
fn the_shadow_ends_where_the_work_area_does() {
    let bar = [180, 60, 680, 432];
    assert_eq!(room(bar, [0, 40, 1040, 460], 1.0), [32.0, 20.0, 8.0]);
    assert_eq!(room(bar, [170, 40, 1040, 460], 1.0), [10.0, 20.0, 8.0]);
    assert_eq!(room(bar, [0, 40, 865, 460], 1.0), [5.0, 20.0, 8.0]);
}

#[test]
fn a_bar_that_does_not_fit_has_no_shadow_there() {
    let bar = [0, 8, 680, 432];
    assert_eq!(room(bar, [0, 0, 640, 300], 1.0), [0.0, 8.0, 0.0]);
}
