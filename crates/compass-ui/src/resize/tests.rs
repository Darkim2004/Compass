use super::ease;

#[test]
fn the_curve_starts_at_zero_ends_at_one_and_never_goes_back() {
    assert!(ease(0.0).abs() < 1e-6);
    assert!((ease(1.0) - 1.0).abs() < 1e-6);
    let mut last = 0.0;
    for i in 1..=100 {
        let value = ease(f64::from(i) / 100.0);
        assert!(value >= last, "{i}: {value} after {last}");
        last = value;
    }
    // Front-loaded, as an ease-out is: past half way at a third of the time.
    assert!(ease(1.0 / 3.0) > 0.5);
}
