//! The window's sizes and where it goes on a monitor. No window API here,
//! so the arithmetic is tested everywhere. The page (`ui/src/theme.css`)
//! uses the same numbers for the bar, the rows and the footer.

/// The window's width and its collapsed height (the bar alone), logical px.
pub const WIDTH: f64 = 680.0;
pub const BAR_HEIGHT: f64 = 56.0;
/// One result row.
pub const ROW_HEIGHT: f64 = 40.0;
/// The space above the first row and below the last.
pub const LIST_PADDING: f64 = 8.0;
pub const FOOTER_HEIGHT: f64 = 40.0;
/// The alert's body below the bar: what the page shows when the service
/// cannot be reached (issue #21).
pub const ALERT_BODY_HEIGHT: f64 = 216.0;
pub const ALERT_HEIGHT: f64 = BAR_HEIGHT + ALERT_BODY_HEIGHT;
/// Rows visible without scrolling, when the monitor has room for them.
pub const MAX_ROWS: u32 = 8;
/// Where the window's top sits, as a fraction of the work area's height.
const TOP: f64 = 0.22;
/// The space kept between the window and the work area's top and bottom
/// edges, logical px.
pub const MARGIN: f64 = 8.0;

/// The expanded window's height with `rows` visible rows: the bar, the
/// rows with their padding, the footer. Logical px.
pub fn expanded_height(rows: u32) -> f64 {
    BAR_HEIGHT + 2.0 * LIST_PADDING + f64::from(rows) * ROW_HEIGHT + FOOTER_HEIGHT
}

/// How many rows the expanded window shows on a work area `area_height`
/// logical px tall: `MAX_ROWS`, or as many as fit with the margins kept (a
/// 1080p screen at 250 % has room for 7), and never fewer than one.
pub fn fitted_rows(area_height: f64) -> u32 {
    let for_rows = area_height - 2.0 * MARGIN - expanded_height(0);
    if for_rows.is_nan() || for_rows < ROW_HEIGHT {
        return 1;
    }
    ((for_rows / ROW_HEIGHT).floor() as u32).min(MAX_ROWS)
}

/// The alert window's height on a work area `area_height` logical px tall:
/// `ALERT_HEIGHT`, or what fits with the margins kept, and never less than
/// the bar.
pub fn alert_height(area_height: f64) -> f64 {
    // `min` and `max` ignore a NaN: an unknown area keeps the full alert.
    ALERT_HEIGHT.min(area_height - 2.0 * MARGIN).max(BAR_HEIGHT)
}

/// The height the window is positioned from on a work area `area_height`
/// logical px tall: the taller of its expanded and alert heights, so that
/// the bar's top is the same in every view and none runs off the screen.
pub fn placement_height(area_height: f64) -> f64 {
    expanded_height(fitted_rows(area_height)).max(alert_height(area_height))
}

/// The window's top-left corner, in physical px, for a work area at
/// (`area_x`, `area_y`) of `area_width` by `area_height`.
///
/// Centred horizontally (aligned to the area's left edge when wider than
/// it). The top is `TOP` of the area's height, but no lower than what keeps
/// `height + margin` inside the area's bottom and never above `margin` from
/// its top. A window taller than the area minus both margins is put at the
/// top margin and overflows the bottom: showing fewer rows is the caller's
/// job (`fitted_rows`), not the placement's.
pub fn window_position(
    area_x: i32,
    area_y: i32,
    area_width: u32,
    area_height: u32,
    width: u32,
    height: u32,
    margin: u32,
) -> (i32, i32) {
    let x = if width >= area_width {
        i64::from(area_x)
    } else {
        i64::from(area_x) + i64::from(area_width - width) / 2
    };
    let preferred = (f64::from(area_height) * TOP).round() as i64;
    let lowest = i64::from(area_height) - i64::from(height) - i64::from(margin);
    // `max` last: when nothing fits, the top margin wins.
    let y = i64::from(area_y) + preferred.min(lowest).max(i64::from(margin));
    (x as i32, y as i32)
}

#[cfg(test)]
mod tests {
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
}
