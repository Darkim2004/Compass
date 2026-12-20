use super::*;

const DAILY: &str = include_str!("ecb-daily.xml");
const CODES: [&str; 10] = [
    "USD", "JPY", "GBP", "CHF", "SEK", "NOK", "DKK", "PLN", "CZK", "HUF",
];

fn rates() -> Rates {
    parse_ecb(DAILY).expect("the ECB's daily feed parses")
}

fn entries(count: usize) -> String {
    CODES[..count]
        .iter()
        .enumerate()
        .map(|(index, code)| format!("<Cube currency='{code}' rate='{}'/>", index + 1))
        .collect()
}

fn envelope(cubes: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
         <gesmes:Envelope xmlns:gesmes=\"http://www.gesmes.org/xml/2002-08-01\" \
         xmlns=\"http://www.ecb.int/vocabulary/2002-08-01/eurofxref\">\
         <gesmes:subject>Reference rates</gesmes:subject><Cube>{cubes}</Cube></gesmes:Envelope>"
    )
}

fn daily(date: &str, body: &str) -> String {
    envelope(&format!("<Cube time='{date}'>{body}</Cube>"))
}

fn day(text: &str) -> NaiveDate {
    NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
}

fn close(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() <= expected.abs() * 1e-12
}

fn assert_converts(text: &str, expected: f64, code: &str) {
    let converted = convert(text, &rates()).unwrap_or_else(|| panic!("{text:?} should convert"));
    assert!(
        close(converted.value, expected),
        "{text:?} gave {} instead of {expected}",
        converted.value
    );
    assert_eq!(converted.code, code, "{text:?}");
}

#[test]
fn reads_the_daily_feed() {
    let rates = rates();
    assert_eq!(rates.date(), day("2026-12-18"));
    assert_eq!(rates.per_euro().len(), 29);
    assert_eq!(rates.per_euro()["USD"], 1.0704);
    assert_eq!(rates.per_euro()["JPY"], 172.87);
    assert!(!rates.per_euro().contains_key(EURO));
}

#[test]
fn reads_double_quotes_and_spaced_rates() {
    let body = entries(9) + "<Cube currency=\"HUF\" rate=\" 365.70 \"/>";
    let rates = parse_ecb(&daily("2026-12-18", &body)).unwrap();
    assert_eq!(rates.per_euro()["HUF"], 365.7);
}

#[test]
fn refuses_a_feed_that_is_not_one_whole_day() {
    let two_days = envelope(&format!(
        "<Cube time='2026-12-18'>{}</Cube><Cube time='2026-12-17'>{}</Cube>",
        entries(10),
        entries(10)
    ));
    let outside = envelope(&format!(
        "<Cube time='2026-12-18'>{}</Cube><Cube currency='ZAR' rate='18.9'/>",
        entries(10)
    ));
    let cut = DAILY.match_indices("/>").nth(9).unwrap().0 + 2;
    for (feed, what) in [
        (envelope(&entries(10)), "no date"),
        (daily("18 Dec 2026", &entries(10)), "a date in another form"),
        (two_days, "two days"),
        (outside, "a rate outside the day"),
        (
            daily("2026-12-18", &(entries(10) + &entries(1))),
            "a repeated code",
        ),
        (
            daily("2026-12-18", &entries(9)),
            "fewer than ten currencies",
        ),
        (DAILY[..cut].to_owned(), "a feed cut after its tenth row"),
        ("Service unavailable".to_owned(), "not XML"),
        (String::new(), "nothing"),
    ] {
        assert!(parse_ecb(&feed).is_err(), "{what} should be refused");
    }
}

