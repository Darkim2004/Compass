pub fn decimal() -> char {
    // SAFETY: GTK has set the process's locale; the string lives until the next call, and is read at once.
    let separator = unsafe {
        let text = libc::nl_langinfo(libc::RADIXCHAR);
        if text.is_null() {
            0
        } else {
            *text
        }
    };
    if separator as u8 == b',' {
        ','
    } else {
        '.'
    }
}
