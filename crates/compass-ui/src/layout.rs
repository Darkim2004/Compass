use serde::{Deserialize, Serialize};

pub const WIDTH: f64 = 680.0;
pub const BAR_HEIGHT: f64 = 56.0;
pub const ROW_HEIGHT: f64 = 40.0;
pub const LIST_PADDING: f64 = 8.0;
pub const FOOTER_HEIGHT: f64 = 40.0;
pub const ALERT_BODY_HEIGHT: f64 = 216.0;
pub const ALERT_HEIGHT: f64 = BAR_HEIGHT + ALERT_BODY_HEIGHT;
pub const MAX_ROWS: u32 = 8;
const TOP: f64 = 0.22;
pub const MARGIN: f64 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum WindowView {
    Bar,
    Results,
    Settings,
    Alert,
}

// How the page draws itself in a window that stays taller than what it shows, on Linux.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Surface {
    pub tall: bool,
    pub side: f64,
    pub top: f64,
    pub height: f64,
    pub animate: bool,
    pub serial: u32,
}

pub fn expanded_height(rows: u32) -> f64 {
    BAR_HEIGHT + 2.0 * LIST_PADDING + f64::from(rows) * ROW_HEIGHT + FOOTER_HEIGHT
}

pub fn fitted_rows(area_height: f64) -> u32 {
    let for_rows = area_height - 2.0 * MARGIN - expanded_height(0);
    if for_rows.is_nan() || for_rows < ROW_HEIGHT {
        return 1;
    }
    ((for_rows / ROW_HEIGHT).floor() as u32).min(MAX_ROWS)
}

pub fn alert_height(area_height: f64) -> f64 {
    // `min` and `max` ignore a NaN: an unknown area keeps the full alert.
    ALERT_HEIGHT.min(area_height - 2.0 * MARGIN).max(BAR_HEIGHT)
}

pub fn placement_height(area_height: f64) -> f64 {
    expanded_height(fitted_rows(area_height)).max(alert_height(area_height))
}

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
