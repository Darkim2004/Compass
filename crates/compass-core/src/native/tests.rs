use super::*;
use std::collections::HashSet;
use std::fmt::Debug;
use std::hash::Hash;

fn strings<T: Copy>(alphabet: &[T], longest: usize) -> Vec<Vec<T>> {
    let mut all = vec![Vec::new()];
    let mut start = 0;
    for _ in 0..longest {
        let end = all.len();
        for at in start..end {
            for &item in alphabet {
                let mut longer = all[at].clone();
                longer.push(item);
                all.push(longer);
            }
        }
        start = end;
    }
    all
}

fn is_exact<T: Copy + Debug + Eq + Hash>(
    names: &[Vec<T>],
    to_text: impl Fn(&[T]) -> String,
    back: impl Fn(&str) -> Vec<T>,
) {
    let mut texts = HashSet::new();
    for name in names {
        let text = to_text(name);
        assert_eq!(&back(&text), name, "{text:?}");
        assert!(texts.insert(text), "{name:?} shares its text");
    }
}

#[test]
fn every_name_made_of_bytes_has_a_text_of_its_own_that_leads_back_to_it() {
    let text = |name: &[u8]| text_of_bytes(name).into_owned();
    let every_byte: Vec<u8> = (0..=u8::MAX).collect();
    is_exact(&strings(&every_byte, 2), text, bytes);
    let awkward = [
        0xF4, 0x8F, 0x83, 0xA9, 0x80, 0xC3, 0xED, 0xA0, 0xFF, b'.', b'A',
    ];
    is_exact(&strings(&awkward, 5), text, bytes);
}

#[test]
fn every_name_made_of_units_has_a_text_of_its_own_that_leads_back_to_it() {
    let text = |name: &[u16]| text_of_units(name.iter().copied());
    let every_unit: Vec<u16> = (0..=u16::MAX).collect();
    is_exact(&strings(&every_unit, 1), text, units);
    let awkward = [0xD800, 0xDBFC, 0xDBFD, 0xDC00, 0xDFFF, 0x41, 0x2E];
    is_exact(&strings(&awkward, 5), text, units);
}

#[test]
fn every_character_leads_back_to_itself() {
    for character in '\0'..=char::MAX {
        let text = character.to_string();
        assert_eq!(bytes(&text_of_bytes(text.as_bytes())), text.as_bytes());
        let wide: Vec<u16> = text.encode_utf16().collect();
        assert_eq!(units(&text_of_units(wide.iter().copied())), wide);
        if marked(character).is_none() {
            assert_eq!(text_of_bytes(text.as_bytes()), text);
            assert_eq!(text_of_units(wide), text);
        }
    }
}

#[test]
fn an_ordinary_name_is_its_own_text_and_is_not_copied() {
    for name in ["report.pdf", "caffè ☕ 🦀.txt", "\u{F0A7}icon", ""] {
        assert!(matches!(text(OsStr::new(name)), Cow::Borrowed(same) if same == name));
        assert!(matches!(path(Path::new(name)), Cow::Borrowed(same) if same == Path::new(name)));
        assert!(matches!(shown(name), Cow::Borrowed(same) if same == name));
    }
}

#[test]
fn a_mark_tells_the_byte_or_the_unit_it_stands_for() {
    assert_eq!(text_of_bytes(b"caf\xE9.txt"), "caf\u{10F0E9}.txt");
    assert_eq!(text_of_units([0x61, 0xD83D, 0x2E]), "a\u{10F03D}.");
    assert_eq!(text_of_units([0x61, 0xDC00]), "a\u{10F400}");
    assert_eq!(shown("caf\u{10F0E9}.txt"), "caf\u{FFFD}.txt");
}

#[test]
fn a_real_mark_in_a_name_is_told_from_the_byte_it_would_stand_for() {
    let real = "\u{10F0E9}";
    assert_eq!(
        text_of_bytes(real.as_bytes()),
        "\u{10F0F4}\u{10F08F}\u{10F083}\u{10F0A9}"
    );
    assert_eq!(text_of_units(real.encode_utf16()), "\u{10F3FC}\u{10F4E9}");
}

#[test]
fn a_valid_value_is_taken_as_typed_even_with_marks() {
    let copied = "caf\u{10F0E9}.txt";
    assert_eq!(typed(OsStr::new(copied)), copied);
    assert_ne!(text(OsStr::new(copied)), copied);
}

#[test]
fn a_path_goes_to_text_and_back() {
    #[cfg(windows)]
    let bad: OsString = std::os::windows::ffi::OsStringExt::from_wide(&[0x61, 0xD800]);
    #[cfg(not(windows))]
    let bad: OsString = std::os::unix::ffi::OsStringExt::from_vec(vec![0x61, 0xE9]);
    let native = Path::new("folder").join(&bad).join("file.txt");
    let text = text_path(&native);
    assert_eq!(text.components().count(), 3);
    assert!(text.to_str().is_some());
    assert_eq!(path(&text), native);
    assert_eq!(typed(&bad), super::text(&bad));
    assert_eq!(path(&native), native, "a native path stays as it is");
}

#[test]
fn marks_have_no_case_and_fit_a_trigram() {
    let marks: String = (0..0x800).map(mark).collect();
    assert_eq!(crate::fold(&marks), marks);
    assert!(marks
        .chars()
        .all(|character| u32::from(character) < 1 << 21));
    assert!(!marks.chars().any(char::is_alphanumeric));
}
