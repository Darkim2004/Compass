use super::*;

fn day(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).unwrap()
}

#[test]
fn christmas_is_the_three_days_either_side_of_the_25th() {
    for year in [2026, 2027, 2028] {
        assert_eq!(season(day(year, 12, 21)), None);
        for date in 22..=28 {
            assert_eq!(
                season(day(year, 12, date)),
                Some(Season::Christmas),
                "{year}-12-{date}"
            );
        }
        assert_eq!(season(day(year, 12, 29)), None);
    }
}

#[test]
fn no_other_month_has_a_season() {
    for month in 1..=11 {
        assert_eq!(season(day(2028, month, 25)), None, "month {month}");
    }
    assert_eq!(season(day(2028, 2, 29)), None);
    assert_eq!(season(day(2027, 1, 1)), None);
}

#[test]
fn the_test_date_is_read_as_a_plain_date() {
    assert_eq!(fixed_today(None), Ok(None));
    assert_eq!(fixed_today(Some("2026-12-24")), Ok(Some(day(2026, 12, 24))));
    assert_eq!(
        fixed_today(Some(" 2026-12-24 ")),
        Ok(Some(day(2026, 12, 24)))
    );
    for wrong in ["", "24/12/2026", "2026-13-01", "tomorrow"] {
        assert!(
            fixed_today(Some(wrong))
                .unwrap_err()
                .contains(TODAY_VARIABLE),
            "{wrong}"
        );
    }
}
