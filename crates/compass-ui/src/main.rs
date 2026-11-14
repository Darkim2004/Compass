//! `compass-ui`: the launcher window. A resident, hidden window that a global
//! hotkey shows over the current monitor (plan.md, Step 2). Searching comes
//! with Step 3.

// No console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg_attr(not(windows), allow(dead_code))]
mod settings;
#[cfg(windows)]
mod shell;

#[cfg(windows)]
fn main() {
    shell::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("compass-ui: the launcher runs on Windows only for now");
    std::process::exit(1);
}
