use super::actions::ItemList;
use super::event_bell::EventBell;
use crate::{catalog, windows_settings};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use tauri::async_runtime::{channel, Receiver, Sender};
use windows::core::{w, Interface};
use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{OleInitialize, ReleaseStgMedium};
use windows::Win32::UI::Shell::{BHID_DataObject, IShellItem, SHCreateItemFromIDList};
use windows_sys::Win32::Foundation::{DRAGDROP_S_CANCEL, HWND};
use windows_sys::Win32::System::Ole::{DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE};
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardState, SetKeyboardState, VK_CONTROL, VK_LBUTTON, VK_MENU,
    VK_RBUTTON, VK_SHIFT,
};
use windows_sys::Win32::UI::Shell::SHDoDragDrop;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId, GA_ROOT,
    SM_SWAPBUTTON,
};

const ALLOWED: u32 = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
const UNAVAILABLE: &str = "Dragging isn't available in this window.";
const BUSY: &str = "Wait for the current drop to finish.";

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Dropped,
    Kept,
    Failed(i32),
}

#[derive(Clone, Copy, Debug)]
pub struct Ticket {
    press: u64,
    epoch: u64,
}

impl Ticket {
    pub fn epoch(self) -> u64 {
        self.epoch
    }
}

struct Pending {
    ticket: Ticket,
    item: ItemList,
    answer: Sender<Outcome>,
}

#[derive(Default)]
struct Drags {
    bell: Option<Arc<EventBell>>,
    running: bool,
    latest: u64,
    cancelled: u64,
    epoch: u64,
    pending: Option<Pending>,
}

impl Drags {
    // None for a press that was superseded or cancelled: nothing to say.
    fn admit(&mut self, press: u64) -> Result<Option<Ticket>, &'static str> {
        if press <= self.latest || press <= self.cancelled {
            return Ok(None);
        }
        // Seen even when refused, so that it cannot start once the drop ends.
        self.latest = press;
        if self.running {
            return Err(BUSY);
        }
        self.pending = None;
        Ok(Some(Ticket {
            press,
            epoch: self.epoch,
        }))
    }

    // A cancellation can arrive before the drag it is for.
    fn cancel(&mut self, press: u64) {
        self.cancelled = self.cancelled.max(press);
    }

    fn is_current(&self, ticket: Ticket) -> bool {
        !self.running
            && ticket.press == self.latest
            && ticket.press > self.cancelled
            && ticket.epoch == self.epoch
    }
}

static DRAGS: LazyLock<Mutex<Drags>> = LazyLock::new(Mutex::default);

// Never held across a call into OLE, which pumps messages back into this module.
fn drags() -> MutexGuard<'static, Drags> {
    DRAGS.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn install(window: HWND) -> Result<(), String> {
    let bell = Arc::new(EventBell::new()?);
    let (ready, started) = sync_channel(1);
    // SAFETY: the launcher's window; no process ID is asked for.
    let window_thread = unsafe { GetWindowThreadProcessId(window, std::ptr::null_mut()) };
    let window = window as isize;
    std::thread::Builder::new()
        .name("compass-drag".into())
        .spawn(move || serve(bell, window as HWND, window_thread, &ready))
        .map_err(|error| error.to_string())?;
    started
        .recv()
        .map_err(|_| "the drag thread did not start".to_string())?
}

// A thread of its own: a target that is slow to take a drop blocks only this
// one. It stays, since a target may read the data object after the loop.
fn serve(
    bell: Arc<EventBell>,
    window: HWND,
    window_thread: u32,
    ready: &SyncSender<Result<(), String>>,
) {
    // SAFETY: no reserved pointer; this thread lives as long as the process.
    if let Err(error) = unsafe { OleInitialize(None) } {
        let _ = ready.send(Err(error.to_string()));
        return;
    }
    drags().bell = Some(bell.clone());
    let _ = ready.send(Ok(()));
    while bell.pump_until_signalled() {
        run(window, window_thread);
    }
    let mut drags = drags();
    drags.bell = None;
    drags.pending = None;
}

pub fn draggable(path: &str) -> bool {
    !catalog::is_app(path) && windows_settings::id_of(path).is_none()
}

pub fn admit(press: u64) -> Result<Option<Ticket>, String> {
    let mut drags = drags();
    if drags.bell.is_none() {
        return Err(UNAVAILABLE.into());
    }
    drags.admit(press).map_err(String::from)
}

pub fn cancel(press: u64) {
    drags().cancel(press);
}

pub fn invalidate() {
    drags().epoch += 1;
}

pub fn epoch() -> u64 {
    drags().epoch
}

// Once the button is up the target has the drop, and a target that takes the
// foreground hides the window as usual.
pub fn carrying() -> bool {
    drags().running && held(VK_LBUTTON)
}

pub fn start(ticket: Ticket, item: ItemList) -> Result<Option<Receiver<Outcome>>, String> {
    let (answer, outcome) = channel(1);
    let mut drags = drags();
    let Some(bell) = drags.bell.clone() else {
        return Err(UNAVAILABLE.into());
    };
    if !drags.is_current(ticket) {
        return Ok(None);
    }
    drags.pending = Some(Pending {
        ticket,
        item,
        answer,
    });
    if !bell.signal() {
        drags.pending = None;
        return Err("The drag could not be started.".into());
    }
    Ok(Some(outcome))
}

