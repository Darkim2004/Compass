use super::{bell::Bell, ui_thread};
use crate::catalog;
use crate::shell_icon::workers::{Extractor, Icon};
use gtk::gdk_pixbuf::Pixbuf;
use gtk::gio::{prelude::*, DesktopAppInfo};
use gtk::prelude::*;
use gtk::{IconLookupFlags, IconTheme};
use std::path::PathBuf;
use std::sync::Arc;

const NO_ICON: &str = "application-x-executable";

pub fn accepted(path: &str) -> Option<String> {
    catalog::is_app(path).then(|| path.to_owned())
}

pub struct Shell {
    // Until the desktop's settings pages are listed on Linux.
    #[allow(dead_code)]
    pub windows_settings: Arc<super::settings_pages::Loaded>,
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
        let app = catalog::launch_name(path).ok_or("not an application")?;
        let app = app.to_owned();
        let side = i32::try_from(size).map_err(|error| error.to_string())?;
        let file = ui_thread::ask(move || file_of(&app, side))?.ok_or("it has no icon")?;
        let png = Pixbuf::from_file_at_scale(&file, side, side, true)
            .and_then(|picture| picture.save_to_bufferv("png", &[]))
            .map_err(|error| format!("{}: {error}", file.display()))?;
        Ok(Icon { png, is_dir: false })
    }
}

// GTK's icon theme belongs to the UI thread; reading and drawing the file does not.
fn file_of(app: &str, side: i32) -> Option<PathBuf> {
    let theme = IconTheme::default()?;
    let flags = IconLookupFlags::FORCE_SIZE;
    DesktopAppInfo::new(app)?
        .icon()
        .and_then(|icon| theme.lookup_by_gicon(&icon, side, flags))
        .or_else(|| theme.lookup_icon(NO_ICON, side, flags))?
        .filename()
}