#[test]
fn refuses_a_bad_rate_or_code() {
    for entry in [
        "<Cube currency='ZAR' rate='abc'/>",
        "<Cube currency='ZAR' rate='0'/>",
        "<Cube currency='ZAR' rate='-1'/>",
        "<Cube currency='ZAR' rate='inf'/>",
        "<Cube currency='zar' rate='18.9'/>",
        "<Cube currency='RAND' rate='18.9'/>",
        "<Cube currency='EUR' rate='1'/>",
    ] {
        let body = entries(10) + entry;
        assert!(parse_ecb(&daily("2026-12-18", &body)).is_err(), "{entry}");
    }
}

#[test]
fn refuses_a_row_with_a_currency_or_a_rate_alone() {
    let no_rate = DAILY.replace("currency='USD' rate='1.0704'", "currency='USD'");
    assert_ne!(no_rate, DAILY);
    assert!(parse_ecb(&no_rate).is_err(), "a currency without its rate");
    let body = entries(10) + "<Cube rate='18.9'/>";
    assert!(
        parse_ecb(&daily("2026-12-18", &body)).is_err(),
        "a rate without its currency"
    );
}

#[test]
fn never_takes_rates_older_than_those_held() {
    let held = rates();
    let at = |date: &str| parse_ecb(&daily(date, &entries(10))).unwrap();
    assert!(accept(Some(&held), at("2026-12-17")).is_err());
    assert_eq!(
        accept(Some(&held), at("2026-12-18")).unwrap().date(),
        day("2026-12-18")
    );
    assert_eq!(
        accept(Some(&held), at("2026-12-21")).unwrap().date(),
        day("2026-12-21")
    );
    assert_eq!(
        accept(None, at("2026-12-01")).unwrap().date(),
        day("2026-12-01")
    );
}

#[test]
fn converts_between_codes_in_any_case() {
    for text in [
        "10 usd in eur",
        "10 USD to EUR",
        "10usd in Eur",
        " 10\tusd  in  eur ",
    ] {
        assert_converts(text, 10.0 / 1.0704, "EUR");
    }
    assert_converts("10 eur in usd", 10.704, "USD");
    assert_converts("100 eur in jpy", 17287.0, "JPY");
    assert_converts("10 usd in gbp", 10.0 / 1.0704 * 0.83648, "GBP");
}

#[test]
fn reads_the_four_symbols_before_or_after_the_amount() {
    assert_converts("$10 in eur", 10.0 / 1.0704, "EUR");
    assert_converts("$ 10 in eur", 10.0 / 1.0704, "EUR");
    assert_converts("10$ in eur", 10.0 / 1.0704, "EUR");
    assert_converts("10 € in $", 10.704, "USD");
    assert_converts("£1 to ¥", 172.87 / 0.83648, "JPY");
    assert_converts("-€5 in chf", -5.0 * 0.9293, "CHF");
}

#[test]
fn the_same_currency_gives_the_amount() {
    assert_converts("10 usd in usd", 10.0, "USD");
    assert_converts("10 eur in €", 10.0, "EUR");
}

#[test]
fn reports_the_separator_the_amount_used() {
    let converted = convert("-5,5 eur to chf", &rates()).unwrap();
    assert!(close(converted.value, -5.5 * 0.9293));
    assert!(converted.separators.comma && !converted.separators.dot);
}

#[test]
fn has_no_answer_without_exactly_one_known_currency_each_side() {
    for text in [
        "10 abc in eur",
        "10 usd in abc",
        "$10 usd in eur",
        "10 in eur",
        "usd in eur",
        "10 usd eur",
        "(10+5) usd in eur",
        "10 usd in km",
        "10 km in usd",
        "10 rub in eur",
    ] {
        assert_eq!(convert(text, &rates()), None, "{text}");
    }
}

#[test]
fn minor_units_are_two_decimals_except_for_three_currencies() {
    let decimals = |text: &str| convert(text, &rates()).unwrap().decimals();
    assert_eq!(decimals("1 eur in usd"), 2);
    assert_eq!(decimals("1 eur in jpy"), 0);
    assert_eq!(decimals("1 eur in krw"), 0);
    assert_eq!(decimals("1 eur in isk"), 0);
}
