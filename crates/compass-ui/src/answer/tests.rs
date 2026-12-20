use super::*;

fn shown(text: &str, region: char) -> Option<String> {
    answer(text, region).map(|answer| answer.value)
}

#[test]
fn shows_the_answer_beside_an_expression() {
    let found = answer("2*21", '.').unwrap();
    assert_eq!(
        found,
        Answer {
            value: "42".into(),
            ghost: " = 42".into(),
            alone: false
        }
    );
    assert_eq!(answer("2*21 ", '.').unwrap().ghost, "= 42");
}

#[test]
fn a_final_equals_sign_makes_it_a_calculation_alone() {
    let found = answer("2*21=", '.').unwrap();
    assert!(found.alone);
    assert_eq!((found.value.as_str(), found.ghost.as_str()), ("42", " 42"));
    let spaced = answer("2*21 = ", '.').unwrap();
    assert!(spaced.alone);
    assert_eq!(spaced.ghost, "42");
}

#[test]
fn an_equals_sign_without_an_answer_is_ordinary_text() {
    for text in ["checksum=", "1/0=", "=", "", "2*21==", "42=", "1e3="] {
        assert_eq!(answer(text, '.'), None, "{text}");
    }
}

#[test]
fn answers_with_the_separator_the_numbers_used() {
    assert_eq!(shown("1,5+1", '.').as_deref(), Some("2,5"));
    assert_eq!(shown("1.5+1", ',').as_deref(), Some("2.5"));
}

#[test]
fn answers_with_the_region_separator_when_the_numbers_used_none_or_both() {
    assert_eq!(shown("10/4", ',').as_deref(), Some("2,5"));
    assert_eq!(shown("10/4", '.').as_deref(), Some("2.5"));
    assert_eq!(shown("1.5+2,25", ',').as_deref(), Some("3,75"));
    assert_eq!(shown("1.5+2,25", '.').as_deref(), Some("3.75"));
}

#[test]
fn rounds_to_twelve_significant_digits() {
    assert_eq!(shown("1/3", '.').as_deref(), Some("0.333333333333"));
    assert_eq!(shown("2/3", '.').as_deref(), Some("0.666666666667"));
    assert_eq!(shown("0.1+0.2", '.').as_deref(), Some("0.3"));
    assert_eq!(shown("0.1+0.2-0.3", '.').as_deref(), Some("0"));
    assert_eq!(shown("-0*1", '.').as_deref(), Some("0"));
    assert_eq!(shown("-1/4", '.').as_deref(), Some("-0.25"));
    assert_eq!(
        shown("1/1000000000000", '.').as_deref(),
        Some("0.000000000001")
    );
}

#[test]
fn from_twelve_integer_digits_rounds_to_a_whole_number_shown_in_full() {
    assert_eq!(
        shown("123456789012*1000+345", '.').as_deref(),
        Some("123456789012345")
    );
    assert_eq!(
        shown("123456789012345.625+0", '.').as_deref(),
        Some("123456789012346")
    );
    assert_eq!(
        shown("99999999999.6+0", '.').as_deref(),
        Some("99999999999.6")
    );
    assert_eq!(
        shown("99999999999999+1", '.').as_deref(),
        Some("100000000000000")
    );
    assert_eq!(
        shown("-99999999999999-1", '.').as_deref(),
        Some("-100000000000000")
    );
}

#[test]
fn has_no_answer_past_its_bounds() {
    for text in [
        "999999999999999+1",
        "10^15+0",
        "999999999999999.9+0",
        "1/10000000000000",
    ] {
        assert_eq!(answer(text, '.'), None, "{text}");
    }
}

#[test]
fn a_conversion_carries_its_unit() {
    let found = answer("10 km in mi", '.').unwrap();
    assert_eq!(found.value, "6.21371192237 mi");
    assert_eq!(found.ghost, " = 6.21371192237 mi");
    assert_eq!(shown("32 f in c", '.').as_deref(), Some("0 °C"));
    assert_eq!(shown("1,5 km in m=", '.').as_deref(), Some("1500 m"));
    assert_eq!(shown("1 PB in B", '.'), None);
}

#[cfg(windows)]
#[test]
fn the_region_separator_is_a_dot_or_a_comma() {
    assert!(matches!(region_decimal(), '.' | ','));
}
