use super::*;
use windows::Win32::System::Com::COINIT_MULTITHREADED;

// The text of a name with an unpaired surrogate.
const ODD: &str = "odd\u{10f000}";

fn missing() -> String {
    std::env::temp_dir()
        .join(format!(
            "compass-actions-test-{}\\missing \u{e9}.txt",
            std::process::id()
        ))
        .to_string_lossy()
        .into_owned()
}

#[test]
fn a_missing_item_is_reported_without_asking_the_shell() {
    let path = missing();
    let opened = open(&path, Showing::current()).unwrap_err().to_string();
    assert_eq!(opened, format!("Cannot open {path}: it no longer exists."));
    let revealed = reveal(&path, Showing::current()).unwrap_err().to_string();
    assert_eq!(
        revealed,
        format!("Cannot show {path} in its folder: it no longer exists.")
    );
}

#[test]
fn a_path_windows_may_take_for_another_is_refused() {
    let folder = std::env::temp_dir().join(format!("compass-twins-test-{}", std::process::id()));
    let folder = folder.to_str().unwrap();
    let exact = format!("\\\\?\\{folder}");
    let (odd_spaced, odd_alone) = (format!("{ODD}spaced "), format!("{ODD}alone "));
    let odd_twin = odd_spaced.trim_end();
    for name in [
        "dotted.",
        "dotted",
        "spaced ",
        "spaced",
        "alone ",
        &odd_spaced,
        odd_twin,
        &odd_alone,
    ] {
        let made = native::path(Path::new(&format!("{exact}\\{name}"))).into_owned();
        std::fs::create_dir_all(&made).unwrap();
        std::fs::write(made.join("a.txt"), "x").unwrap();
    }
    for name in ["twin.txt.", "twin.txt", "nul"] {
        std::fs::write(format!("{exact}\\{name}"), "x").unwrap();
    }
    let drag = |path: String| {
        let error = drag_item(&path).err().map(|error| error.to_string());
        (path, error)
    };
    let refused = [
        format!("{folder}\\twin.txt."),
        format!("{exact}\\twin.txt."),
        format!("{folder}\\dotted."),
        format!("{folder}\\dotted.\\a.txt"),
        format!("{folder}\\alone "),
        format!("{exact}\\alone "),
        format!("{folder}\\spaced \\a.txt"),
        format!("{folder}\\{odd_spaced}\\a.txt"),
        format!("{folder}\\nul"),
    ]
    .map(drag);
    let accepted = [
        format!("{folder}\\twin.txt"),
        format!("{folder}\\{odd_alone}\\a.txt"),
        format!("{folder}\\dotted\\a.txt"),
        format!("{folder}\\alone \\a.txt"),
    ]
    .map(drag);
    std::fs::remove_dir_all(&exact).unwrap();
    for (path, error) in refused {
        let expected = format!(
            "Cannot drag {}: Windows may take this path for another, as a name in it \
             ends in a dot or a space or is reserved.",
            native::shown(&path)
        );
        assert_eq!(error, Some(expected));
    }
    for (path, error) in accepted {
        assert_eq!(error, None, "{path}");
    }
    assert!(!is_misread("C:\\Apps\\bin\\..\\app.exe"));
}

#[test]
fn only_full_paths_are_acted_on() {
    for path in ["notes.txt", "C:notes.txt", "", "\\notes.txt"] {
        let error = open(path, Showing::current()).unwrap_err().to_string();
        assert!(
            error.ends_with("it is not a full path."),
            "{path:?}: {error}"
        );
        let error = reveal(path, Showing::current()).unwrap_err().to_string();
        assert!(
            error.ends_with("it is not a full path."),
            "{path:?}: {error}"
        );
    }
    let error = open("C:\\a\0b", Showing::current())
        .unwrap_err()
        .to_string();
    assert!(error.ends_with("contains a NUL character."), "{error}");
    let error = copy_text("C:\\a\0b").unwrap_err().to_string();
    assert!(error.ends_with("contains a NUL character."), "{error}");
}

#[test]
fn items_open_in_their_parent_folder() {
    let parent = |path| working_directory(path).map(|folder| folder.to_str().unwrap());
    assert_eq!(parent("C:\\Users\\me\\notes.txt"), Some("C:\\Users\\me"));
    assert_eq!(parent("C:\\Users"), Some("C:\\"));
    assert_eq!(parent("C:\\"), None);
    assert_eq!(
        parent("\\\\server\\share\\a.txt"),
        Some("\\\\server\\share\\")
    );
}

