//! What the launcher does with a result: open it as Explorer would on a
//! double click, show it selected in its folder, or copy its path.
//!
//! The commands that call these run on Tauri's thread pool, never on the UI
//! thread, and each function leaves its thread as it found it. The Shell
//! wants a single-threaded COM apartment: `Apartment` enters one for the
//! duration of the call and leaves it again, and a thread that is already
//! in the multithreaded apartment is used as it is (the Shell copes, and
//! changing the thread's apartment is not ours to do).
//!
//! Errors are sentences for the window's error row: what could not be done,
//! the path, and the system's reason. A path that no longer exists is
//! reported as such before the Shell is asked, since the index can be a
//! moment behind the disk.

use crate::search::APPS_FOLDER;
use anyhow::{anyhow, bail, Result};
use std::io;
use std::marker::PhantomData;
use std::path::Path;
use std::time::Duration;
use windows::core::{w, Error, HRESULT, PCWSTR};
use windows::Win32::Foundation::{
    GlobalFree, ERROR_ACCESS_DENIED, ERROR_CANCELLED, ERROR_NO_ASSOCIATION, HANDLE, HGLOBAL,
    RPC_E_CHANGED_MODE,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, IBindCtx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    ILFree, SHOpenFolderAndSelectItems, SHParseDisplayName, ShellExecuteExW, SEE_MASK_FLAG_NO_UI,
    SEE_MASK_NOASYNC, SE_ERR_NOASSOC, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// How often to try to open the clipboard, which another program may be
/// holding for a moment, and how long to wait between the tries.
const CLIPBOARD_ATTEMPTS: u32 = 10;
const CLIPBOARD_RETRY: Duration = Duration::from_millis(10);

/// Open the file or folder as Explorer would on a double click: the default
/// verb, in the item's folder (applications expect to start there). A file
/// with no associated application offers the "Open with" dialog instead.
pub fn open(path: &str) -> Result<()> {
    if is_app(path) {
        return open_app(path);
    }
    let context = format!("Cannot open {path}");
    let item = full_path(path, &context)?;
    ensure_exists(path, &context)?;
    let directory = working_directory(path).map(|folder| wide(&folder.to_string_lossy()));
    let directory = directory
        .as_ref()
        .map_or(PCWSTR::null(), |folder| PCWSTR(folder.as_ptr()));
    let _apartment = Apartment::enter().map_err(|error| because(&context, &error))?;
    // NOASYNC: this thread has no message loop and may go away once the call
    // returns. NO_UI: a failure must come back here, for the window to show,
    // not as a system dialog.
    let result = match execute(
        &item,
        directory,
        PCWSTR::null(),
        SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
    ) {
        Err(failure) if failure.is_no_association() => {
            // With UI this time: the dialog is what the user needs.
            execute(&item, directory, w!("openas"), SEE_MASK_NOASYNC)
        }
        other => other,
    };
    match result {
        Ok(()) => Ok(()),
        // The user said no (to an elevation prompt, or in "Open with"):
        // nothing went wrong that the window should report.
        Err(failure) if failure.error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => Ok(()),
        Err(failure) => Err(because(&context, &failure.error)),
    }
}

/// Whether `path` is an app row's (`shell:AppsFolder\<launch name>`, issue
/// #16) rather than a file's.
pub fn is_app(path: &str) -> bool {
    path.get(..APPS_FOLDER.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(APPS_FOLDER))
}

/// Start an app from the Shell's app list, as the Start menu does: a
/// packaged app has no file to open, and a desktop app keeps the shortcut's
/// arguments and working folder.
fn open_app(path: &str) -> Result<()> {
    let context = format!("Cannot start {}", &path[APPS_FOLDER.len()..]);
    if path.contains('\0') {
        bail!("{context}: the name contains a NUL character.");
    }
    let _apartment = Apartment::enter().map_err(|error| because(&context, &error))?;
    match execute(
        &wide(path),
        PCWSTR::null(),
        PCWSTR::null(),
        SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
    ) {
        Ok(()) => Ok(()),
        Err(failure) if failure.error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => Ok(()),
        Err(failure) => Err(because(&context, &failure.error)),
    }
}

/// Open the containing folder with the item selected. Works for files,
/// folders and drive roots (shown selected in This PC).
pub fn reveal(path: &str) -> Result<()> {
    let context = format!("Cannot show {path} in its folder");
    let item = full_path(path, &context)?;
    ensure_exists(path, &context)?;
    let _apartment = Apartment::enter().map_err(|error| because(&context, &error))?;
    let list = ItemList::parse(&item).map_err(|error| because(&context, &error))?;
    // SAFETY: `list` is the absolute item ID list of the item, alive until
    // it is dropped after the call. With no child items the function selects
    // that item in its parent folder.
    unsafe { SHOpenFolderAndSelectItems(list.0, None, 0) }
        .map_err(|error| because(&context, &error))
}

/// Put the path on the clipboard as text, without quotes.
pub fn copy_path(path: &str) -> Result<()> {
    let context = format!("Cannot copy {path} to the clipboard");
    let Some(text) = clipboard_text(path) else {
        bail!("{context}: the path contains a NUL character.");
    };
    // Prepared before the clipboard is opened and emptied, so a failure here
    // leaves what the user had on it.
    let memory = GlobalText::new(&text).map_err(|error| because(&context, &error))?;
    let _clipboard = Clipboard::open().map_err(|error| {
        if error.code() == HRESULT::from_win32(ERROR_ACCESS_DENIED.0) {
            anyhow!("{context}: another program is using the clipboard.")
        } else {
            because(&context, &error)
        }
    })?;
    // SAFETY: this thread has the clipboard open (`_clipboard`).
    unsafe { EmptyClipboard() }.map_err(|error| because(&context, &error))?;
    memory
        .give_to_clipboard()
        .map_err(|error| because(&context, &error))
}

/// The thread's membership of a single-threaded COM apartment for as long
/// as this lives. Not `Send`: COM initialisation belongs to one thread.
pub(crate) struct Apartment {
    /// Whether `enter` initialised COM, so `drop` must uninitialise it.
    initialised: bool,
    _thread_bound: PhantomData<*const ()>,
}

impl Apartment {
    /// Join a single-threaded apartment, or keep the multithreaded one this
    /// thread is already in (`RPC_E_CHANGED_MODE`), which is then left alone.
    pub(crate) fn enter() -> windows::core::Result<Self> {
        // SAFETY: no reserved pointer; every successful call is balanced by
        // `CoUninitialize` in `drop`, on this thread since the type is not
        // `Send`.
        let result =
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        if result == RPC_E_CHANGED_MODE {
            return Ok(Self {
                initialised: false,
                _thread_bound: PhantomData,
            });
        }
        // S_OK and S_FALSE (already in this apartment) both need balancing.
        result.ok()?;
        Ok(Self {
            initialised: true,
            _thread_bound: PhantomData,
        })
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.initialised {
            // SAFETY: balances the successful `CoInitializeEx` of `enter`,
            // on the same thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// Why `ShellExecuteExW` failed: the thread's error, and the legacy code it
/// also leaves in `hInstApp`.
struct ExecuteFailure {
    error: Error,
    instance: usize,
}

impl ExecuteFailure {
    /// No application is associated with the file's type.
    fn is_no_association(&self) -> bool {
        self.error.code() == HRESULT::from_win32(ERROR_NO_ASSOCIATION.0)
            || self.instance == SE_ERR_NOASSOC as usize
    }
}

/// Run a verb (null for the default one) on a file, from a folder (null for
/// none). The strings are NUL-terminated UTF-16.
fn execute(
    file: &[u16],
    directory: PCWSTR,
    verb: PCWSTR,
    mask: u32,
) -> std::result::Result<(), ExecuteFailure> {
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: mask,
        lpVerb: verb,
        lpFile: PCWSTR(file.as_ptr()),
        lpDirectory: directory,
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` carries its own size, and the strings it points to are
    // NUL-terminated and outlive the call; SEE_MASK_NOASYNC (every caller
    // passes it) makes the call finish with them before it returns.
    unsafe { ShellExecuteExW(&mut info) }.map_err(|error| ExecuteFailure {
        error,
        instance: info.hInstApp.0 as usize,
    })
}

/// An absolute item ID list from `SHParseDisplayName`, freed on drop.
struct ItemList(*mut ITEMIDLIST);

impl ItemList {
    fn parse(path: &[u16]) -> windows::core::Result<Self> {
        let mut list = std::ptr::null_mut();
        // SAFETY: `path` is NUL-terminated UTF-16; on success `list` receives
        // an allocation that this value owns and frees.
        unsafe {
            SHParseDisplayName(PCWSTR(path.as_ptr()), None::<&IBindCtx>, &mut list, 0, None)
        }?;
        Ok(Self(list))
    }
}

impl Drop for ItemList {
    fn drop(&mut self) {
        // SAFETY: the list came from `SHParseDisplayName` and is freed once.
        unsafe { ILFree(Some(self.0.cast_const())) };
    }
}

/// The clipboard, opened by this thread, closed on drop.
struct Clipboard;

impl Clipboard {
    /// Open it, retrying briefly while another program holds it.
    fn open() -> windows::core::Result<Self> {
        let mut attempt = 1;
        loop {
            // SAFETY: no owner window; the clipboard is opened only for this
            // task. With no owner, `EmptyClipboard` leaves the clipboard
            // without one, which immediate data (not delayed rendering, which
            // needs a window to ask) does not need.
            match unsafe { OpenClipboard(None) } {
                Ok(()) => return Ok(Self),
                Err(error) if attempt >= CLIPBOARD_ATTEMPTS => return Err(error),
                Err(_) => {
                    attempt += 1;
                    std::thread::sleep(CLIPBOARD_RETRY);
                }
            }
        }
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        // SAFETY: this thread opened the clipboard (`open`).
        let _ = unsafe { CloseClipboard() };
    }
}

/// Text in a moveable global memory block, as the clipboard takes it. Freed
/// on drop unless the clipboard took it.
struct GlobalText(HGLOBAL);

impl GlobalText {
    /// Copy NUL-terminated UTF-16 text into a new block.
    fn new(text: &[u16]) -> windows::core::Result<Self> {
        // SAFETY: a plain allocation of the text's size in bytes.
        let memory = Self(unsafe { GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of_val(text)) }?);
        // SAFETY: a moveable block is reached by locking it; the block is
        // exactly as long as `text`, so the copy stays inside it, and it is
        // unlocked again before anyone else sees it.
        unsafe {
            let target = GlobalLock(memory.0).cast::<u16>();
            if target.is_null() {
                return Err(Error::from_thread());
            }
            std::ptr::copy_nonoverlapping(text.as_ptr(), target, text.len());
            // Zero, with no error, means unlocked: what is wanted.
            let _ = GlobalUnlock(memory.0);
        }
        Ok(memory)
    }

    /// Hand the block to the clipboard, which this thread has open and has
    /// emptied. The system owns it only if this succeeds; else it is freed.
    fn give_to_clipboard(self) -> windows::core::Result<()> {
        // SAFETY: the clipboard is open on this thread, and the block holds
        // NUL-terminated UTF-16 text and is not locked.
        unsafe { SetClipboardData(u32::from(CF_UNICODETEXT.0), Some(HANDLE(self.0 .0))) }?;
        std::mem::forget(self);
        Ok(())
    }
}

impl Drop for GlobalText {
    fn drop(&mut self) {
        // SAFETY: the block is ours (the clipboard did not take it) and is
        // freed once.
        let _ = unsafe { GlobalFree(Some(self.0)) };
    }
}

/// The path as NUL-terminated UTF-16 for the Shell, if it is a full path
/// (a relative one would be resolved against the launcher's own folder).
fn full_path(path: &str, context: &str) -> Result<Vec<u16>> {
    if path.contains('\0') {
        bail!("{context}: the path contains a NUL character.");
    }
    if !Path::new(path).is_absolute() {
        bail!("{context}: it is not a full path.");
    }
    Ok(wide(path))
}

/// Refuse a path that no longer exists. Any other problem (access denied,
/// say) is left for the Shell to report, since the item may still be there.
fn ensure_exists(path: &str, context: &str) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            bail!("{context}: it no longer exists.")
        }
        _ => Ok(()),
    }
}

/// The folder an opened item starts in: its parent (none for a drive root).
fn working_directory(path: &str) -> Option<&Path> {
    Path::new(path).parent()
}

/// The clipboard's text for a path: UTF-16 with a terminating NUL, or
/// nothing if the path holds a NUL of its own (the text would end there).
fn clipboard_text(path: &str) -> Option<Vec<u16>> {
    (!path.contains('\0')).then(|| wide(path))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// A sentence: what could not be done, and the system's reason.
fn because(context: &str, error: &Error) -> anyhow::Error {
    anyhow!("{context}: {}.", reason(error))
}

/// The system's message for an error, without its final full stop, or the
/// code when the system has no message for it.
fn reason(error: &Error) -> String {
    let message = error.message();
    let message = message.trim().trim_end_matches('.').trim_end();
    if message.is_empty() {
        format!("error 0x{:08X}", error.code().0)
    } else {
        message.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::COINIT_MULTITHREADED;

    /// A path in the temporary folder that does not exist.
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
        let opened = open(&path).unwrap_err().to_string();
        assert_eq!(opened, format!("Cannot open {path}: it no longer exists."));
        let revealed = reveal(&path).unwrap_err().to_string();
        assert_eq!(
            revealed,
            format!("Cannot show {path} in its folder: it no longer exists.")
        );
    }

    #[test]
    fn only_full_paths_are_acted_on() {
        for path in ["notes.txt", "C:notes.txt", "", "\\notes.txt"] {
            let error = open(path).unwrap_err().to_string();
            assert!(
                error.ends_with("it is not a full path."),
                "{path:?}: {error}"
            );
            let error = reveal(path).unwrap_err().to_string();
            assert!(
                error.ends_with("it is not a full path."),
                "{path:?}: {error}"
            );
        }
        let error = open("C:\\a\0b").unwrap_err().to_string();
        assert!(error.ends_with("contains a NUL character."), "{error}");
        let error = copy_path("C:\\a\0b").unwrap_err().to_string();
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
        // A customer-defined code the system has no message for.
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
            // Left entirely: the thread can now join the other apartment.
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

    /// Writes to the real clipboard: run by hand only.
    #[test]
    #[ignore = "replaces what is on the clipboard"]
    fn copy_path_puts_the_text_on_the_clipboard() {
        use windows::Win32::System::DataExchange::GetClipboardData;
        let path = "C:\\Users\\Public\\caf\u{e9}.txt";
        copy_path(path).unwrap();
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
}
