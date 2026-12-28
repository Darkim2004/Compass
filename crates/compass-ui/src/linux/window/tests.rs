use super::*;

#[test]
fn the_page_is_zoomed_by_the_dpi_of_the_text() {
    assert_eq!(zoom_at(96.0), 1.0);
    assert_eq!(zoom_at(120.0), 1.25);
    assert_eq!(zoom_at(192.0), 2.0);
    assert!((zoom_at(153.6) - 1.6).abs() < 0.001);
}

#[test]
fn an_unknown_dpi_zooms_nothing() {
    assert_eq!(zoom_at(-1.0), 1.0);
    assert_eq!(zoom_at(0.0), 1.0);
}

#[test]
fn the_window_holds_the_zoomed_page() {
    assert_eq!(size_at(1.0, 56.0), (680, 56));
    assert_eq!(size_at(1.25, 432.0), (850, 540));
    assert_eq!(size_at(1.6, 56.0), (1088, 90));
}

#[test]
fn the_window_holds_the_room_for_the_shadow_in_whole_pixels() {
    for (zoom, side, top, bottom) in [(1.0, 32, 20, 8), (1.25, 40, 40, 0), (1.6, 51, 37, 13)] {
        let page = |pixels: i32| f64::from(pixels) / zoom;
        let room = Room {
            side: page(side),
            top: page(top),
            bottom: page(bottom),
        };
        let (width, height) = size_at(zoom, 432.0);
        let size = (width + 2 * side, height + top + bottom);
        assert_eq!(window_size_at(zoom, 432.0, room), size);
        let (width, height) = size_at(zoom, 56.0);
        let part = Rectangle::new(side, top, width, height);
        assert_eq!(part_at(zoom, size.0, 56.0, room), part);
        assert_eq!(part_at(zoom, 1, 56.0, room).width(), 0);
    }
}

#[test]
fn plasma_is_known_by_its_name_among_others() {
    assert!(is_plasma("KDE"));
    assert!(is_plasma("Fedora:KDE"));
    assert!(!is_plasma("ubuntu:GNOME"));
    assert!(!is_plasma(""));
}

fn position_among(active: Option<&str>, names: &[Option<&str>]) -> Option<usize> {
    let names: Vec<_> = names.iter().map(|name| name.map(String::from)).collect();
    position_of(
        active.map(String::from).as_ref(),
        names.iter().map(Option::as_ref),
    )
}

#[test]
fn the_active_monitor_is_found_by_its_name() {
    let monitors = [Some("eDP-1"), Some("HDMI-A-1")];
    assert_eq!(position_among(Some("eDP-1"), &monitors), Some(0));
    assert_eq!(position_among(Some("HDMI-A-1"), &monitors), Some(1));
    assert_eq!(
        position_among(Some("HDMI-A-1"), &[None, Some("HDMI-A-1")]),
        Some(1)
    );
}

#[test]
fn a_monitor_that_is_not_there_or_not_told_is_not_found() {
    let monitors = [Some("eDP-1"), None];
    assert_eq!(position_among(Some("HDMI-A-1"), &monitors), None);
    assert_eq!(position_among(Some(""), &monitors), None);
    assert_eq!(position_among(None, &monitors), None);
}

type Rect = (i32, i32, u32, u32);

fn area_on(monitor: Rect, area: Rect) -> Rect {
    let rect = |(x, y, width, height)| PhysicalRect {
        position: PhysicalPosition::new(x, y),
        size: PhysicalSize::new(width, height),
    };
    let PhysicalRect { position, size } = as_wide_as(rect(monitor), rect(area));
    (position.x, position.y, size.width, size.height)
}

#[test]
fn the_area_is_as_wide_as_the_monitor_and_ends_at_the_panels() {
    let monitor = (0, 0, 2560, 1600);
    let measured_with_the_old_scale = (0, 42, 2240, 1358);
    assert_eq!(
        area_on(monitor, measured_with_the_old_scale),
        (0, 42, 2560, 1358)
    );
    let beside_a_panel = (100, 0, 2460, 1520);
    assert_eq!(area_on(monitor, beside_a_panel), (0, 0, 2560, 1520));
}

#[test]
fn the_area_stays_on_its_monitor() {
    let monitor = (1920, 200, 1280, 800);
    assert_eq!(area_on(monitor, (0, 0, 5000, 3000)), monitor);
    assert_eq!(area_on(monitor, (0, 0, 1280, 150)), monitor);
}
