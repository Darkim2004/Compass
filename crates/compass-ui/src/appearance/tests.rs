use super::*;

fn day(month: u32, date: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, month, date).unwrap()
}

#[test]
fn the_season_follows_the_date_it_is_refreshed_with() {
    let mut look = Look::new(None, true, true, None, day(12, 21));
    assert_eq!(look.current().season, None);
    let shown = look.refresh(day(12, 22)).unwrap();
    assert_eq!((shown.seq, shown.season), (1, Some(Season::Christmas)));
    assert_eq!(look.refresh(day(12, 28)), None);
    let after = look.refresh(day(12, 29)).unwrap();
    assert_eq!((after.seq, after.season), (2, None));
}

#[test]
fn theme_and_season_changes_share_one_counter() {
    let mut look = Look::new(None, false, true, None, day(12, 24));
    assert_eq!(look.current().seq, 0);
    assert_eq!(look.current().season, Some(Season::Christmas));
    let dark = look.set_theme(Some(ForcedTheme::Dark)).unwrap();
    assert_eq!(
        (dark.seq, dark.theme, dark.season),
        (1, Some(ForcedTheme::Dark), Some(Season::Christmas))
    );
    assert!(!dark.backdrop);
    let off = look.set_seasonal(false, day(12, 24)).unwrap();
    assert_eq!(
        (off.seq, off.theme, off.season),
        (2, Some(ForcedTheme::Dark), None)
    );
    assert_eq!(look.set_theme(Some(ForcedTheme::Dark)), None);
    assert_eq!(look.current().seq, 2);
}

#[test]
fn a_backdrop_that_comes_and_goes_keeps_the_rest() {
    let mut look = Look::new(Some(ForcedTheme::Dark), false, true, None, day(12, 24));
    assert_eq!(look.set_backdrop(false), None);
    let there = look.set_backdrop(true).unwrap();
    assert_eq!((there.seq, there.backdrop), (1, true));
    assert_eq!(
        (there.theme, there.season),
        (Some(ForcedTheme::Dark), Some(Season::Christmas))
    );
    assert_eq!(look.set_backdrop(true), None);
    let gone = look.set_backdrop(false).unwrap();
    assert_eq!((gone.seq, gone.backdrop), (2, false));
}

#[test]
fn the_switch_is_kept_when_the_season_does_not_change() {
    let mut look = Look::new(None, true, true, None, day(6, 1));
    assert_eq!(look.set_seasonal(false, day(6, 1)), None);
    assert_eq!(look.refresh(day(12, 25)), None);
    assert_eq!(
        look.set_seasonal(true, day(12, 25)).unwrap().season,
        Some(Season::Christmas)
    );
}

#[test]
fn a_fixed_date_overrides_the_local_one() {
    let mut look = Look::new(None, true, true, Some(day(12, 24)), day(6, 1));
    assert_eq!(look.current().season, Some(Season::Christmas));
    assert_eq!(look.refresh(day(12, 29)), None);
    let mut out = Look::new(None, true, true, Some(day(12, 29)), day(12, 24));
    assert_eq!(out.current().season, None);
    assert_eq!(out.refresh(day(12, 25)), None);
}