fn run(window: HWND, window_thread: u32) {
    let Some(pending) = drags().pending.take() else {
        return;
    };
    // Binding can take a while: before the input is joined and before the checks.
    let prepared = data_object(&pending.item)
        .and_then(|data| JoinedInput::join(window_thread).map(|input| (data, input)));
    {
        let mut drags = drags();
        // Dropping `pending` answers its command that nothing was dragged.
        if !drags.is_current(pending.ticket) || !held(VK_LBUTTON) || !in_foreground(window) {
            return;
        }
        drags.running = true;
    }
    let answer = match prepared {
        Ok((data, _input)) => perform(&data),
        Err(error) => Outcome::Failed(error.code().0),
    };
    drags().running = false;
    let _ = pending.answer.try_send(answer);
}

// The drag loop reads the buttons from its own thread's input state, which
// never saw the press: it shares the window's, and writes back what is held.
struct JoinedInput {
    thread: u32,
    window_thread: u32,
}

impl JoinedInput {
    fn join(window_thread: u32) -> windows::core::Result<Self> {
        // SAFETY: no pointers.
        let thread = unsafe { GetCurrentThreadId() };
        // SAFETY: no pointers; undone when the value is dropped.
        if unsafe { AttachThreadInput(thread, window_thread, 1) } == 0 {
            return Err(windows::core::Error::from_thread());
        }
        let joined = Self {
            thread,
            window_thread,
        };
        // Attaching resets the key state.
        write_held_keys()?;
        Ok(joined)
    }
}

impl Drop for JoinedInput {
    fn drop(&mut self) {
        // SAFETY: no pointers; the pair attached in `join`.
        unsafe { AttachThreadInput(self.thread, self.window_thread, 0) };
    }
}

fn write_held_keys() -> windows::core::Result<()> {
    let mut state = [0u8; 256];
    // SAFETY: `state` has the 256 entries both calls take.
    if unsafe { GetKeyboardState(state.as_mut_ptr()) } == 0 {
        return Err(windows::core::Error::from_thread());
    }
    for key in [VK_LBUTTON, VK_RBUTTON, VK_SHIFT, VK_CONTROL, VK_MENU] {
        let down = if held(key) { 0x80 } else { 0 };
        let entry = &mut state[usize::from(key)];
        *entry = (*entry & !0x80) | down;
    }
    // SAFETY: as above.
    if unsafe { SetKeyboardState(state.as_ptr()) } == 0 {
        return Err(windows::core::Error::from_thread());
    }
    Ok(())
}

pub fn in_foreground(window: HWND) -> bool {
    // SAFETY: no pointers; a null foreground window has a null root.
    unsafe {
        let foreground = GetForegroundWindow();
        foreground == window || GetAncestor(foreground, GA_ROOT) == window
    }
}

// `GetAsyncKeyState` reads the physical buttons; `key` is the logical one.
fn held(key: u16) -> bool {
    // SAFETY: no pointers.
    unsafe {
        let swapped = GetSystemMetrics(SM_SWAPBUTTON) != 0;
        let physical = match key {
            VK_LBUTTON if swapped => VK_RBUTTON,
            VK_RBUTTON if swapped => VK_LBUTTON,
            key => key,
        };
        GetAsyncKeyState(i32::from(physical)) < 0
    }
}

fn perform(data: &IDataObject) -> Outcome {
    let mut effect = 0;
    // SAFETY: a live data object; with no window and no drop source the Shell
    // provides the drag image and the source.
    let result = unsafe {
        SHDoDragDrop(
            std::ptr::null_mut(),
            data.as_raw(),
            std::ptr::null_mut(),
            ALLOWED,
            &mut effect,
        )
    };
    outcome(result, effect, logical_effect(data))
}

// A target that moves the file itself answers no effect and records the move here.
fn outcome(result: i32, effect: u32, logical: u32) -> Outcome {
    if result < 0 {
        Outcome::Failed(result)
    } else if result != DRAGDROP_S_CANCEL && (effect | logical) & ALLOWED != 0 {
        Outcome::Dropped
    } else {
        Outcome::Kept
    }
}

fn data_object(item: &ItemList) -> windows::core::Result<IDataObject> {
    // SAFETY: the list is a live absolute item ID list.
    let item: IShellItem = unsafe { SHCreateItemFromIDList(item.as_ptr()) }?;
    // SAFETY: a live shell item and no bind context.
    unsafe { item.BindToHandler(None, &BHID_DataObject) }
}

fn logical_effect(data: &IDataObject) -> u32 {
    // SAFETY: a NUL-terminated UTF-16 string.
    let format = unsafe { RegisterClipboardFormatW(w!("Logical Performed DropEffect")) };
    let request = FORMATETC {
        cfFormat: format as u16,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    // SAFETY: `request` outlives the call; the medium returned is released below.
    let Ok(mut medium) = (unsafe { data.GetData(&request) }) else {
        return 0;
    };
    let mut effect = 0;
    // SAFETY: the medium was asked as TYMED_HGLOBAL; the block is read only
    // when it holds a whole DWORD, and only while locked.
    unsafe {
        let memory = medium.u.hGlobal;
        if GlobalSize(memory) >= std::mem::size_of::<u32>() {
            let value = GlobalLock(memory).cast::<u32>();
            if !value.is_null() {
                effect = value.read_unaligned();
                let _ = GlobalUnlock(memory);
            }
        }
        ReleaseStgMedium(&mut medium);
    }
    effect
}

#[cfg(test)]
mod tests;
