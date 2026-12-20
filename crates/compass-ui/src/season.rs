use chrono::{Datelike, NaiveDate};
use serde::Serialize;

pub const TODAY_VARIABLE: &str = "COMPASS_UI_TODAY";

const CHRISTMAS_DAYS: std::ops::RangeInclusive<u32> = 22..=28;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
pub enum Season {
    Christmas,
}

pub fn season(today: NaiveDate) -> Option<Season> {
    (today.month() == 12 && CHRISTMAS_DAYS.contains(&today.day())).then_some(Season::Christmas)
}

pub fn fixed_today(value: Option<&str>) -> Result<Option<NaiveDate>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    NaiveDate::parse_from_str(value.trim(), "%Y-%m-%d")
        .map(Some)
        .map_err(|_| format!("{TODAY_VARIABLE} is not a YYYY-MM-DD date: {value:?}; ignored"))
}

#[cfg(test)]
mod tests;
