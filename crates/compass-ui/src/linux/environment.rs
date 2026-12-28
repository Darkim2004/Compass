use gtk::gio::{prelude::*, AppLaunchContext};
use std::env;
use std::ffi::OsString;
use std::sync::OnceLock;

// Plasma sets it for every program. With it GDK knows of no pointer, and the page never hovers.
const CORE_EVENTS: &str = "GDK_CORE_DEVICE_EVENTS";

static CORE_EVENTS_WERE: OnceLock<OsString> = OnceLock::new();

// Before GTK starts and before there is a second thread.
pub fn prepare() {
    if let Some(value) = env::var_os(CORE_EVENTS) {
        env::remove_var(CORE_EVENTS);
        let _ = CORE_EVENTS_WERE.set(value);
    }
}

pub fn give_to_launched(context: &impl IsA<AppLaunchContext>) {
    if let Some(value) = CORE_EVENTS_WERE.get() {
        context.setenv(CORE_EVENTS, value);
    }
}

#[cfg(test)]
mod tests;
