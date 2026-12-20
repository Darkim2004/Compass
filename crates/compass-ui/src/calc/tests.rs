use super::*;

fn value(text: &str) -> Option<f64> {
    evaluate(text).map(|evaluated| evaluated.value)
}

#[test]
fn needs_an_operator_between_two_values() {
    assert_eq!(value("2*21"), Some(42.0));
    assert_eq!(value("2*3"), Some(6.0));
    for text in [
        "42", "-5", "(5)", "--5", "7-zip", "*.psd", "", "  ", "2(3)", "2 3",
    ] {
        assert_eq!(value(text), None, "{text}");
    }
}

#[test]
fn follows_the_usual_precedence() {
    assert_eq!(value("2+3*4"), Some(14.0));
    assert_eq!(value("(2+3)*4"), Some(20.0));
    assert_eq!(value("10/4"), Some(2.5));
    assert_eq!(value("8-2-1"), Some(5.0));
    assert_eq!(value("8/2/2"), Some(2.0));
    assert_eq!(value("5--3"), Some(8.0));
    assert_eq!(value(" 2 * 21 "), Some(42.0));
}

#[test]
fn powers_bind_right_and_above_a_sign() {
    assert_eq!(value("-2^2"), Some(-4.0));
    assert_eq!(value("2^3^2"), Some(512.0));
    assert_eq!(value("2^-1"), Some(0.5));
    assert_eq!(value("(-2)^2"), Some(4.0));
}

#[test]
fn reads_the_multiplication_and_division_signs() {
    assert_eq!(value("2×3"), Some(6.0));
    assert_eq!(value("8÷2"), Some(4.0));
    assert_eq!(value("2x3"), None);
    assert_eq!(value("7%2"), None);
}

#[test]
fn reads_one_decimal_separator_of_either_kind() {
    let comma = evaluate("1,5*2").unwrap();
    assert_eq!(comma.value, 3.0);
    assert_eq!(
        comma.separators,
        Separators {
            dot: false,
            comma: true
        }
    );
    let both = evaluate("1.5+2,5").unwrap();
    assert_eq!(
        both.separators,
        Separators {
            dot: true,
            comma: true
        }
    );
    assert_eq!(evaluate("2*21").unwrap().separators, Separators::default());
    assert_eq!(value(".5+.5"), Some(1.0));
    for text in ["1.000,5+1", "1.+2", "1,2,3+1", "1..5+1"] {
        assert_eq!(value(text), None, "{text}");
    }
}

#[test]
fn has_no_answer_past_what_it_can_compute() {
    for text in ["1/0", "0/0", "(-8)^(1/3)", "10^400", "0^-1", "(1+2", "1+2)"] {
        assert_eq!(value(text), None, "{text}");
    }
}

#[test]
fn takes_a_floating_point_residue_for_zero() {
    assert_eq!(value("0.1+0.2-0.3"), Some(0.0));
    assert_eq!(value("0.1+0.2+0.3-0.6"), Some(0.0));
}

#[test]
fn keeps_an_exact_small_difference_of_large_values() {
    assert_eq!(value("10000000000000-9999999999999"), Some(1.0));
    assert_eq!(value("281474976710656-281474976710655.75"), Some(0.25));
}

#[test]
fn reads_at_most_a_hundred_characters() {
    let longest = format!("1{}", "+1".repeat(49) + "+0");
    assert_eq!(longest.len(), MAX_LENGTH + 1);
    assert_eq!(value(&longest), None);
    let fits = format!("1{}", "+1".repeat(49));
    assert_eq!(value(&fits), Some(50.0));
    let nested = format!("{}1+1{}", "(".repeat(48), ")".repeat(48));
    assert!(nested.len() <= MAX_LENGTH);
    assert_eq!(value(&nested), Some(2.0));
}

#[test]
fn a_number_leaves_what_follows_it() {
    assert_eq!(number("10km"), Some((10.0, Separators::default(), "km")));
    let (half, separators, rest) = number(",5x").unwrap();
    assert_eq!((half, separators.comma, rest), (0.5, true, "x"));
    assert_eq!(number("1. km"), Some((1.0, Separators::default(), ". km")));
    assert_eq!(number("km"), None);
    assert_eq!(number("-1"), None);
}

#[test]
fn a_sum_is_none_when_it_overflows() {
    assert_eq!(add(f64::MAX, f64::MAX), None);
    assert_eq!(add(0.0, 0.0), Some(0.0));
}
