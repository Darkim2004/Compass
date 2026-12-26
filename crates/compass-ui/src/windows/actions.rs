use crate::catalog;
use crate::shell::Showing;
use crate::windows_settings::{Destination, WindowsSetting};
use anyhow::{anyhow, bail, Result};
use compass_core::native;
use std::io;
use std::marker::PhantomData;
use std::path::Path;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use tauri::AppHandle;
use tauri_plugin_opener::OpenerExt;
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
    ILFree, ILGetSize, IShellItem, SHGetIDListFromObject, SHOpenFolderAndSelectItems,
    SHParseDisplayName, ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_IDLIST, SEE_MASK_NOASYNC,
    SE_ERR_NOASSOC, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const SETTINGS_APP: &str = "shell:AppsFolder\\windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel";

const CLIPBOARD_ATTEMPTS: u32 = 10;
const CLIPBOARD_RETRY: Duration = Duration::from_millis(10);

pub fn open(path: &str, _showing: Showing) -> Result<()> {
    if let Some(launch_name) = catalog::launch_name(path) {
        return open_app(path, launch_name);
    }
    let context = format!("Cannot open {}", native::shown(path));
    let item = full_path(path, &context)?;
    ensure_usable(path, &context)?;
    let directory = working_directory(path).map(|folder| wide(&folder.to_string_lossy()));
    let directory = directory
        .as_ref()
        .map_or(PCWSTR::null(), |folder| PCWSTR(folder.as_ptr()));
    let _apartment = Apartment::enter().map_err(|error| because(&context, &error))?;
    // NOASYNC: this thread may end once the call returns. NO_UI: a failure must
    // come back here for the error row, not as a system dialog.
    let result = match execute(
        &item,
        PCWSTR::null(),
        directory,
        PCWSTR::null(),
        SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
    ) {
        Err(failure) if failure.is_no_association() => execute(
            &item,
            PCWSTR::null(),
            directory,
            w!("openas"),
            SEE_MASK_NOASYNC,
        ),
        other => other,
    };
    match result {
        Ok(()) => Ok(()),
        Err(failure) if failure.error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => Ok(()),
        Err(failure) => Err(because(&context, &failure.error)),
    }
}

fn open_app(path: &str, launch_name: &str) -> Result<()> {
    let context = format!("Cannot start {launch_name}");
    if path.contains('\0') {
        bail!("{context}: the name contains a NUL character.");
    }
    let _apartment = Apartment::enter().map_err(|error| because(&context, &error))?;
    match execute(
        &wide(path),
        PCWSTR::null(),
        PCWSTR::null(),
        PCWSTR::null(),
        SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
    ) {
        Ok(()) => Ok(()),
        Err(failure) if failure.error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => Ok(()),
        Err(failure) => Err(because(&context, &failure.error)),
    }
}

pub fn open_file(app: &AppHandle, file: &Path) -> Result<()> {
    Ok(app
        .opener()
        .open_path(file.to_string_lossy(), None::<&str>)?)
}

pub fn open_setting(setting: &WindowsSetting, _showing: Showing) -> Result<()> {
    match &setting.destination {
        Destination::Settings(_) => open_page(&setting.requests()),
        Destination::ControlPanel { item, .. } => open_item(&setting.names[0], item),
    }
}

