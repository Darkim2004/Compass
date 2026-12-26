use super::{ui_thread, window};
use crate::drag::{Outcome, Presses, Ticket};
use gdkx11::X11Display;
use gtk::gdk::{DragAction, DragContext, ModifierType};
use gtk::gio::Icon;
use gtk::glib::Propagation;
use gtk::prelude::*;
use gtk::{ApplicationWindow, TargetEntry, TargetFlags, TargetList};
use std::cell::RefCell;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use tauri::async_runtime::{channel, Receiver, Sender};

const URI_LIST: &str = "text/uri-list";
const PRIMARY_BUTTON: i32 = 1;
const AT_THE_POINTER: i32 = -1;

static PRESSES: LazyLock<Mutex<Presses>> = LazyLock::new(Mutex::default);

thread_local! {
    static CARRIED: RefCell<Option<Carried>> = const { RefCell::new(None) };
}

pub struct DragItem {
    pub uri: String,
    pub icon: Option<String>,
    pub is_text: bool,
}

struct Carried {
    uri: String,
    context: Option<DragContext>,
    answer: Sender<Outcome>,
    let_go: bool,
    refused: bool,
}

// Never held across a call into GTK, which calls back into this module.
fn presses() -> MutexGuard<'static, Presses> {
    PRESSES.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn install(bar: &ApplicationWindow) {
    bar.connect_drag_data_get(|_, _, data, _, _| {
        if let Some(uri) = carried(|carried| carried.uri.clone()) {
            data.set_uris(&[&uri]);
        }
    });
    bar.connect_drag_failed(|_, _, _| {
        carried(|carried| carried.refused = true);
        // Nothing to animate: the bar hides or the row says why.
        Propagation::Stop
    });
    let is_x11 = bar.display().is::<X11Display>();
    bar.connect_drag_end(move |_, context| {
        // GTK ends a drop that the target could not store like any other, and tells it only here.
        end(context, !is_x11 || context.drag_drop_succeeded());
    });
}

fn carried<T>(read: impl FnOnce(&mut Carried) -> T) -> Option<T> {
    CARRIED.with_borrow_mut(|slot| slot.as_mut().map(read))
}

pub fn admit(press: u64) -> Result<Option<Ticket>, String> {
    presses().admit(press)
}

pub fn cancel(press: u64) {
    presses().cancel(press);
}

pub fn invalidate() {
    presses().invalidate();
}

pub fn epoch() -> u64 {
    presses().epoch()
}

// For the UI thread. Once the button is up the target has the drop, and a target that takes the
// focus closes the bar as usual.
pub fn carrying() -> bool {
    carried(|carried| !carried.let_go).unwrap_or(false)
}

// Closes the bar, or the button came up before GTK listened for it: what is let go later is nobody's.
pub fn abandon() {
    let context = carried(|carried| carried.context.clone().filter(|_| !carried.let_go));
    if let Some(context) = context.flatten() {
        context.drag_cancel();
    }
}

// Dropping the answer tells its command that nothing was dragged.
pub fn start(ticket: Ticket, item: DragItem) -> Result<Option<Receiver<Outcome>>, String> {
    let (answer, outcome) = channel(1);
    ui_thread::later(move || begin(ticket, item, answer));
    Ok(Some(outcome))
}

fn begin(ticket: Ticket, item: DragItem, answer: Sender<Outcome>) {
    let Some(bar) = window::shown_bar().filter(is_pressed) else {
        return;
    };
    {
        let mut presses = presses();
        if !presses.is_current(ticket) {
            return;
        }
        presses.running = true;
    }
    CARRIED.set(Some(Carried {
        uri: item.uri,
        context: None,
        answer,
        let_go: false,
        refused: false,
    }));
    let targets = targets(item.is_text);
    let context = bar.drag_begin_with_coordinates(
        &targets,
        DragAction::COPY | DragAction::MOVE | DragAction::LINK,
        PRIMARY_BUTTON,
        None,
        AT_THE_POINTER,
        AT_THE_POINTER,
    );
    let Some(context) = context else {
        finish(Outcome::Failed("the desktop did not start it".into()));
        return;
    };
    context.connect_drop_performed(|_, _| {
        carried(|carried| carried.let_go = true);
    });
    carried(|carried| carried.context = Some(context.clone()));
    if let Some(icon) = item.icon.and_then(|icon| Icon::for_string(&icon).ok()) {
        context.drag_set_icon_gicon(&icon, 0, 0);
    }
    if !is_pressed(&bar) {
        abandon();
    }
}

// GTK offers a file to sandboxed programs too, by a service that takes only names that are text. For
// any other the target gets no answer from it, and never ends the drop.
fn targets(is_text: bool) -> TargetList {
    if !is_text {
        return TargetList::new(&[TargetEntry::new(URI_LIST, TargetFlags::empty(), 0)]);
    }
    let targets = TargetList::new(&[]);
    targets.add_uri_targets(0);
    targets
}

fn is_pressed(bar: &ApplicationWindow) -> bool {
    let pointer = bar.display().default_seat().and_then(|seat| seat.pointer());
    let held = bar.window().zip(pointer).map(|(window, pointer)| {
        let (_, _, _, held) = window.device_position(&pointer);
        held
    });
    held.is_some_and(|held| held.contains(ModifierType::BUTTON1_MASK))
}

// A target that asks for the source to be deleted is not obeyed: Compass deletes nothing.
fn end(context: &DragContext, was_stored: bool) {
    let refused = carried(|carried| carried.refused).unwrap_or(true);
    let taken = !refused && !context.selected_action().is_empty() && was_stored;
    finish(if taken {
        Outcome::Dropped
    } else {
        Outcome::Kept
    });
}

fn finish(outcome: Outcome) {
    let carried = CARRIED.take();
    presses().running = false;
    if let Some(carried) = carried {
        let _ = carried.answer.try_send(outcome);
    }
}
