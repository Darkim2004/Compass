use crate::calc::{self, Separators};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Converted {
    pub value: f64,
    pub separators: Separators,
    pub unit: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dimension {
    Length,
    Mass,
    Temperature,
    Volume,
    Area,
    Speed,
    Time,
    Data,
}

struct Unit {
    names: &'static [&'static str],
    dimension: Dimension,
    factor: f64,
    offset: f64,
}

const fn unit(names: &'static [&'static str], dimension: Dimension, factor: f64) -> Unit {
    Unit {
        names,
        dimension,
        factor,
        offset: 0.0,
    }
}

const fn shifted(names: &'static [&'static str], factor: f64, offset: f64) -> Unit {
    Unit {
        names,
        dimension: Dimension::Temperature,
        factor,
        offset,
    }
}

const FAHRENHEIT_FACTOR: f64 = 5.0 / 9.0;

static UNITS: &[Unit] = &[
    unit(&["mm"], Dimension::Length, 0.001),
    unit(&["cm"], Dimension::Length, 0.01),
    unit(&["m"], Dimension::Length, 1.0),
    unit(&["km"], Dimension::Length, 1000.0),
    unit(&["in", "inch", "inches"], Dimension::Length, 0.0254),
    unit(&["ft", "foot", "feet"], Dimension::Length, 0.3048),
    unit(&["yd"], Dimension::Length, 0.9144),
    unit(&["mi", "mile", "miles"], Dimension::Length, 1609.344),
    unit(&["nmi"], Dimension::Length, 1852.0),
    unit(&["mg"], Dimension::Mass, 1e-6),
    unit(&["g"], Dimension::Mass, 0.001),
    unit(&["kg"], Dimension::Mass, 1.0),
    unit(&["t"], Dimension::Mass, 1000.0),
    unit(&["oz"], Dimension::Mass, 0.028349523125),
    unit(&["lb", "lbs"], Dimension::Mass, 0.45359237),
    unit(&["st"], Dimension::Mass, 6.35029318),
    shifted(&["°C", "c", "celsius"], 1.0, 273.15),
    shifted(
        &["°F", "f", "fahrenheit"],
        FAHRENHEIT_FACTOR,
        459.67 * FAHRENHEIT_FACTOR,
    ),
    shifted(&["K", "kelvin"], 1.0, 0.0),
    unit(&["ml"], Dimension::Volume, 0.001),
    unit(&["cl"], Dimension::Volume, 0.01),
    unit(&["dl"], Dimension::Volume, 0.1),
    unit(&["L", "litre", "liter"], Dimension::Volume, 1.0),
    unit(&["m3", "m³"], Dimension::Volume, 1000.0),
    unit(&["floz"], Dimension::Volume, 0.0295735295625),
    unit(&["pt"], Dimension::Volume, 0.473176473),
    unit(&["qt"], Dimension::Volume, 0.946352946),
    unit(&["gal"], Dimension::Volume, 3.785411784),
    unit(&["mm2", "mm²"], Dimension::Area, 1e-6),
    unit(&["cm2", "cm²"], Dimension::Area, 1e-4),
    unit(&["m2", "m²"], Dimension::Area, 1.0),
    unit(&["km2", "km²"], Dimension::Area, 1e6),
    unit(&["ha"], Dimension::Area, 1e4),
    unit(&["ac", "acre", "acres"], Dimension::Area, 4046.8564224),
    unit(&["ft2", "ft²"], Dimension::Area, 0.09290304),
    unit(&["in2", "in²"], Dimension::Area, 0.00064516),
    unit(&["mi2", "mi²"], Dimension::Area, 2589988.110336),
    unit(&["m/s"], Dimension::Speed, 1.0),
    unit(&["km/h", "kmh", "kph"], Dimension::Speed, 1.0 / 3.6),
    unit(&["mph"], Dimension::Speed, 0.44704),
    unit(&["kn", "knot", "knots"], Dimension::Speed, 1852.0 / 3600.0),
    unit(&["ft/s"], Dimension::Speed, 0.3048),
    unit(&["ms"], Dimension::Time, 0.001),
    unit(&["s"], Dimension::Time, 1.0),
    unit(&["min"], Dimension::Time, 60.0),
    unit(&["h"], Dimension::Time, 3600.0),
    unit(&["d"], Dimension::Time, 86400.0),
    unit(&["wk"], Dimension::Time, 604800.0),
    unit(&["B", "byte", "bytes"], Dimension::Data, 1.0),
    unit(&["KB"], Dimension::Data, 1e3),
    unit(&["MB"], Dimension::Data, 1e6),
    unit(&["GB"], Dimension::Data, 1e9),
    unit(&["TB"], Dimension::Data, 1e12),
    unit(&["PB"], Dimension::Data, 1e15),
    unit(&["KiB"], Dimension::Data, 1024.0),
    unit(&["MiB"], Dimension::Data, 1_048_576.0),
    unit(&["GiB"], Dimension::Data, 1_073_741_824.0),
    unit(&["TiB"], Dimension::Data, 1_099_511_627_776.0),
    unit(&["PiB"], Dimension::Data, 1_125_899_906_842_624.0),
];

pub fn convert(text: &str) -> Option<Converted> {
    let (quantity, target) = split(text)?;
    let (value, separators, source) = parse_quantity(quantity)?;
    let source = find(source)?;
    let target = find(target)?;
    if source.dimension != target.dimension {
        return None;
    }
    Some(Converted {
        value: between(value, source, target)?,
        separators,
        unit: target.names[0],
    })
}

pub fn split(text: &str) -> Option<(&str, &str)> {
    let (rest, target) = text.trim().rsplit_once(char::is_whitespace)?;
    let (quantity, connector) = rest.trim_end().rsplit_once(char::is_whitespace)?;
    is_connector(connector).then(|| (quantity.trim(), target))
}

fn is_connector(word: &str) -> bool {
    word.eq_ignore_ascii_case("in") || word.eq_ignore_ascii_case("to")
}

fn parse_quantity(text: &str) -> Option<(f64, Separators, &str)> {
    let (negative, unsigned) = match text.chars().next()? {
        '-' => (true, &text[1..]),
        '+' => (false, &text[1..]),
        _ => (false, text),
    };
    let (value, separators, rest) = calc::number(unsigned)?;
    let value = if negative { -value } else { value };
    Some((value, separators, rest.trim()))
}

fn find(name: &str) -> Option<&'static Unit> {
    UNITS.iter().find(|unit| {
        unit.names
            .iter()
            .any(|known| known.eq_ignore_ascii_case(name))
    })
}

fn between(value: f64, source: &Unit, target: &Unit) -> Option<f64> {
    let result = if std::ptr::eq(source, target) {
        value
    } else {
        let base = calc::add(value * source.factor, source.offset)?;
        calc::add(base, -target.offset)? / target.factor
    };
    result.is_finite().then_some(result)
}

#[cfg(test)]
mod tests;
