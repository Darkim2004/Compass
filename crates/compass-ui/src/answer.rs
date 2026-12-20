use crate::calc::{self, Separators};
use crate::units;
use serde::Serialize;

const DIGITS: i32 = 12;
const LIMIT: f64 = 1e15;
const LIMIT_DIGITS: usize = 15;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Answer {
    pub value: String,
    pub ghost: String,
    #[serde(skip)]
    #[cfg_attr(test, ts(skip))]
    pub alone: bool,
}

pub fn answer(text: &str, region: char) -> Option<Answer> {
    let trimmed = text.trim();
    let (body, alone) = match trimmed.strip_suffix('=') {
        Some(body) => (body.trim_end(), true),
        None => (trimmed, false),
    };
    let (value, separators, unit) = match calc::evaluate(body) {
        Some(evaluated) => (evaluated.value, evaluated.separators, None),
        None => {
            let converted = units::convert(body)?;
            (converted.value, converted.separators, Some(converted.unit))
        }
    };
    let number = format(value, separator(separators, region))?;
    let value = match unit {
        Some(unit) => format!("{number} {unit}"),
        None => number,
    };
    let space = if text.ends_with(char::is_whitespace) {
        ""
    } else {
        " "
    };
    let ghost = if alone {
        format!("{space}{value}")
    } else {
        format!("{space}= {value}")
    };
    Some(Answer {
        value,
        ghost,
        alone,
    })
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
