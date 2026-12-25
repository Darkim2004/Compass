use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

const FIRST_MARK: u32 = 0x10_F000;
const FIRST_SURROGATE: u16 = 0xD800;
const MARKS: u32 = 0x800;

fn mark(value: u16) -> char {
    char::from_u32(FIRST_MARK + u32::from(value)).unwrap_or(char::REPLACEMENT_CHARACTER)
}

fn marked(character: char) -> Option<u16> {
    let value = u32::from(character).checked_sub(FIRST_MARK)?;
    (value < MARKS).then_some(value as u16)
}

fn has_marks(text: &str) -> bool {
    !text.is_ascii() && text.chars().any(|character| marked(character).is_some())
}

pub fn text(name: &OsStr) -> Cow<'_, str> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        match name.to_str() {
            Some(text) if !has_marks(text) => Cow::Borrowed(text),
            _ => Cow::Owned(text_of_units(name.encode_wide())),
        }
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::ffi::OsStrExt;
        text_of_bytes(name.as_bytes())
    }
}

pub fn text_path(path: &Path) -> PathBuf {
    PathBuf::from(text(path.as_os_str()).into_owned())
}

// Valid text is taken as it is: it may have been copied from what Compass wrote.
pub fn typed(value: &OsStr) -> Cow<'_, str> {
    value.to_str().map_or_else(|| text(value), Cow::Borrowed)
}

pub fn path(text: &Path) -> Cow<'_, Path> {
    match text.to_str() {
        Some(marked) if has_marks(marked) => Cow::Owned(PathBuf::from(name(marked))),
        _ => Cow::Borrowed(text),
    }
}

fn name(text: &str) -> OsString {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        OsString::from_wide(&units(text))
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(bytes(text))
    }
}

pub fn shown(text: &str) -> Cow<'_, str> {
    if has_marks(text) {
        let is_mark = |character| marked(character).is_some();
        Cow::Owned(text.replace(is_mark, "\u{FFFD}"))
    } else {
        Cow::Borrowed(text)
    }
}

#[cfg(any(test, not(windows)))]
fn text_of_bytes(name: &[u8]) -> Cow<'_, str> {
    match std::str::from_utf8(name) {
        Ok(text) if !has_marks(text) => return Cow::Borrowed(text),
        _ => {}
    }
    let marks_of =
        |bytes: &[u8]| -> String { bytes.iter().map(|&byte| mark(byte.into())).collect() };
    let mut text = String::with_capacity(name.len() * 2);
    for chunk in name.utf8_chunks() {
        for character in chunk.valid().chars() {
            if marked(character).is_some() {
                text.push_str(&marks_of(character.encode_utf8(&mut [0; 4]).as_bytes()));
            } else {
                text.push(character);
            }
        }
        text.push_str(&marks_of(chunk.invalid()));
    }
    Cow::Owned(text)
}

#[cfg(any(test, not(windows)))]
fn bytes(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len());
    for character in text.chars() {
        match marked(character).and_then(|value| u8::try_from(value).ok()) {
            Some(byte) if !byte.is_ascii() => bytes.push(byte),
            _ => bytes.extend_from_slice(character.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    bytes
}

pub fn text_of_units(units: impl IntoIterator<Item = u16>) -> String {
    let units = units.into_iter();
    let mut text = String::with_capacity(units.size_hint().0);
    for decoded in char::decode_utf16(units) {
        match decoded {
            Ok(character) if marked(character).is_none() => text.push(character),
            Ok(character) => {
                for unit in character.encode_utf16(&mut [0; 2]) {
                    text.push(mark(*unit - FIRST_SURROGATE));
                }
            }
            Err(error) => text.push(mark(error.unpaired_surrogate() - FIRST_SURROGATE)),
        }
    }
    text
}

pub fn units(text: &str) -> Vec<u16> {
    let mut units = Vec::with_capacity(text.len() + 1);
    for character in text.chars() {
        match marked(character) {
            Some(value) => units.push(FIRST_SURROGATE + value),
            None => units.extend_from_slice(character.encode_utf16(&mut [0; 2])),
        }
    }
    units
}

#[cfg(test)]
mod tests;
