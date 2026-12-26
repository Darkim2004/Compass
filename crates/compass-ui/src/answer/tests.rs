use super::*;

fn shown(text: &str, region: char) -> Option<String> {
    answer(text, region, None).map(|answer| answer.value)
}

#[test]
fn shows_the_answer_beside_an_expression() {
    let found = answer("2*21", '.', None).unwrap();
    assert_eq!(
        found,
        Answer {
            value: "42".into(),
            ghost: " = 42".into(),
            alone: false
        }
    );
    assert_eq!(answer("2*21 ", '.', None).unwrap().ghost, "= 42");
}

#[test]
fn a_final_equals_sign_makes_it_a_calculation_alone() {
    let found = answer("2*21=", '.', None).unwrap();
    assert!(found.alone);
    assert_eq!((found.value.as_str(), found.ghost.as_str()), ("42", " 42"));
    let spaced = answer("2*21 = ", '.', None).unwrap();
    assert!(spaced.alone);
    assert_eq!(spaced.ghost, "42");
}

#[test]
fn an_equals_sign_without_an_answer_is_ordinary_text() {
    for text in ["checksum=", "1/0=", "=", "", "2*21==", "42=", "1e3="] {
        assert_eq!(answer(text, '.', None), None, "{text}");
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
        assert_eq!(answer(text, '.', None), None, "{text}");
    }
}

#[test]
fn a_conversion_carries_its_unit() {
    let found = answer("10 km in mi", '.', None).unwrap();
    assert_eq!(found.value, "6.21371192237 mi");
    assert_eq!(found.ghost, " = 6.21371192237 mi");
    assert_eq!(shown("32 f in c", '.').as_deref(), Some("0 °C"));
    assert_eq!(shown("1,5 km in m=", '.').as_deref(), Some("1500 m"));
    assert_eq!(shown("1 PB in B", '.'), None);
}

fn ecb() -> Rates {
    currency::parse_ecb(include_str!("../currency/ecb-daily.xml")).unwrap()
}

fn day(text: &str) -> NaiveDate {
    NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
}

fn money_on(text: &str, region: char, today: &str) -> Option<Answer> {
    let rates = ecb();
    let exchange = Exchange {
        rates: &rates,
        today: day(today),
    };
    answer(text, region, Some(exchange))
}

fn money_shown(text: &str) -> Option<String> {
    money_on(text, '.', "2026-12-20").map(|answer| answer.value)
}

#[test]
fn a_currency_conversion_rounds_to_the_currency_s_minor_units() {
    let found = money_on("100 usd in eur", '.', "2026-12-20").unwrap();
    assert_eq!(found.value, "93.42 EUR");
    assert_eq!(found.ghost, " = 93.42 EUR");
    assert_eq!(money_shown("10 eur in usd").as_deref(), Some("10.70 USD"));
    assert_eq!(money_shown("100 eur in jpy").as_deref(), Some("17287 JPY"));
    assert_eq!(money_shown("1 krw in isk").as_deref(), Some("0.0947 ISK"));
    assert_eq!(money_shown("-0 usd in eur").as_deref(), Some("0.00 EUR"));
}

#[test]
fn a_currency_conversion_alone_is_copied_without_the_equals_sign() {
    let found = money_on("100 usd in eur=", '.', "2026-12-20").unwrap();
    assert!(found.alone);
    assert_eq!(
        (found.value.as_str(), found.ghost.as_str()),
        ("93.42 EUR", " 93.42 EUR")
    );
}

#[test]
fn needs_rates_to_convert_currencies() {
    assert_eq!(answer("100 usd in eur", '.', None), None);
    assert_eq!(answer("100 usd in eur=", '.', None), None);
}

#[test]
fn calculations_and_units_come_before_currencies() {
    assert_eq!(money_shown("2*21").as_deref(), Some("42"));
    assert_eq!(money_shown("10 km in m").as_deref(), Some("10000 m"));
}

#[test]
fn a_small_amount_keeps_three_significant_digits() {
    assert_eq!(
        money_shown("0.0001 usd in eur").as_deref(),
        Some("0.0000934 EUR")
    );
    assert_eq!(money_shown("0.5 eur in jpy").as_deref(), Some("86 JPY"));
    assert_eq!(
        money_shown("0.004 eur in jpy").as_deref(),
        Some("0.691 JPY")
    );
    assert_eq!(
        money_shown("0.9996 eur in eur").as_deref(),
        Some("1.00 EUR")
    );
    assert_eq!(money_shown("-0.9996 jpy in jpy").as_deref(), Some("-1 JPY"));
    assert_eq!(
        money_shown("0.0000000000015 eur in eur").as_deref(),
        Some("0.00000000000150 EUR")
    );
    assert_eq!(money_shown("0.0000000000001 eur in usd"), None);
}

#[test]
fn has_no_currency_answer_from_a_rounded_quadrillion() {
    assert_eq!(
        money_shown("999999999999999 jpy in jpy").as_deref(),
        Some("999999999999999 JPY")
    );
    assert_eq!(money_shown("999999999999999.9 jpy in jpy"), None);
    assert_eq!(money_shown("999999999999999.996 eur in eur"), None);
}

#[test]
fn a_currency_answer_uses_the_amount_s_separator_or_the_region_s() {
    assert_eq!(
        money_on("100,5 usd in eur", '.', "2026-12-20")
            .unwrap()
            .value,
        "93,89 EUR"
    );
    assert_eq!(
        money_on("100 usd in eur", ',', "2026-12-20").unwrap().value,
        "93,42 EUR"
    );
    assert_eq!(
        money_on("100.5 usd in eur", ',', "2026-12-20")
            .unwrap()
            .value,
        "93.89 EUR"
    );
}

#[test]
fn rates_over_a_week_old_are_dated_in_the_ghost_only() {
    let week = money_on("100 usd in eur", '.', "2026-12-25").unwrap();
    assert_eq!(week.ghost, " = 93.42 EUR");
    let older = money_on("100 usd in eur", '.', "2026-12-26").unwrap();
    assert_eq!(older.value, "93.42 EUR");
    assert_eq!(older.ghost, " = 93.42 EUR (rates of 18 Dec)");
    let alone = money_on("100 usd in eur =", '.', "2026-12-26").unwrap();
    assert_eq!(
        (alone.value.as_str(), alone.ghost.as_str()),
        ("93.42 EUR", " 93.42 EUR (rates of 18 Dec)")
    );
    let last_year = money_on("100 usd in eur", '.', "2027-01-02").unwrap();
    assert_eq!(last_year.ghost, " = 93.42 EUR (rates of 18 Dec 2026)");
    let calculation = money_on("2*21", '.', "2027-01-02").unwrap();
    assert_eq!(calculation.ghost, " = 42");
}

#[cfg(window)]
#[test]
fn the_region_separator_is_a_dot_or_a_comma() {
    assert!(matches!(crate::platform::region::decimal(), '.' | ','));
}
