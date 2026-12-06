use super::*;
use std::path::Path;

#[test]
fn premultiplied_bgra_becomes_straight_rgba() {
    let mut pixels = vec![
        50, 100, 0, 128, // half transparent
        10, 20, 30, 255, // opaque
        0, 0, 0, 0, // transparent
        200, 200, 200, 100, // over-bright: clamped
    ];
    straighten(&mut pixels);
    assert_eq!(
        pixels,
        vec![0, 199, 100, 128, 30, 20, 10, 255, 0, 0, 0, 0, 255, 255, 255, 100]
    );
    let mut opaque = vec![1, 2, 3, 0, 4, 5, 6, 0];
    straighten(&mut opaque);
    assert_eq!(opaque, vec![3, 2, 1, 255, 6, 5, 4, 255]);
}

#[test]
fn the_shell_gives_notepad_its_icon() {
    let notepad = "C:\\Windows\\System32\\notepad.exe";
    if !Path::new(notepad).exists() {
        return;
    }
    let png = thread::spawn(move || {
        let _apartment = Apartment::enter().unwrap();
        shell_icon_png(notepad, 40)
    })
    .join()
    .unwrap()
    .unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let mut reader = png::Decoder::new(std::io::Cursor::new(&png))
        .read_info()
        .unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    let frame = reader.next_frame(&mut pixels).unwrap();
    assert_eq!((frame.width, frame.height), (40, 40));
    assert_eq!(frame.color_type, png::ColorType::Rgba);
    let (pixels, _) = pixels[..frame.buffer_size()].as_chunks::<4>();
    assert!(pixels.iter().any(|pixel| pixel[3] > 0));
}
