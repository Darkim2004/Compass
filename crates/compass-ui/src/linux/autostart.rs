use super::{folders, instance};
use crate::settings;
use gtk::glib::{KeyFile, KeyFileFlags};
use std::path::{Path, PathBuf};

const GROUP: &str = "Desktop Entry";

fn installed_executable() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    let installed_in = ["/usr/bin", "/usr/local/bin"].map(PathBuf::from);
    settings::is_installed(&executable, &installed_in).then_some(executable)
}

pub fn is_installed_copy() -> bool {
    installed_executable().is_some()
}

pub fn set(on: bool) -> Result<(), String> {
    let (Some(executable), Some(folder)) = (installed_executable(), folders::autostart()) else {
        return Ok(());
    };
    let file = folder.join(format!("{}.desktop", instance::NAME));
    change(&file, on.then(|| entry(&executable)).as_deref())
        .map_err(|error| format!("cannot change autostart at login: {error}"))
}

fn entry(executable: &Path) -> String {
    let executable = executable.display();
    format!(
        "[{GROUP}]\nType=Application\nName=Compass\nIcon={}\nExec={executable} --hidden\nTryExec={executable}\nNoDisplay=true\n",
        instance::NAME
    )
}

fn change(file: &Path, entry: Option<&str>) -> std::io::Result<()> {
    let Some(entry) = entry else {
        return match std::fs::remove_file(file) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    };
    if is_switched_off(file) || std::fs::read_to_string(file).is_ok_and(|held| held == entry) {
        return Ok(());
    }
    if let Some(folder) = file.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::write(file, entry)
}

// A desktop's own list of startup programs hides an entry instead of deleting it.
fn is_switched_off(file: &Path) -> bool {
    let keys = KeyFile::new();
    if keys.load_from_file(file, KeyFileFlags::NONE).is_err() {
        return false;
    }
    keys.boolean(GROUP, "Hidden").unwrap_or(false)
        || !keys
            .boolean(GROUP, "X-GNOME-Autostart-enabled")
            .unwrap_or(true)
}

#[cfg(test)]
mod tests;
