#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
mod actions;
#[cfg_attr(not(windows), allow(dead_code))]
mod answer;
#[cfg_attr(not(windows), allow(dead_code))]
mod appearance;
#[cfg(all(test, windows))]
mod bindings;
#[cfg_attr(not(windows), allow(dead_code))]
mod calc;
#[cfg_attr(not(windows), allow(dead_code))]
mod catalog;
#[cfg_attr(not(windows), allow(dead_code))]
mod completion;
#[cfg_attr(not(windows), allow(dead_code))]
mod currency;
#[cfg(windows)]
mod drag;
#[cfg(windows)]
mod drive_names;
#[cfg(windows)]
mod event_bell;
#[cfg(windows)]
mod fade;
#[cfg_attr(not(windows), allow(dead_code))]
mod folders;
#[cfg_attr(not(windows), allow(dead_code))]
mod frecency;
#[cfg_attr(not(windows), allow(dead_code))]
mod history;
#[cfg_attr(not(windows), allow(dead_code))]
mod index_status;
#[cfg_attr(not(windows), allow(dead_code))]
mod json_file;
#[cfg_attr(not(windows), allow(dead_code))]
mod layout;
#[cfg_attr(not(windows), allow(dead_code))]
mod opened;
#[cfg_attr(not(windows), allow(dead_code))]
mod query_syntax;
#[cfg(windows)]
mod rates;
#[cfg(windows)]
mod resize;
#[cfg_attr(not(windows), allow(dead_code))]
mod search;
#[cfg_attr(not(windows), allow(dead_code))]
mod season;
#[cfg_attr(not(windows), allow(dead_code))]
mod settings;
#[cfg(windows)]
mod shell;
#[cfg(windows)]
mod shell_icon;
#[cfg_attr(not(windows), allow(dead_code))]
mod units;
#[cfg(windows)]
mod update;
#[cfg_attr(not(windows), allow(dead_code))]
mod windows_settings;

#[cfg(windows)]
fn main() {
    shell::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("compass-ui: the launcher runs on Windows only for now");
    std::process::exit(1);
}
