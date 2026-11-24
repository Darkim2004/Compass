//! `compass-ui`: the launcher window. A resident, hidden window that a global
//! hotkey shows over the current monitor; what is typed is searched through
//! the Compass service, and a result can be opened, shown in its folder or
//! copied as a path.

// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
mod actions;
#[cfg_attr(not(windows), allow(dead_code))]
mod catalog;
#[cfg_attr(not(windows), allow(dead_code))]
mod completion;
#[cfg_attr(not(windows), allow(dead_code))]
mod folders;
#[cfg_attr(not(windows), allow(dead_code))]
mod frecency;
#[cfg_attr(not(windows), allow(dead_code))]
mod history;
#[cfg_attr(not(windows), allow(dead_code))]
mod layout;
#[cfg_attr(not(windows), allow(dead_code))]
mod query_syntax;
#[cfg(windows)]
mod resize;
#[cfg_attr(not(windows), allow(dead_code))]
mod search;
#[cfg_attr(not(windows), allow(dead_code))]
mod settings;
#[cfg(windows)]
mod shell;
#[cfg(windows)]
mod shell_icon;
#[cfg(windows)]
mod update;

#[cfg(windows)]
fn main() {
    shell::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("compass-ui: the launcher runs on Windows only for now");
    std::process::exit(1);
}
