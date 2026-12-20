use crate::calc::{self, Separators};
use crate::currency::{self, Rates};
use crate::units;
use chrono::{Datelike, NaiveDate};
use serde::Serialize;

const DIGITS: i32 = 12;
const LIMIT: f64 = 1e15;
const LIMIT_DIGITS: usize = 15;
const MONEY_DECIMALS: i64 = 14;
const STALE_DAYS: i64 = 7;

#[derive(Clone, Copy, Debug)]
pub struct Exchange<'a> {
    pub rates: &'a Rates,
    pub today: NaiveDate,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Answer {
    pub value: String,
    pub ghost: String,
    #[serde(skip)]
    #[cfg_attr(test, ts(skip))]
    pub alone: bool,
}

pub fn answer(text: &str, region: char, exchange: Option<Exchange<'_>>) -> Option<Answer> {
    let trimmed = text.trim();
    let (body, alone) = match trimmed.strip_suffix('=') {
        Some(body) => (body.trim_end(), true),
        None => (trimmed, false),
    };
    let (value, note) = solve(body, region, exchange)?;
    let space = if text.ends_with(char::is_whitespace) {
        ""
    } else {
        " "
    };
    let mut ghost = if alone {
        format!("{space}{value}")
    } else {
        format!("{space}= {value}")
    };
    ghost.push_str(&note);
    Some(Answer {
        value,
        ghost,
        alone,
    })
}

fn solve(body: &str, region: char, exchange: Option<Exchange<'_>>) -> Option<(String, String)> {
    if let Some(evaluated) = calc::evaluate(body) {
        let number = format(evaluated.value, separator(evaluated.separators, region))?;
        return Some((number, String::new()));
    }
    if let Some(converted) = units::convert(body) {
        let number = format(converted.value, separator(converted.separators, region))?;
        return Some((format!("{number} {}", converted.unit), String::new()));
    }
    let exchange = exchange?;
    let converted = currency::convert(body, exchange.rates)?;
    let number = money(
        converted.value,
        converted.decimals(),
        separator(converted.separators, region),
    )?;
    let note = stale_note(exchange.rates.date(), exchange.today);
    Some((format!("{number} {}", converted.code), note))
}

fn stale_note(date: NaiveDate, today: NaiveDate) -> String {
    if (today - date).num_days() <= STALE_DAYS {
        return String::new();
    }
    let shown = if date.year() == today.year() {
        date.format("%-d %b")
    } else {
        date.format("%-d %b %Y")
    };
    format!(" (rates of {shown})")
}

fn money(value: f64, minor: usize, separator: char) -> Option<String> {
    let value = if value == 0.0 { 0.0 } else { value };
    let magnitude = value.abs();
    if magnitude != 0.0 && magnitude < calc::DISPLAY_FLOOR {
        return None;
    }
    let decimals = if magnitude != 0.0 && magnitude < 1.0 {
        let significant = 2 - magnitude.log10().floor() as i64;
        minor.max(significant.clamp(0, MONEY_DECIMALS) as usize)
    } else {
        minor
    };
    let mut fixed = format!("{value:.decimals$}");
    if decimals > minor && unsigned(&fixed)? >= 1.0 {
        fixed = format!("{value:.minor$}");
    }
    if unsigned(&fixed)? >= LIMIT {
        return None;
    }
    Some(fixed.replace('.', &separator.to_string()))
}

fn unsigned(fixed: &str) -> Option<f64> {
    fixed.trim_start_matches('-').parse().ok()
}

fn separator(used: Separators, region: char) -> char {
    match (used.dot, used.comma) {
        (true, false) => '.',
        (false, true) => ',',
        _ => region,
    }
}

fn format(value: f64, separator: char) -> Option<String> {
    let magnitude = value.abs();
    if magnitude >= LIMIT || (magnitude != 0.0 && magnitude < calc::DISPLAY_FLOOR) {
        return None;
    }
    let scientific = format!("{:.*e}", (DIGITS - 1) as usize, value);
    let (_, exponent) = scientific.split_once('e')?;
    let exponent: i32 = exponent.parse().ok()?;
    let fixed = if exponent >= DIGITS - 1 {
        let whole = format!("{value:.0}");
        if whole.trim_start_matches('-').len() > LIMIT_DIGITS {
            return None;
        }
        whole
    } else {
        let rounded: f64 = scientific.parse().ok()?;
        let decimals = (DIGITS - 1 - exponent) as usize;
        let fixed = format!("{rounded:.decimals$}");
        fixed.trim_end_matches('0').trim_end_matches('.').to_owned()
    };
    let fixed = if fixed == "-0" { "0".to_owned() } else { fixed };
    Some(fixed.replace('.', &separator.to_string()))
}

#[cfg(windows)]
pub fn region_decimal() -> char {
    use windows::core::PCWSTR;
    use windows::Win32::Globalization::{GetLocaleInfoEx, LOCALE_SDECIMAL};
    let mut buffer = [0u16; 8];
    // SAFETY: a null locale name is the user's default locale; the buffer is
    // valid for its whole length, which the binding passes as its size.
    let written = unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_SDECIMAL, Some(&mut buffer)) };
    if written == 2 && buffer[0] == u16::from(b',') {
        ','
    } else {
        '.'
    }
}

#[cfg(not(windows))]
pub fn region_decimal() -> char {
    '.'
}

#[cfg(test)]
mod tests;
