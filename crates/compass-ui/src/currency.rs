use crate::calc::{self, Separators};
use crate::units;
use chrono::NaiveDate;
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use std::collections::BTreeMap;

pub const EURO: &str = "EUR";
const MIN_CURRENCIES: usize = 10;
const ZERO_DECIMALS: [&str; 3] = ["JPY", "KRW", "ISK"];
const SYMBOLS: [(char, &str); 4] = [('€', "EUR"), ('$', "USD"), ('£', "GBP"), ('¥', "JPY")];

#[derive(Clone, Debug, PartialEq)]
pub struct Rates {
    date: NaiveDate,
    per_euro: BTreeMap<String, f64>,
}

impl Rates {
    pub fn new(date: NaiveDate, per_euro: BTreeMap<String, f64>) -> Result<Rates, String> {
        if per_euro.len() < MIN_CURRENCIES {
            return Err(format!(
                "only {} currencies, at least {MIN_CURRENCIES} expected",
                per_euro.len()
            ));
        }
        for (code, rate) in &per_euro {
            if !is_code(code) || code == EURO {
                return Err(format!("{code:?} is not a currency code"));
            }
            if !rate.is_finite() || *rate <= 0.0 {
                return Err(format!("{code} has the rate {rate}"));
            }
        }
        Ok(Rates { date, per_euro })
    }

    pub fn date(&self) -> NaiveDate {
        self.date
    }

    pub fn per_euro(&self) -> &BTreeMap<String, f64> {
        &self.per_euro
    }

    fn find(&self, name: &str) -> Option<(&str, f64)> {
        let mut chars = name.chars();
        let name = match (chars.next(), chars.next()) {
            (Some(first), None) => symbol(first)?,
            _ => name,
        };
        if name.eq_ignore_ascii_case(EURO) {
            return Some((EURO, 1.0));
        }
        self.per_euro
            .iter()
            .find(|(code, _)| code.eq_ignore_ascii_case(name))
            .map(|(code, rate)| (code.as_str(), *rate))
    }
}

fn is_code(code: &str) -> bool {
    code.len() == 3 && code.bytes().all(|byte| byte.is_ascii_uppercase())
}

fn symbol(mark: char) -> Option<&'static str> {
    SYMBOLS
        .iter()
        .find(|(known, _)| *known == mark)
        .map(|(_, code)| *code)
}

pub fn parse_ecb(xml: &str) -> Result<Rates, String> {
    let mut reader = Reader::from_str(xml);
    let mut feed = Feed::default();
    let mut depth = 0usize;
    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) => {
                depth += 1;
                feed.visit(&element, depth, true)?;
            }
            Ok(Event::Empty(element)) => feed.visit(&element, depth + 1, false)?,
            Ok(Event::End(_)) => {
                if feed.open == Some(depth) {
                    feed.open = None;
                    feed.closed = true;
                }
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(error) => {
                return Err(format!(
                    "invalid rates at byte {}: {error}",
                    reader.buffer_position()
                ))
            }
        }
    }
    if depth != 0 || !feed.closed {
        return Err("the rates end before their document does".into());
    }
    let date = feed.date.ok_or("the rates have no date")?;
    Rates::new(date, feed.per_euro)
}

#[derive(Default)]
struct Feed {
    date: Option<NaiveDate>,
    open: Option<usize>,
    closed: bool,
    per_euro: BTreeMap<String, f64>,
}

impl Feed {
    fn visit(&mut self, element: &BytesStart<'_>, depth: usize, opens: bool) -> Result<(), String> {
        if element.local_name().as_ref() != "Cube" {
            return Ok(());
        }
        if let Some(time) = attribute(element, "time")? {
            if self.date.is_some() {
                return Err("the rates hold more than one day".into());
            }
            let date = NaiveDate::parse_from_str(&time, "%Y-%m-%d")
                .map_err(|error| format!("the rates' date {time:?} is invalid: {error}"))?;
            self.date = Some(date);
            if opens {
                self.open = Some(depth);
            } else {
                self.closed = true;
            }
            return Ok(());
        }
        let (Some(code), Some(rate)) =
            (attribute(element, "currency")?, attribute(element, "rate")?)
        else {
            return Ok(());
        };
        if self.open.is_none() {
            return Err(format!("the rate of {code} is outside the day's rates"));
        }
        let rate: f64 = rate
            .trim()
            .parse()
            .map_err(|_| format!("the rate of {code} is {rate:?}"))?;
        if self.per_euro.insert(code.clone(), rate).is_some() {
            return Err(format!("{code} is listed twice"));
        }
        Ok(())
    }
}

fn attribute(element: &BytesStart<'_>, name: &str) -> Result<Option<String>, String> {
    for attribute in element.attributes() {
        let attribute = attribute.map_err(|error| format!("invalid rates attribute: {error}"))?;
        if attribute.key.local_name().as_ref() == name {
            let value = attribute
                .normalized_value(XmlVersion::Implicit1_0)
                .map_err(|error| format!("invalid rates attribute {name}: {error}"))?;
            return Ok(Some(value.into_owned()));
        }
    }
    Ok(None)
}

pub fn accept(held: Option<&Rates>, candidate: Rates) -> Result<Rates, String> {
    match held {
        Some(held) if candidate.date < held.date => Err(format!(
            "the rates of {} are older than those held, of {}",
            candidate.date, held.date
        )),
        _ => Ok(candidate),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Converted {
    pub value: f64,
    pub separators: Separators,
    pub code: String,
}

impl Converted {
    pub fn decimals(&self) -> usize {
        if ZERO_DECIMALS.contains(&self.code.as_str()) {
            0
        } else {
            2
        }
    }
}

pub fn convert(text: &str, rates: &Rates) -> Option<Converted> {
    let (quantity, target) = units::split(text)?;
    let (amount, separators, source) = parse_amount(quantity)?;
    let (source, from) = rates.find(source)?;
    let (code, to) = rates.find(target)?;
    let value = if source == code {
        amount
    } else {
        amount / from * to
    };
    value.is_finite().then(|| Converted {
        value,
        separators,
        code: code.to_owned(),
    })
}

fn parse_amount(text: &str) -> Option<(f64, Separators, &str)> {
    let (negative, unsigned) = match text.chars().next()? {
        '-' => (true, &text[1..]),
        '+' => (false, &text[1..]),
        _ => (false, text),
    };
    let first = unsigned.chars().next()?;
    let (prefix, number) = match symbol(first) {
        Some(_) => (
            Some(&unsigned[..first.len_utf8()]),
            unsigned[first.len_utf8()..].trim_start(),
        ),
        None => (None, unsigned),
    };
    let (value, separators, rest) = calc::number(number)?;
    let suffix = rest.trim();
    let currency = match (prefix, suffix.is_empty()) {
        (Some(prefix), true) => prefix,
        (None, false) => suffix,
        _ => return None,
    };
    Some((if negative { -value } else { value }, separators, currency))
}

#[cfg(test)]
mod tests;
