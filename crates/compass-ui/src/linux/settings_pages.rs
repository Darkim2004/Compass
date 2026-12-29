use super::window::is_plasma;
use super::{kde_modules, ui_thread};
use crate::windows_settings::{Destination, WindowsSetting, WindowsSettings};
use gtk::gio::{prelude::*, AppInfo, AppInfoMonitor, DesktopAppInfo};
use gtk::glib;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver};
use std::sync::{Arc, Mutex, PoisonError};

// The desktop's settings, which open one page when they are given its name.
const OF_GNOME: &[&str] = &["gnome-control-center"];
const OF_KDE: &[&str] = &[
    "systemsettings",
    "systemsettings5",
    "kcmshell5",
    "kcmshell6",
];
// Plasma 5 has the words there, Plasma 6 only in its modules.
const KDE_WORDS: &str = "X-KDE-Keywords";

#[derive(Default)]
pub struct Loaded {
    started: AtomicBool,
    settings: Mutex<Arc<WindowsSettings>>,
}

impl Loaded {
    pub fn start(self: &Arc<Self>) {
        if self.started.swap(true, Ordering::Relaxed) {
            return;
        }
        // One place: a change that comes while another waits is read with it.
        let (changed, changes) = sync_channel(1);
        let _ = changed.try_send(());
        let loaded = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("compass-settings-pages".into())
            .spawn(move || loaded.follow(&changes));
        if let Err(error) = spawned {
            compass_log::warn(&format!(
                "the desktop's settings pages cannot be listed: {error}"
            ));
            return;
        }
        ui_thread::later(move || {
            let monitor = AppInfoMonitor::get();
            monitor.connect_changed(move |_| {
                let _ = changed.try_send(());
            });
            // It speaks for as long as it lives, and the launcher needs it until it ends.
            std::mem::forget(monitor);
        });
    }

    fn follow(&self, changes: &Receiver<()>) {
        while changes.recv().is_ok() {
            let settings = WindowsSettings { all: list() };
            compass_log::info(&format!(
                "{} pages of the desktop's settings listed",
                settings.all.len()
            ));
            *self.settings.lock().unwrap_or_else(PoisonError::into_inner) = Arc::new(settings);
        }
    }

    pub fn current(&self) -> Arc<WindowsSettings> {
        Arc::clone(&self.settings.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

pub fn symbols_file() -> Option<PathBuf> {
    None
}

// What the desktop shows in its menu is an application already.
fn list() -> Vec<WindowsSetting> {
    AppInfo::all()
        .into_iter()
        .filter_map(|app| app.downcast::<DesktopAppInfo>().ok())
        .filter(is_page)
        .filter_map(|entry| page(&entry))
        .collect()
}

// Started by its D-Bus name, a program is not told which page.
pub fn is_page(entry: &DesktopAppInfo) -> bool {
    let programs = programs_of(&desktop());
    !entry.should_show()
        && entry.shows_in(None)
        && !entry.boolean("DBusActivatable")
        && entry
            .commandline()
            .is_some_and(|command| opens_a_page(&command, programs))
}

fn desktop() -> String {
    std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default()
}

// KDE's entries do not say that they are KDE's, and show in every desktop where it is installed.
fn programs_of(desktop: &str) -> &'static [&'static str] {
    if is_plasma(desktop) {
        OF_KDE
    } else {
        OF_GNOME
    }
}

fn page(entry: &DesktopAppInfo) -> Option<WindowsSetting> {
    let mut words: Vec<String> = entry.keywords().into_iter().map(Into::into).collect();
    if let Some(more) = entry.locale_string(KDE_WORDS) {
        words.extend(separated(&more));
    }
    if is_plasma(&desktop()) {
        let arguments = entry.commandline().map(|command| arguments(&command));
        let more = kde_modules::words(&arguments.unwrap_or_default());
        words.extend(more.iter().flat_map(|more| separated(more)));
    }
    words.retain(|word| !word.is_empty());
    Some(WindowsSetting {
        id: entry.id()?.into(),
        destination: Destination::DesktopEntry,
        names: vec![entry.name().into()],
        words,
        symbol: None,
        page_name: None,
    })
}

fn separated(words: &str) -> impl Iterator<Item = String> + '_ {
    words.split(',').map(|word| word.trim().to_owned())
}

fn opens_a_page(command: &Path, programs: &[&str]) -> bool {
    let words = glib::shell_parse_argv(command).unwrap_or_default();
    let Some((program, arguments)) = words.split_first() else {
        return false;
    };
    let program = Path::new(program).file_name();
    let is_known = programs.iter().any(|known| program == Some(known.as_ref()));
    let is_page = |word: &OsString| !word.to_string_lossy().starts_with(['-', '%']);
    is_known && arguments.iter().any(is_page)
}

fn arguments(command: &Path) -> Vec<OsString> {
    let words = glib::shell_parse_argv(command).unwrap_or_default();
    words.into_iter().skip(1).collect()
}

#[cfg(test)]
mod tests;