fn open_page(requests: &[String]) -> Result<()> {
    static OPENING: Mutex<()> = Mutex::new(());
    let context = "Cannot open Windows Settings";
    let _one_at_a_time = OPENING.lock().unwrap_or_else(PoisonError::into_inner);
    let _apartment = Apartment::enter().map_err(|error| because(context, &error))?;
    let app = wide(SETTINGS_APP);
    for request in requests {
        execute(
            &app,
            PCWSTR(wide(request).as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        )
        .map_err(|failure| because(context, &failure.error))?;
    }
    Ok(())
}

fn open_item(name: &str, item: &[u8]) -> Result<()> {
    let context = format!("Cannot open {name}");
    if !is_item_list(item) {
        bail!("{context}: Windows gave no valid location for it.");
    }
    let _apartment = Apartment::enter().map_err(|error| because(&context, &error))?;
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_IDLIST | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpIDList: item.as_ptr().cast_mut().cast(),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` carries its own size; the list is well formed (checked
    // above), only read, and outlives the call, which NOASYNC makes finish
    // with it before it returns.
    match unsafe { ShellExecuteExW(&mut info) } {
        Err(error) if error.code() != HRESULT::from_win32(ERROR_CANCELLED.0) => {
            Err(because(&context, &error))
        }
        _ => Ok(()),
    }
}

pub fn reveal(path: &str, _showing: Showing) -> Result<()> {
    let context = format!("Cannot show {} in its folder", native::shown(path));
    let item = full_path(path, &context)?;
    ensure_usable(path, &context)?;
    let _apartment = Apartment::enter().map_err(|error| because(&context, &error))?;
    let list = ItemList::parse(&item).map_err(|error| because(&context, &error))?;
    // SAFETY: `list` is the absolute item ID list of the item, alive until
    // it is dropped after the call. With no child items the function selects
    // that item in its parent folder.
    unsafe { SHOpenFolderAndSelectItems(list.0, None, 0) }
        .map_err(|error| because(&context, &error))
}

pub(crate) fn drag_item(path: &str) -> Result<ItemList> {
    let context = format!("Cannot drag {}", native::shown(path));
    let item = full_path(path, &context)?;
    ensure_usable(path, &context)?;
    let _apartment = Apartment::enter().map_err(|error| because(&context, &error))?;
    ItemList::parse(&item).map_err(|error| because(&context, &error))
}

pub fn copy_text(text: &str) -> Result<()> {
    let context = format!("Cannot copy {} to the clipboard", native::shown(text));
    let Some(wide_text) = clipboard_text(text) else {
        bail!("{context}: it contains a NUL character.");
    };
    // Built before the clipboard is emptied, so a failure keeps what the user had on it.
    let memory = GlobalText::new(&wide_text).map_err(|error| because(&context, &error))?;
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

pub struct Apartment {
    initialised: bool,
    _thread_bound: PhantomData<*const ()>,
}

impl Apartment {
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

struct ExecuteFailure {
    error: Error,
    instance: usize,
}

impl ExecuteFailure {
    fn is_no_association(&self) -> bool {
        self.error.code() == HRESULT::from_win32(ERROR_NO_ASSOCIATION.0)
            || self.instance == SE_ERR_NOASSOC as usize
    }
}

fn execute(
    file: &[u16],
    parameters: PCWSTR,
    directory: PCWSTR,
    verb: PCWSTR,
    mask: u32,
) -> std::result::Result<(), ExecuteFailure> {
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: mask,
        lpVerb: verb,
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: parameters,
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

pub(crate) struct ItemList(*mut ITEMIDLIST);

// SAFETY: an item ID list is plain task memory with no tie to a thread.
unsafe impl Send for ItemList {}

impl ItemList {
    pub(crate) fn as_ptr(&self) -> *const ITEMIDLIST {
        self.0
    }

    pub(crate) fn of(item: &IShellItem) -> windows::core::Result<Self> {
        // SAFETY: a live interface; the list returned is this value's to free.
        unsafe { SHGetIDListFromObject(item) }.map(Self)
    }

    pub(crate) fn to_bytes(&self) -> Vec<u8> {
        // SAFETY: a well-formed list of the Shell, whose size `ILGetSize` counts.
        unsafe {
            let size = ILGetSize(Some(self.0.cast_const())) as usize;
            std::slice::from_raw_parts(self.0.cast::<u8>(), size).to_vec()
        }
    }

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

pub(crate) fn is_item_list(mut bytes: &[u8]) -> bool {
    while let Some((size, _)) = bytes.split_first_chunk::<2>() {
        let size = usize::from(u16::from_le_bytes(*size));
        if size == 0 {
            return true;
        }
        match bytes.get(size..) {
            Some(rest) if size >= 2 => bytes = rest,
            _ => return false,
        }
    }
    false
}

impl Drop for ItemList {
    fn drop(&mut self) {
        // SAFETY: the list came from the Shell and is freed once.
        unsafe { ILFree(Some(self.0.cast_const())) };
    }
}

struct Clipboard;

impl Clipboard {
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

struct GlobalText(HGLOBAL);

impl GlobalText {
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
            let _ = GlobalUnlock(memory.0);
        }
        Ok(memory)
    }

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

fn full_path(path: &str, context: &str) -> Result<Vec<u16>> {
    if path.contains('\0') {
        bail!("{context}: the path contains a NUL character.");
    }
    if !Path::new(path).is_absolute() {
        bail!("{context}: it is not a full path.");
    }
    Ok(wide(path))
}

fn is_misread(path: &str) -> bool {
    let path = Path::new(path);
    let kept = std::path::absolute(path).is_ok_and(|read| read.file_name() == path.file_name());
    !kept
        || path.ancestors().any(|item| {
            let Some(name) = item.file_name().map(|name| name.to_string_lossy()) else {
                return false;
            };
            let twin = item.with_file_name(name.trim_end_matches(['.', ' ']));
            name.ends_with('.')
                || (name.ends_with(' ')
                    && (item == path || native::path(&twin).try_exists().unwrap_or(true)))
        })
}

fn ensure_usable(path: &str, context: &str) -> Result<()> {
    if is_misread(path) {
        bail!(
            "{context}: Windows may take this path for another, as a name in it ends in a dot \
             or a space or is reserved."
        );
    }
    match std::fs::symlink_metadata(native::path(Path::new(path))) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            bail!("{context}: it no longer exists.")
        }
        _ => Ok(()),
    }
}

fn working_directory(path: &str) -> Option<&Path> {
    Path::new(path).parent()
}

fn clipboard_text(text: &str) -> Option<Vec<u16>> {
    (!text.contains('\0')).then(|| wide(text))
}

fn wide(text: &str) -> Vec<u16> {
    let mut units = native::units(text);
    units.push(0);
    units
}

fn because(context: &str, error: &Error) -> anyhow::Error {
    anyhow!("{context}: {}.", reason(error))
}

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
mod tests;
