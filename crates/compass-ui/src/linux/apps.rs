use crate::catalog::{App, Catalog, CatalogHandle};
use compass_core::{native, path_identity_key};
use gtk::gio::{self, prelude::*, DesktopAppInfo};
use gtk::glib;
use std::path::Path;

// A program that only runs another one says nothing about the application.
const RUNNERS: &[&str] = &[
    "bash", "bwrap", "dash", "env", "flatpak", "gjs", "java", "node", "perl", "pkexec", "python",
    "python3", "ruby", "sh", "snap", "sudo", "wine",
];

pub fn build_now() -> Catalog {
    let apps = gio::AppInfo::all()
        .into_iter()
        .filter_map(|app| app.downcast::<DesktopAppInfo>().ok())
        .filter(|entry| entry.should_show())
        .filter_map(|entry| app(&entry))
        .collect();
    Catalog::new(apps, Vec::new())
}

// The monitor speaks on the thread that made it, which is the UI thread here.
pub fn follow_changes(catalog: &CatalogHandle) -> std::io::Result<()> {
    let monitor = gio::AppInfoMonitor::get();
    let changed = catalog.clone();
    monitor.connect_changed(move |_| changed.rebuild());
    // It speaks for as long as it lives, and the launcher needs it until it ends.
    std::mem::forget(monitor);
    catalog.opened();
    Ok(())
}

fn app(entry: &DesktopAppInfo) -> Option<App> {
    let id = entry.id()?.to_string();
    let file = entry.filename()?;
    let file = native::text(file.as_os_str());
    let command = entry.executable();
    let program = program(&command);
    let mut keys = Vec::new();
    keys.extend(entry.generic_name().map(String::from));
    if let Some(program) = &program {
        keys.extend(program.rsplit('/').next().map(str::to_owned));
    }
    Some(App {
        name: entry.name().into(),
        launch_name: id.clone(),
        id,
        aumid: None,
        packaged: false,
        target: Some(program.unwrap_or_else(|| file.clone().into_owned())),
        arguments: String::new(),
        keys,
        duplicates: vec![path_identity_key(&file)],
    })
}

fn program(command: &Path) -> Option<String> {
    let name = command.file_name()?.to_str()?;
    if RUNNERS.contains(&name) {
        return None;
    }
    let program = glib::find_program_in_path(command)?;
    Some(native::text(program.as_os_str()).into_owned())
}

#[cfg(test)]
mod tests;
