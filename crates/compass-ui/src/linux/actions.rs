use super::drag::DragItem;
use super::{instance, ui_thread};
use crate::catalog;
use crate::windows_settings::WindowsSetting;
use anyhow::{anyhow, bail, Context, Result};
use compass_core::native;
use gtk::gio::{self, prelude::*, AppLaunchContext, DesktopAppInfo};
use gtk::glib;
use std::borrow::Cow;
use std::io;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;
use tauri::AppHandle;

const FILE_MANAGER: &str = "org.freedesktop.FileManager1";
const FILE_MANAGER_PATIENCE: Duration = Duration::from_secs(2);

pub fn open(path: &str) -> Result<()> {
    if let Some(app) = catalog::launch_name(path) {
        return open_app(app);
    }
    let context = format!("Cannot open {}", native::shown(path));
    let file = existing(path, &context)?;
    hand_over(&file).context(context)
}

pub fn open_file(_app: &AppHandle, file: &Path) -> Result<()> {
    hand_over(file)
}

pub fn open_link(link: &str) -> Result<()> {
    gio::AppInfo::launch_default_for_uri(link, AppLaunchContext::NONE)
        .with_context(|| format!("Cannot open {link}"))
}

fn open_app(id: &str) -> Result<()> {
    let entry = DesktopAppInfo::new(id)
        .filter(|entry| entry.should_show())
        .ok_or_else(|| anyhow!("Cannot start {id}: it is no longer installed."))?;
    entry
        .launch(&[], AppLaunchContext::NONE)
        .with_context(|| format!("Cannot start {}", entry.name()))
}

// To the program for files of its type: a program or a script is never run.
fn hand_over(file: &Path) -> Result<()> {
    let file = gio::File::for_path(file);
    let handler = file
        .query_default_handler(gio::Cancellable::NONE)
        .map_err(|_| anyhow!("no application is set to open this type of file"))?;
    handler
        .launch(std::slice::from_ref(&file), AppLaunchContext::NONE)
        .with_context(|| format!("{} did not start", handler.name()))
}

pub fn open_setting(setting: &WindowsSetting) -> Result<()> {
    bail!("Cannot open {}.", setting.names[0])
}

pub fn reveal(path: &str) -> Result<()> {
    let context = format!("Cannot show {} in its folder", native::shown(path));
    let file = existing(path, &context)?;
    if let Err(error) = show_in_file_manager(&file) {
        compass_log::info(&format!(
            "the file manager cannot select a file, its folder is opened: {error:#}"
        ));
        let folder = file.parent().unwrap_or(&file);
        return hand_over(folder).context(context);
    }
    Ok(())
}

fn show_in_file_manager(file: &Path) -> Result<()> {
    let bus = instance::bus().context("no session bus")?;
    let uri = glib::filename_to_uri(file, None)?;
    let (answer, answered) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("compass-reveal".into())
        .spawn(move || {
            let call = (vec![uri.as_str()], "");
            let shown = bus.call_method(
                Some(FILE_MANAGER),
                "/org/freedesktop/FileManager1",
                Some(FILE_MANAGER),
                "ShowItems",
                &call,
            );
            let _ = answer.send(shown.map(|_| ()));
        })?;
    Ok(answered.recv_timeout(FILE_MANAGER_PATIENCE)??)
}

pub fn drag_item(_path: &str) -> Result<DragItem> {
    bail!("Dragging isn't available yet.")
}

pub fn copy_text(text: &str) -> Result<()> {
    let context = format!("Cannot copy {} to the clipboard", native::shown(text));
    if text.contains('\0') {
        bail!("{context}: it contains a NUL character.");
    }
    if matches!(native::path(Path::new(text)), Cow::Owned(_)) {
        bail!("{context}: its name is not valid text, so what is pasted would name another file.");
    }
    let text = text.to_owned();
    ui_thread::ask(move || {
        gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD).set_text(&text);
    })
    .map_err(|error| anyhow!("{context}: {error}."))
}

fn existing<'a>(path: &'a str, context: &str) -> Result<Cow<'a, Path>> {
    if path.contains('\0') {
        bail!("{context}: the path contains a NUL character.");
    }
    if !path.starts_with('/') {
        bail!("{context}: it is not a full path.");
    }
    let file = native::path(Path::new(path));
    match std::fs::symlink_metadata(&file) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            bail!("{context}: it no longer exists.")
        }
        _ => Ok(file),
    }
}

#[cfg(test)]
mod tests;
