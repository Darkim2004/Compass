use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Local, LocalResult, NaiveDate, TimeZone};

use crate::model::attribute;

#[derive(Clone, Copy)]
enum CompareOp {
    Lt,
    Le,
    Eq,
    Ne,
    Ge,
    Gt,
}

#[derive(Clone, Copy)]
pub(crate) struct NumericFilter {
    op: CompareOp,
    value: f64,
}

impl NumericFilter {
    pub(crate) fn matches(self, actual: f64) -> bool {
        match self.op {
            CompareOp::Lt => actual < self.value,
            CompareOp::Le => actual <= self.value,
            CompareOp::Eq => actual == self.value,
            CompareOp::Ne => actual != self.value,
            CompareOp::Ge => actual >= self.value,
            CompareOp::Gt => actual > self.value,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct DateFilter {
    op: CompareOp,
    value: f64,
    day_end: Option<f64>,
}

impl DateFilter {
    pub(crate) fn matches(self, timestamp: i64) -> bool {
        let actual = timestamp as f64;
        if let Some(end) = self.day_end {
            return match self.op {
                CompareOp::Lt => actual < self.value,
                CompareOp::Le => actual < end,
                CompareOp::Eq => actual >= self.value && actual < end,
                CompareOp::Ne => actual < self.value || actual >= end,
                CompareOp::Ge => actual >= self.value,
                CompareOp::Gt => actual >= end,
            };
        }
        NumericFilter {
            op: self.op,
            value: self.value,
        }
        .matches(actual)
    }
}

fn parse_operator(value: &str) -> (CompareOp, &str) {
    for (prefix, op) in [
        (">=", CompareOp::Ge),
        ("<=", CompareOp::Le),
        ("!=", CompareOp::Ne),
        (">", CompareOp::Gt),
        ("<", CompareOp::Lt),
        ("=", CompareOp::Eq),
    ] {
        if let Some(rest) = value.strip_prefix(prefix) {
            return (op, rest.trim());
        }
    }
    (CompareOp::Eq, value.trim())
}

pub(crate) fn parse_size_filter(value: &str) -> Result<NumericFilter> {
    let (op, body) = parse_operator(value);
    let split = body
        .find(|character: char| !(character.is_ascii_digit() || character == '.'))
        .unwrap_or(body.len());
    let (number, suffix) = body.split_at(split);
    if number.is_empty() {
        bail!("size filter '{value}' has no numeric value");
    }
    let amount: f64 = number
        .parse()
        .with_context(|| format!("invalid size value '{number}'"))?;
    if !amount.is_finite() || amount < 0.0 {
        bail!("size filter must be a finite non-negative number");
    }
    let multiplier = match suffix.trim().to_ascii_lowercase().as_str() {
        "" | "b" | "byte" | "bytes" => 1.0,
        "k" | "kb" => 1_000.0,
        "m" | "mb" => 1_000_000.0,
        "g" | "gb" => 1_000_000_000.0,
        "t" | "tb" => 1_000_000_000_000.0,
        "ki" | "kib" => 1_024.0,
        "mi" | "mib" => 1_048_576.0,
        "gi" | "gib" => 1_073_741_824.0,
        "ti" | "tib" => 1_099_511_627_776.0,
        _ => {
            bail!("unknown size unit '{suffix}'; expected B, KB, MB, GB, TB or KiB, MiB, GiB, TiB")
        }
    };
    Ok(NumericFilter {
        op,
        value: amount * multiplier,
    })
}

pub(crate) fn parse_date_filter(value: &str) -> Result<DateFilter> {
    let (op, body) = parse_operator(value);
    if let Ok(date) = NaiveDate::parse_from_str(body, "%Y-%m-%d") {
        let start = local_midnight(date, body)?.timestamp() as f64;
        let next_date = date
            .succ_opt()
            .ok_or_else(|| anyhow!("date '{body}' is out of range"))?;
        let end = local_midnight(next_date, body)?.timestamp() as f64;
        Ok(DateFilter {
            op,
            value: start,
            day_end: Some(end),
        })
    } else {
        let date_time: DateTime<chrono::FixedOffset> = DateTime::parse_from_rfc3339(body)
            .with_context(|| format!("invalid date filter '{value}'; use YYYY-MM-DD or RFC3339"))?;
        Ok(DateFilter {
            op,
            value: date_time.timestamp() as f64,
            day_end: None,
        })
    }
}

pub(crate) fn local_midnight(date: NaiveDate, requested_date: &str) -> Result<DateTime<Local>> {
    let midnight = date
        .and_hms_opt(0, 0, 0)
        .ok_or_else(|| anyhow!("invalid local midnight for date '{requested_date}'"))?;
    match Local.from_local_datetime(&midnight) {
        LocalResult::Single(value) => Ok(value),
        LocalResult::Ambiguous(first, _) => Ok(first),
        LocalResult::None => bail!("date '{requested_date}' has no local midnight"),
    }
}

#[derive(Clone, Copy)]
pub(crate) struct AttributeFilter {
    mask: u32,
    set: bool,
    dotted_hidden: bool,
    directory: bool,
}

impl AttributeFilter {
    pub(crate) fn matches(self, attributes: u32, is_dir: bool, name: &str) -> bool {
        let present = (attributes & self.mask) != 0
            || (self.directory && is_dir)
            || (self.dotted_hidden
                && name
                    .rsplit(['/', '\\'])
                    .next()
                    .unwrap_or(name)
                    .starts_with('.'));
        present == self.set
    }
}

pub(crate) fn parse_attribute_filter(value: &str) -> Result<AttributeFilter> {
    let value = value.trim();
    let (set, name) = if let Some(name) = value.strip_prefix('!') {
        (false, name.trim())
    } else if let Some(name) = value.strip_prefix('-') {
        (false, name.trim())
    } else {
        (true, value)
    };
    let (mask, dotted_hidden, directory) = match name.to_ascii_lowercase().as_str() {
        "hidden" | "h" => (attribute::HIDDEN, true, false),
        "system" | "s" => (attribute::SYSTEM, false, false),
        "readonly" | "read-only" | "ro" => (attribute::READONLY, false, false),
        "archive" | "a" => (attribute::ARCHIVE, false, false),
        "reparse" | "reparse-point" | "symlink" => (attribute::REPARSE_POINT, false, false),
        "directory" | "dir" => (attribute::DIRECTORY, false, true),
        other => bail!(
            "unknown attribute '{other}'; expected hidden, system, readonly, archive, reparse or directory, with ! to exclude"
        ),
    };
    Ok(AttributeFilter {
        mask,
        set,
        dotted_hidden,
        directory,
    })
}

#[cfg(test)]
mod tests;
