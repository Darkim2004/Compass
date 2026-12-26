pub fn decimal() -> char {
    use windows::core::PCWSTR;
    use windows::Win32::Globalization::{GetLocaleInfoEx, LOCALE_SDECIMAL};
    let mut buffer = [0u16; 8];
    // SAFETY: a null locale name is the user's default locale; the buffer is
    // valid for its whole length, which the binding passes as its size.
    let written = unsafe { GetLocaleInfoEx(PCWSTR::null(), LOCALE_SDECIMAL, Some(&mut buffer)) };
    if written == 2 && buffer[0] == u16::from(b',') {
        ','
    } else {
        '.'
    }
}
