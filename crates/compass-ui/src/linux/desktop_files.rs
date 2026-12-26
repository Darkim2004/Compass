use super::instance;
use gtk::glib::{self, KeyFile, KeyFileFlags};
use std::path::{Path, PathBuf};

// Whether the session bus starts this very program when somebody asks for the launcher's name.
pub fn bus_starts(program: &Path) -> bool {
    bus_file()
        .and_then(|file| program_of(&file, "D-BUS Service"))
        .is_some_and(|started| started == program)
}

pub fn bus_file() -> Option<PathBuf> {
    let file = format!("dbus-1/services/{}.service", instance::NAME);
    data_folders()
        .into_iter()
        .map(|folder| folder.join(&file))
        .find(|file| file.exists())
}

fn data_folders() -> Vec<PathBuf> {
    let mut folders = vec![glib::user_data_dir()];
    folders.extend(glib::system_data_dirs());
    folders
}

fn program_of(file: &Path, group: &str) -> Option<PathBuf> {
    let keys = KeyFile::new();
    keys.load_from_file(file, KeyFileFlags::NONE).ok()?;
    let command = keys.string(group, "Exec").ok()?;
    let words = glib::shell_parse_argv(command.as_str()).ok()?;
    words.first().map(PathBuf::from)
}

#[cfg(test)]
mod tests;
