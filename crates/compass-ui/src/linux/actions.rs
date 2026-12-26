use super::drag::DragItem;
use super::settings_pages::is_page;
use super::{instance, ui_thread, window};
use crate::catalog;
use crate::shell::Showing;
use crate::windows_settings::WindowsSetting;
use anyhow::{anyhow, bail, Context, Result};
use compass_core::native;
use gio::{prelude::*, AppInfo, Cancellable, DesktopAppInfo, FileQueryInfoFlags};
use gtk::glib;
use std::borrow::Cow;
use std::io;
use std::path::Path;
use std::sync::mpsc::{self, SendError};
use std::time::Duration;
use tauri::AppHandle;

const FILE_MANAGER: &str = "org.freedesktop.FileManager1";
const FOLDER_TYPE: &str = "inode/directory";
const TEXT_TYPE: &str = "text/plain";
const EXECUTABLE_TYPE: &str = "application/x-executable";
const FILE_MANAGER_PATIENCE: Duration = Duration::from_secs(2);
const ACTIVATION_PATIENCE: Duration = Duration::from_secs(5);

// Programs that a handler such as Wine or Java runs. Some of them are executables in one version of
// the desktop's list of types and not in another.
const PROGRAM_TYPES: [&str; 14] = [
    "application/x-sharedlib",
    "application/x-pie-executable",
    "application/vnd.microsoft.portable-executable",
    "application/x-ms-dos-executable",
    "application/x-msdos-program",
    "application/x-msdownload",
    "application/x-dosexec",
    "application/x-msi",
    "application/x-ms-shortcut",
    "application/java-archive",
    "application/x-java-archive",
    "application/x-appimage",
    "application/vnd.appimage",
    "application/x-iso9660-appimage",
];

// Text that a handler may run, and that the list does not call executable.
const RUNNABLE_TEXT_TYPES: [&str; 3] = [
    "application/x-desktop",
    "application/x-bat",
    "application/x-java-jnlp-file",
];

#[derive(Debug, PartialEq, Eq)]
enum Handling {
    Refused,
    AsText,
    ByItsProgram,
}

pub fn open(path: &str, showing: Showing) -> Result<()> {
    if let Some(app) = catalog::launch_name(path) {
        return open_app(app, showing);
    }
    let context = format!("Cannot open {}", native::shown(path));
    let file = existing(path, &context)?;
    hand_over(&file, showing).context(context)
}

// The settings, to be edited: the program for their type may be a browser, and Ubuntu's cannot
// read a hidden folder. The bar was closed before.
pub fn open_file(_app: &AppHandle, file: &Path) -> Result<()> {
    let editor = match AppInfo::default_for_type(TEXT_TYPE, false) {
        Some(editor) => editor,
        None => program_for(file)?,
    };
    window::wait_for_closing();
    start(id_of(&editor)?, Some(uri_of(file)), any)
}

pub fn open_link(link: &str, showing: Showing) -> Result<()> {
    let context = format!("Cannot open {link}");
    let browser = AppInfo::default_for_uri_scheme("https")
        .with_context(|| format!("{context}: no browser is set."))?;
    launch(&browser, Some(link.to_owned()), any, showing).context(context)
}

fn open_app(id: &str, showing: Showing) -> Result<()> {
    let entry = DesktopAppInfo::new(id)
        .filter(is_app)
        .ok_or_else(|| anyhow!("Cannot start {id}: it is no longer installed."))?;
    launch(&entry, None, is_app, showing).with_context(|| format!("Cannot start {}", entry.name()))
}

fn is_app(entry: &DesktopAppInfo) -> bool {
    entry.should_show()
}

fn any(_entry: &DesktopAppInfo) -> bool {
    true
}

fn launch(
    entry: &impl IsA<AppInfo>,
    uri: Option<String>,
    is_wanted: fn(&DesktopAppInfo) -> bool,
    showing: Showing,
) -> Result<()> {
    let id = id_of(entry)?;
    window::aside(showing, || start(id, uri, is_wanted))
}

fn id_of(entry: &impl IsA<AppInfo>) -> Result<String> {
    Ok(entry.id().context("it has no desktop entry")?.into())
}

fn uri_of(file: &Path) -> String {
    gio::File::for_path(file).uri().into()
}

