use super::*;

// `#` where a pixel is in one of the rectangles.
fn drawn(width: u32, height: u32, radius: f64) -> Vec<String> {
    let region = rounded(width, height, radius);
    let is_inside = |x: c_ulong, y: c_ulong| {
        region.chunks(4).any(|rect| {
            (rect[0]..rect[0] + rect[2]).contains(&x) && (rect[1]..rect[1] + rect[3]).contains(&y)
        })
    };
    let pixel = |x, y| if is_inside(x, y) { '#' } else { '.' };
    (0..c_ulong::from(height))
        .map(|y| (0..c_ulong::from(width)).map(|x| pixel(x, y)).collect())
        .collect()
}

#[test]
fn the_corners_are_left_out() {
    let round = [
        "..########..",
        ".##########.",
        "############",
        "############",
        "############",
        "############",
        ".##########.",
        "..########..",
    ];
    assert_eq!(drawn(12, 8, 4.0), round);
}

#[test]
fn a_pixel_is_in_when_its_centre_is_inside_the_round_corner() {
    for radius in [10.0, 15.9375, 16.0, 20.0] {
        for (y, row) in drawn(90, 60, radius).iter().enumerate().take(30) {
            for (x, pixel) in row.chars().enumerate().take(45) {
                let from_centre = |at: usize| (radius - at as f64 - 0.5).max(0.0);
                let is_inside = from_centre(x).hypot(from_centre(y)) <= radius;
                assert_eq!(pixel == '#', is_inside, "{x}, {y} at {radius}");
            }
        }
    }
}

#[test]
fn every_rectangle_reaches_past_the_corners() {
    let region = rounded(1088, 90, 16.0);
    assert_eq!(region.len(), 16 * 4);
    for rect in region.chunks(4) {
        assert_eq!(rect[2], 1088 - 2 * rect[0]);
        assert_eq!(rect[3], 90 - 2 * rect[1]);
        assert!(rect[2] >= 1088 - 32 && rect[3] > 90 - 32);
    }
}

#[test]
fn square_corners_are_one_rectangle() {
    assert_eq!(rounded(680, 56, 0.0), [0, 0, 680, 56]);
}

#[test]
fn a_window_smaller_than_its_corners_is_still_covered() {
    assert_eq!(rounded(1, 1, 10.0), [0, 0, 1, 1]);
    assert_eq!(drawn(4, 4, 10.0), [".##.", "####", "####", ".##."]);
}
