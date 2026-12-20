use super::*;

fn close(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() <= expected.abs() * 1e-12
}

fn converted(text: &str) -> Converted {
    convert(text).unwrap_or_else(|| panic!("{text:?} should convert"))
}

fn assert_converts(text: &str, expected: f64, unit: &str) {
    let result = converted(text);
    assert!(
        close(result.value, expected),
        "{text:?} gave {} instead of {expected}",
        result.value
    );
    assert_eq!(result.unit, unit, "{text:?}");
}

#[test]
fn connector_and_case_do_not_matter() {
    for text in [
        "10 km in mi",
        "10km to mi",
        "10 KM IN MI",
        "10 km To mi",
        " 10\tkm   in  mi ",
    ] {
        assert_converts(text, 6.213711922373339, "mi");
    }
}

#[test]
fn the_connector_is_found_by_position() {
    assert_converts("10 in in cm", 25.4, "cm");
}

#[test]
fn temperatures_use_their_offsets() {
    let freezing = converted("32 f in c");
    assert_eq!(freezing.value, 0.0);
    assert_eq!(freezing.unit, "°C");
    assert_eq!(converted("0.000000000001 c in °C").value, 1e-12);
    assert_converts("-40 c in f", -40.0, "°F");
    assert_converts("100 °C in °F", 212.0, "°F");
    assert_converts("100 °c in °f", 212.0, "°F");
    assert_converts("0 k in c", -273.15, "°C");
}

#[test]
fn a_leading_sign_belongs_to_the_number() {
    assert_converts("+10 km in m", 10000.0, "m");
    assert_converts("-10 km in m", -10000.0, "m");
}

#[test]
fn data_units_are_decimal_or_binary() {
    assert_converts("1 KB in B", 1000.0, "B");
    assert_converts("1 KiB in B", 1024.0, "B");
    assert_converts("1 GiB in MiB", 1024.0, "MiB");
}

#[test]
fn the_separator_used_is_reported() {
    let comma = converted("1,5 km in m");
    assert_eq!(comma.value, 1500.0);
    assert!(comma.separators.comma && !comma.separators.dot);
    let dot = converted("1.5 km in m");
    assert_eq!(dot.value, 1500.0);
    assert!(dot.separators.dot && !dot.separators.comma);
}

#[test]
fn squared_units_have_two_spellings() {
    let ascii = converted("10 m2 in ft2");
    let superscript = converted("10 m² in ft²");
    assert_eq!(ascii.value, superscript.value);
    assert_eq!(ascii.unit, "ft2");
    assert_eq!(superscript.unit, "ft2");
}

#[test]
fn speeds_convert() {
    assert_converts("60 mph in km/h", 96.56064, "km/h");
}

#[test]
fn what_is_not_a_conversion_is_none() {
    for text in [
        "1 km in kg",
        "1 km in parsec",
        "10 km mi",
        "km in mi",
        "10 sq ft in m2",
        "10 km in",
        "10 in cm",
        "",
    ] {
        assert_eq!(convert(text), None, "{text:?}");
    }
    let endless = format!("1{} km in km", "0".repeat(400));
    assert_eq!(
        convert(&endless),
        None,
        "a number past f64 is not converted"
    );
}

#[test]
fn no_name_is_in_two_entries() {
    let mut seen: Vec<String> = Vec::new();
    for name in UNITS.iter().flat_map(|unit| unit.names) {
        let lower = name.to_lowercase();
        assert!(!seen.contains(&lower), "{name} is listed twice");
        seen.push(lower);
    }
}

#[test]
fn every_unit_converts_into_itself() {
    for unit in UNITS {
        for name in unit.names {
            let text = format!("5 {name} in {}", unit.names[0]);
            let same = converted(&text);
            assert_eq!((same.value, same.unit), (5.0, unit.names[0]), "{text}");
        }
    }
}
