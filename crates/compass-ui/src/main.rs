#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg_attr(not(window), allow(dead_code))]
mod answer;
#[cfg_attr(not(window), allow(dead_code))]
mod appearance;
#[cfg(test)]
mod bindings;
#[cfg_attr(not(window), allow(dead_code))]
mod calc;
#[cfg_attr(not(window), allow(dead_code))]
mod catalog;
#[cfg_attr(not(window), allow(dead_code))]
mod completion;
#[cfg_attr(not(window), allow(dead_code))]
mod currency;
#[cfg(window)]
mod drag;
#[cfg_attr(not(window), allow(dead_code))]
mod folders;
#[cfg_attr(not(window), allow(dead_code))]
mod frecency;
#[cfg_attr(not(window), allow(dead_code))]
mod history;
#[cfg(window)]
mod http;
#[cfg_attr(not(window), allow(dead_code))]
mod index_status;
#[cfg_attr(not(window), allow(dead_code))]
mod json_file;
#[cfg_attr(not(window), allow(dead_code))]
mod layout;
#[cfg(all(window, not(windows)))]
mod linux;
#[cfg_attr(not(window), allow(dead_code))]
mod opened;
#[cfg_attr(not(window), allow(dead_code))]
mod query_syntax;
#[cfg(window)]
mod rates;
#[cfg_attr(not(window), allow(dead_code))]
mod search;
#[cfg_attr(not(window), allow(dead_code))]
mod season;
#[cfg_attr(not(window), allow(dead_code))]
mod settings;
#[cfg(window)]
mod shell;
#[cfg(window)]
mod shell_icon;
#[cfg_attr(not(window), allow(dead_code))]
mod units;
#[cfg_attr(not(windows), allow(dead_code))]
mod update;
#[cfg(windows)]
mod windows;
#[cfg_attr(not(windows), allow(dead_code))]
mod windows_settings;

#[cfg(all(window, not(windows)))]
use self::linux as platform;
#[cfg(windows)]
use self::windows as platform;

#[cfg(window)]
fn main() {
    shell::run();
}

#[cfg(not(window))]
fn main() {
    eprintln!("compass-ui: built without its window; build it with `--features launcher`");
    std::process::exit(1);
}
