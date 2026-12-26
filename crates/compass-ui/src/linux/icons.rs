use super::{bell::Bell, settings_pages, ui_thread};
use crate::catalog;
use crate::shell_icon::is_shell_item;
use crate::shell_icon::workers::{Extractor, Icon};
use crate::windows_settings::id_of;
use gtk::gdk::RGBA;
use gtk::gdk_pixbuf::Pixbuf;
use gtk::gio::{prelude::*, Cancellable, DesktopAppInfo};
use gtk::glib;
use gtk::prelude::*;
use gtk::{IconLookupFlags, IconTheme};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::Duration;

// It reads on the light theme and on the dark one.
const GREY: f64 = 0.5;
const NO_ICON: &str = "application-x-executable";
const DRAWING_PATIENCE: Duration = Duration::from_secs(5);

pub fn accepted(path: &str) -> Option<String> {
    is_shell_item(path).then(|| path.to_owned())
}

pub struct Shell {
    pub windows_settings: Arc<settings_pages::Loaded>,
}

impl Extractor for Shell {
    type Bell = Bell;
    type Thread = ();

    fn bell(&self) -> Result<Bell, String> {
        Ok(Bell::default())
    }

    fn enter(&self) -> Result<(), String> {
        Ok(())
    }

    fn extract(&self, path: &str, size: u32) -> Result<Icon, String> {
        let entry = self.entry(path).ok_or("it is no application")?;
        let side = i32::try_from(size).map_err(|error| error.to_string())?;
        let picture = match ui_thread::ask(move || picture_of(&entry, side))? {
            Some(Picture::File(file)) => Pixbuf::from_file_at_scale(&file, side, side, true)
                .and_then(|picture| picture.save_to_bufferv("png", &[]))
                .map_err(|error| format!("{}: {error}", file.display()))?,
            Some(Picture::Drawing(drawn)) => drawn
                .recv_timeout(DRAWING_PATIENCE)
                .map_err(|_| "its icon was not drawn in time")?
                .map_err(|error| error.to_string())?,
            None => return Err("it has no icon".into()),
        };
        Ok(Icon {
            png: picture,
            is_dir: false,
        })
    }
}

impl Shell {
    fn entry(&self, path: &str) -> Option<String> {
        if let Some(app) = catalog::launch_name(path) {
            return Some(app.to_owned());
        }
        let settings = self.windows_settings.current();
        Some(settings.get(id_of(path)?)?.id.clone())
    }
}

enum Picture {
    File(PathBuf),
    Drawing(Receiver<Result<Vec<u8>, glib::Error>>),
}

// GTK's icon theme belongs to the UI thread; reading and drawing the file does not. An icon
// of one colour is drawn by the theme, on a thread of its own: it alone knows how to colour it.
fn picture_of(entry: &str, side: i32) -> Option<Picture> {
    let theme = IconTheme::default()?;
    let flags = IconLookupFlags::FORCE_SIZE;
    let icon = DesktopAppInfo::new(entry)?
        .icon()
        .and_then(|icon| theme.lookup_by_gicon(&icon, side, flags))
        .or_else(|| theme.lookup_icon(NO_ICON, side, flags))?;
    if icon.is_symbolic() {
        let grey = RGBA::new(GREY, GREY, GREY, 1.0);
        let (told, drawn) = mpsc::sync_channel(1);
        let done = move |icon: Result<(Pixbuf, bool), glib::Error>| {
            let png = icon.and_then(|(icon, _)| icon.save_to_bufferv("png", &[]));
            let _ = told.try_send(png);
        };
        icon.load_symbolic_async(&grey, None, None, None, Cancellable::NONE, done);
        return Some(Picture::Drawing(drawn));
    }
    Some(Picture::File(icon.filename()?))
}