#[test]
fn only_a_whole_item_id_list_is_handed_to_the_shell() {
    assert!(is_item_list(&[0, 0]));
    assert!(is_item_list(&[3, 0, 9, 4, 0, 9, 9, 0, 0]));
    for broken in [
        &[][..],
        &[0],
        &[1, 0, 0, 0],
        &[3, 0, 9],
        &[4, 0, 9],
        &[3, 0, 9, 0],
    ] {
        assert!(!is_item_list(broken), "{broken:?}");
        let error = open_item("Mouse", broken).unwrap_err().to_string();
        assert!(error.starts_with("Cannot open Mouse: "), "{error}");
    }
}

#[test]
fn an_item_id_list_is_copied_whole() {
    let _apartment = Apartment::enter().unwrap();
    let list = ItemList::parse(&wide("C:\\Windows")).unwrap();
    let bytes = list.to_bytes();
    assert!(is_item_list(&bytes));
    assert!(!is_item_list(&bytes[..bytes.len() - 2]));
}

#[test]
fn clipboard_text_is_the_plain_path_with_a_terminator() {
    let text = clipboard_text("C:\\caf\u{e9} \"x\"\\a.txt").unwrap();
    assert_eq!(text.last(), Some(&0));
    assert_eq!(
        String::from_utf16(&text[..text.len() - 1]).unwrap(),
        "C:\\caf\u{e9} \"x\"\\a.txt"
    );
    assert_eq!(clipboard_text("a\0b"), None);
}

#[test]
fn the_shell_finds_a_name_that_is_not_unicode_and_errors_show_it_readable() {
    let folder = std::env::temp_dir().join(format!("compass-odd-test-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = format!("{}\\{ODD}.txt", folder.to_str().unwrap());
    let refused = drag_item(&path).err().map(|error| error.to_string());
    std::fs::write(native::path(Path::new(&path)), "x").unwrap();
    let found = drag_item(&path)
        .map(drop)
        .map_err(|error| error.to_string());
    std::fs::remove_dir_all(&folder).unwrap();
    assert_eq!(found, Ok(()));
    assert_eq!(
        refused,
        Some(format!(
            "Cannot drag {}: it no longer exists.",
            path.replace(ODD, "odd\u{fffd}")
        ))
    );
    assert_eq!(wide(ODD), [111, 100, 100, 0xD800, 0]);
}

#[test]
fn a_missing_association_is_recognised_either_way() {
    let failure = |code: HRESULT, instance| ExecuteFailure {
        error: Error::from_hresult(code),
        instance,
    };
    assert!(failure(HRESULT::from_win32(ERROR_NO_ASSOCIATION.0), 0).is_no_association());
    assert!(failure(HRESULT::from_win32(2), SE_ERR_NOASSOC as usize).is_no_association());
    assert!(!failure(HRESULT::from_win32(2), 2).is_no_association());
}

#[test]
fn reasons_are_the_system_message_or_the_code() {
    let known = reason(&Error::from_hresult(HRESULT::from_win32(2)));
    assert!(!known.is_empty() && !known.ends_with('.'), "{known:?}");
    let unknown = reason(&Error::from_hresult(HRESULT(0x2000_1234)));
    assert_eq!(unknown, "error 0x20001234");
}

#[test]
fn the_apartment_is_left_as_it_was_found() {
    std::thread::spawn(|| {
        {
            let outer = Apartment::enter().unwrap();
            let inner = Apartment::enter().unwrap();
            assert!(outer.initialised && inner.initialised);
        }
        // SAFETY: balanced below on this thread.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .unwrap();
        {
            let apartment = Apartment::enter().unwrap();
            assert!(!apartment.initialised);
        }
        // SAFETY: balances the multithreaded initialisation above, which
        // the apartment left alone.
        unsafe { CoUninitialize() };
    })
    .join()
    .unwrap();
}

#[test]
#[ignore = "replaces what is on the clipboard"]
fn copy_text_puts_the_text_on_the_clipboard() {
    use windows::Win32::System::DataExchange::GetClipboardData;
    let path = "C:\\Users\\Public\\caf\u{e9}.txt";
    copy_text(path).unwrap();
    let _clipboard = Clipboard::open().unwrap();
    // SAFETY: the clipboard is open on this thread; the text handle is
    // valid while it stays open, and is read up to its NUL.
    let text = unsafe {
        let handle = GetClipboardData(u32::from(CF_UNICODETEXT.0)).unwrap();
        let start = GlobalLock(HGLOBAL(handle.0)).cast::<u16>();
        assert!(!start.is_null());
        let mut length = 0;
        while *start.add(length) != 0 {
            length += 1;
        }
        let text = String::from_utf16(std::slice::from_raw_parts(start, length)).unwrap();
        let _ = GlobalUnlock(HGLOBAL(handle.0));
        text
    };
    assert_eq!(text, path);
}
