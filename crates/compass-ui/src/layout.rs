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
mod tests;