// On the UI thread, where the desktop is told of it, and so by its ID, which may be another
// program's by now.
fn start(id: String, uri: Option<String>, is_wanted: fn(&DesktopAppInfo) -> bool) -> Result<()> {
    let (told, answer) = mpsc::sync_channel(1);
    let asked = ui_thread::ask(move || {
        let entry = DesktopAppInfo::new(&id)
            .filter(is_wanted)
            .ok_or("it is no longer installed")?;
        let uris: Vec<&str> = uri.as_deref().into_iter().collect();
        let context = window::launch_context();
        let told = move |started: Result<(), glib::Error>| {
            let started = started.map_err(|error| error.to_string());
            if let Err(SendError(Err(refusal))) = told.send(started) {
                compass_log::warn(&format!("{id} did not start after all: {refusal}"));
            }
        };
        entry.launch_uris_async(&uris, context.as_ref(), Cancellable::NONE, told);
        Ok::<(), &str>(())
    });
    asked
        .map_err(anyhow::Error::msg)?
        .map_err(anyhow::Error::msg)?;
    match answer.recv_timeout(ACTIVATION_PATIENCE) {
        Ok(started) => started.map_err(anyhow::Error::msg),
        // It may only be slow, and the bar would be put back over it.
        Err(_) => Ok(()),
    }
}

fn hand_over(file: &Path, showing: Showing) -> Result<()> {
    let program = program_for(file)?;
    launch(&program, Some(uri_of(file)), any, showing)
        .with_context(|| format!("{} did not start", program.name()))
}

// The one that opens files of its type, which must not be one that runs them.
fn program_for(file: &Path) -> Result<AppInfo> {
    let kind = kind_of(file)?;
    let set_for = |kind: &str| AppInfo::default_for_type(kind, false);
    let program = match handling(&kind) {
        Handling::Refused => bail!("Compass does not run programs."),
        Handling::AsText => set_for(&kind)
            .filter(shows_text)
            .or_else(|| set_for(TEXT_TYPE)),
        Handling::ByItsProgram => set_for(&kind),
    };
    program.context("no application is set to open this type of file")
}

// Of what a link leads to, under the name it has there.
fn kind_of(file: &Path) -> Result<String> {
    const CONTENT_TYPE: &str = "standard::content-type";
    let file = std::fs::canonicalize(file)?;
    let about = gio::File::for_path(file).query_info(
        CONTENT_TYPE,
        FileQueryInfoFlags::NONE,
        Cancellable::NONE,
    )?;
    let kind = about.content_type().context("its type is unknown")?;
    Ok(kind.into())
}

fn handling(kind: &str) -> Handling {
    let is = |wanted: &str| gio::content_type_is_a(kind, wanted);
    if PROGRAM_TYPES.into_iter().any(is) {
        Handling::Refused
    } else if RUNNABLE_TEXT_TYPES.into_iter().any(is) {
        Handling::AsText
    } else if is(EXECUTABLE_TYPE) {
        // A script is text too.
        if is(TEXT_TYPE) {
            Handling::AsText
        } else {
            Handling::Refused
        }
    } else {
        Handling::ByItsProgram
    }
}

fn shows_text(program: &AppInfo) -> bool {
    program
        .supported_types()
        .iter()
        .any(|kind| kind == TEXT_TYPE)
}

pub fn open_setting(setting: &WindowsSetting, showing: Showing) -> Result<()> {
    let context = format!("Cannot open {}", setting.names[0]);
    let entry = DesktopAppInfo::new(&setting.id)
        .filter(is_page)
        .with_context(|| format!("{context}: it is no longer installed."))?;
    launch(&entry, None, is_page, showing).context(context)
}

pub fn reveal(path: &str, showing: Showing) -> Result<()> {
    let context = format!("Cannot show {} in its folder", native::shown(path));
    let file = existing(path, &context)?;
    window::aside(showing, || {
        show_in_file_manager(&file).or_else(|error| {
            compass_log::info(&format!(
                "the file manager cannot select a file, its folder is opened: {error:#}"
            ));
            let folder = file.parent().unwrap_or(&file);
            start(id_of(&program_for(folder)?)?, Some(uri_of(folder)), any)
        })
    })
    .context(context)
}

fn show_in_file_manager(file: &Path) -> Result<()> {
    let bus = instance::bus().context("no session bus")?;
    let uri = glib::filename_to_uri(file, None)?;
    let shown = file.to_path_buf();
    let startup_id = ui_thread::ask(move || {
        let files = [gio::File::for_path(shown)];
        let file_manager = AppInfo::default_for_type(FOLDER_TYPE, false)?;
        window::launch_context()?.startup_notify_id(&file_manager, &files)
    });
    let startup_id = startup_id.ok().flatten().unwrap_or_default();
    let (answer, answered) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("compass-reveal".into())
        .spawn(move || {
            let call = (vec![uri.as_str()], startup_id.as_str());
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

pub fn drag_item(path: &str) -> Result<DragItem> {
    const ICON: &str = "standard::icon";
    let file = existing(path, &format!("Cannot drag {}", native::shown(path)))?;
    let about =
        gio::File::for_path(&file).query_info(ICON, FileQueryInfoFlags::NONE, Cancellable::NONE);
    let icon = about.ok().and_then(|about| about.icon());
    Ok(DragItem {
        uri: uri_of(&file),
        is_text: file.to_str().is_some(),
        icon: icon
            .and_then(|icon| IconExt::to_string(&icon))
            .map(Into::into),
    })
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
