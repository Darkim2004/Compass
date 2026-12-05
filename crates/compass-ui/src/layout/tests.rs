use super::*;

#[test]
fn a_small_window_sits_centred_at_the_preferred_top() {
    // 1080p at 100 %: a 680x56 bar in a 1920x1040 work area.
    assert_eq!(window_position(0, 0, 1920, 1040, 680, 56, 8), (620, 229));
}

#[test]
fn a_tall_window_is_raised_to_stay_inside_the_area() {
    // 1080p at 200 %: a 960x516 logical work area is 1920x1032 physical,
    // and a 680x460 window is 1360x920 with a 16 px margin.
    let (x, y) = window_position(0, 0, 1920, 1032, 1360, 920, 16);
    assert_eq!(x, 280);
    assert_eq!(y, 96);
    assert!(y + 920 + 16 <= 1032);
}

#[test]
fn a_window_taller_than_the_area_sits_at_the_top_margin() {
    assert_eq!(window_position(0, 40, 1920, 1000, 680, 1200, 8), (620, 48));
}

#[test]
fn the_area_origin_is_added_whatever_its_sign() {
    // A second monitor to the right, and one to the left and above.
    assert_eq!(
        window_position(1920, 0, 1920, 1040, 680, 56, 8),
        (1920 + 620, 229)
    );
    assert_eq!(
        window_position(-1920, -200, 1920, 1040, 680, 56, 8),
        (-1920 + 620, -200 + 229)
    );
}

#[test]
fn a_window_wider_than_the_area_aligns_to_its_left_edge() {
    assert_eq!(window_position(-800, 0, 640, 480, 680, 56, 8), (-800, 106));
    assert_eq!(window_position(0, 0, 680, 480, 680, 56, 8), (0, 106));
}

#[test]
fn the_expanded_window_is_bar_rows_and_footer() {
    assert_eq!(expanded_height(8), 432.0);
    assert_eq!(expanded_height(1), 152.0);
}

#[test]
fn rows_are_dropped_until_the_window_fits_the_work_area() {
    // 1080p at 100 % and at 200 % (1040 and 516 logical px).
    assert_eq!(fitted_rows(1040.0), 8);
    assert_eq!(fitted_rows(516.0), 8);
    // 1080p at 250 %: 1032 / 2.5 = 412.8 logical px.
    assert_eq!(fitted_rows(412.8), 7);
    // And at 300 %: 344 logical px.
    assert_eq!(fitted_rows(344.0), 5);
    // Exactly enough for 8, and one pixel short of it.
    assert_eq!(fitted_rows(432.0 + 16.0), 8);
    assert_eq!(fitted_rows(432.0 + 15.0), 7);
    // Never none, even where not even one fits.
    assert_eq!(fitted_rows(160.0), 1);
    assert_eq!(fitted_rows(0.0), 1);
    assert_eq!(fitted_rows(f64::NAN), 1);
}

/// With the fitted row count, the expanded window and both margins are
/// inside the work area at every scale Windows offers, and the bar is
/// at the same place collapsed and expanded: both are positioned from
/// the expanded height.
#[test]
fn the_fitted_window_stays_inside_the_work_area_at_every_scale() {
    for (area_height, scale) in [
        (1040u32, 1.0),
        (1032, 1.25),
        (1032, 1.5),
        (1032, 1.75),
        (1032, 2.0),
        (1032, 2.5),
        (1032, 3.0),
        (720, 1.0),
        (2112, 1.5),
    ] {
        let physical = |logical: f64| (logical * scale).round() as u32;
        let rows = fitted_rows(f64::from(area_height) / scale);
        let height = physical(expanded_height(rows));
        let margin = physical(MARGIN);
        let (_, y) = window_position(0, 0, 1920, area_height, physical(WIDTH), height, margin);
        assert!(
            y >= margin as i32 && y as u32 + height + margin <= area_height,
            "{area_height} px at {scale}: {rows} rows, top {y}, height {height}"
        );
    }
}

#[test]
fn the_alert_is_the_bar_and_its_body_and_shrinks_to_the_area() {
    assert_eq!(ALERT_HEIGHT, 272.0);
    assert_eq!(alert_height(1040.0), 272.0);
    // Exactly enough, and one pixel short of it.
    assert_eq!(alert_height(272.0 + 16.0), 272.0);
    assert_eq!(alert_height(272.0 + 15.0), 271.0);
    // Never below the bar.
    assert_eq!(alert_height(60.0), BAR_HEIGHT);
    assert_eq!(alert_height(0.0), BAR_HEIGHT);
    assert_eq!(alert_height(f64::NAN), ALERT_HEIGHT);
}

/// The bar is at the same top in the bar, results and alert views, and
/// every view is inside the work area with both margins at every scale.
#[test]
fn the_alert_stays_inside_the_work_area_and_the_bar_does_not_move() {
    for (area_height, scale) in [
        (1040u32, 1.0),
        (1032, 1.25),
        (1032, 1.5),
        (1032, 1.75),
        (1032, 2.0),
        (1032, 2.5),
        (1032, 3.0),
        (720, 1.0),
        (2112, 1.5),
    ] {
        let physical = |logical: f64| (logical * scale).round() as u32;
        let area = f64::from(area_height) / scale;
        let margin = physical(MARGIN);
        let (_, top) = window_position(
            0,
            0,
            1920,
            area_height,
            physical(WIDTH),
            physical(placement_height(area)),
            margin,
        );
        let views = [
            BAR_HEIGHT,
            expanded_height(fitted_rows(area)),
            alert_height(area),
        ];
        for height in views.map(physical) {
            // The window is placed from the tallest view, so a view's
            // own position is that one's.
            assert!(
                top >= margin as i32 && top as u32 + height + margin <= area_height,
                "{area_height} px at {scale}: top {top}, height {height}"
            );
        }
        assert!(alert_height(area) >= BAR_HEIGHT);
        // Placing from the tallest view never moves the bar below what
        // the expanded view alone gives, except to make room for the
        // alert.
        let (_, expanded_top) = window_position(
            0,
            0,
            1920,
            area_height,
            physical(WIDTH),
            physical(expanded_height(fitted_rows(area))),
            margin,
        );
        assert!(top <= expanded_top);
    }
}
