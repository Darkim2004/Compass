use super::ui_thread;
use super::window::{
    blur_height, composited_changed, cut_window, page_zoom, shown_part, x11_window,
};
use crate::shell;
use gtk::gdk::{self, Atom, ChangeData, PropMode, Rectangle, Screen};
use gtk::prelude::*;
use gtk::ApplicationWindow;
use std::cell::Cell;
use std::ffi::c_ulong;
use tauri::AppHandle;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ChangeWindowAttributesAux, ConnectionExt, EventMask};
use x11rb::protocol::Event;

// On a window, where to blur behind it. On the root window, that the effect which does so is on.
const PROPERTY: &str = "_KDE_NET_WM_BLUR_BEHIND_REGION";

// That of `own-corners` in theme.css.
const CORNER_RADIUS: f64 = 10.0;

thread_local! {
    static ANNOUNCED: Cell<bool> = const { Cell::new(false) };
}

// It says nothing where no effect reads it, and an effect that comes later finds it.
pub fn ask_for(bar: &ApplicationWindow) {
    bar.realize();
    fit(bar);
    bar.connect_size_allocate(|_, _| cut_window());
    bar.connect_scale_factor_notify(|_| cut_window());
    if let Some(screen) = Screen::default() {
        screen.connect_resolution_notify(|_| cut_window());
    }
}

pub fn fit(bar: &ApplicationWindow) {
    let Some(own) = x11_window(bar) else {
        return;
    };
    let scale = bar.scale_factor();
    let whole = Rectangle::new(0, 0, bar.allocated_width(), bar.allocated_height());
    let part = blur_height()
        .map_or(whole, |height| shown_part(bar, height))
        .intersect(&whole);
    // A region of no size would be taken for the whole window.
    let Some(part) = part else {
        gdk::property_delete(own.upcast_ref(), &Atom::intern(PROPERTY));
        return;
    };
    let pixels = |length: i32| (length * scale).unsigned_abs();
    let region = rounded(
        (pixels(part.x()), pixels(part.y())),
        (pixels(part.width()), pixels(part.height())),
        CORNER_RADIUS * page_zoom() * f64::from(scale),
    );
    gdk::property_change(
        own.upcast_ref(),
        &Atom::intern(PROPERTY),
        &Atom::intern("CARDINAL"),
        32,
        PropMode::Replace,
        ChangeData::ULongs(&region),
    );
}

// One rectangle inside the other, a row of the corners apart: some versions of the effect round
// each to whole units of their own, which would leave gaps between rectangles side by side.
fn rounded((x, y): (u32, u32), (width, height): (u32, u32), radius: f64) -> Vec<c_ulong> {
    let radius = radius.min(f64::from(width.min(height)) / 2.0);
    let rows = radius.ceil().max(1.0) as u32;
    (0..rows)
        .flat_map(|top| {
            let from_centre = (radius - f64::from(top) - 0.5).max(0.0);
            let across = (radius * radius - from_centre * from_centre).sqrt();
            let left = (radius - across).round() as u32;
            [x + left, y + top, width - 2 * left, height - 2 * top]
        })
        .map(c_ulong::from)
        .collect()
}

pub fn watch(app: &AppHandle) {
    if let Some(screen) = Screen::default() {
        let app = app.clone();
        screen.connect_composited_changed(move |_| {
            composited_changed();
            tell_page(&app);
        });
    }
    let app = app.clone();
    let tell = move |is_announced| {
        let app = app.clone();
        ui_thread::later(move || {
            ANNOUNCED.set(is_announced);
            tell_page(&app);
        });
    };
    let started = std::thread::Builder::new()
        .name("compass-blur".to_owned())
        .spawn(move || {
            if let Err(error) = follow(&tell) {
                compass_log::warn(&format!("window: the bar stays opaque: {error:#}"));
                tell(false);
            }
        });
    if let Err(error) = started {
        compass_log::warn(&format!("window: the bar stays opaque: {error}"));
    }
}

fn tell_page(app: &AppHandle) {
    let is_composited = Screen::default().is_some_and(|screen| screen.is_composited());
    shell::set_backdrop(app, is_composited && ANNOUNCED.get());
}

fn follow(tell: &impl Fn(bool)) -> anyhow::Result<()> {
    let (server, screen) = x11rb::connect(None)?;
    let root = server.setup().roots[screen].root;
    let property = server
        .intern_atom(false, PROPERTY.as_bytes())?
        .reply()?
        .atom;
    // Before the first look, so that no change is lost between the two.
    let changes = ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE);
    server.change_window_attributes(root, &changes)?.check()?;
    loop {
        let announced = server
            .get_property(false, root, property, AtomEnum::ANY, 0, 0)?
            .reply()?;
        tell(announced.type_ != x11rb::NONE);
        while !matches!(server.wait_for_event()?, Event::PropertyNotify(change) if change.atom == property)
        {
        }
    }
}

#[cfg(test)]
mod tests;
