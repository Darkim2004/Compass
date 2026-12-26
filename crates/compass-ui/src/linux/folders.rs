use std::path::PathBuf;
use tauri::AppHandle;

pub const NO_DATA: &str = "neither HOME nor XDG_DATA_HOME names a folder";

pub fn settings(_app: &AppHandle) -> tauri::Result<PathBuf> {
    base("XDG_CONFIG_HOME", ".config").ok_or(tauri::Error::UnknownPath)
}

pub fn data() -> Option<PathBuf> {
    base("XDG_DATA_HOME", ".local/share")
}

pub fn autostart() -> Option<PathBuf> {
    xdg("XDG_CONFIG_HOME", ".config").map(|folder| folder.join("autostart"))
}

fn base(variable: &str, in_home: &str) -> Option<PathBuf> {
    xdg(variable, in_home).map(|folder| folder.join("compass"))
}

fn xdg(variable: &str, in_home: &str) -> Option<PathBuf> {
    chosen(
        std::env::var_os(variable).map(PathBuf::from),
        std::env::home_dir(),
        in_home,
    )
}

// The base directory specification has a relative path ignored.
fn chosen(named: Option<PathBuf>, home: Option<PathBuf>, in_home: &str) -> Option<PathBuf> {
    named.filter(|folder| folder.is_absolute()).or_else(|| {
        home.filter(|home| home.is_absolute())
            .map(|home| home.join(in_home))
    })
}

#[cfg(test)]
mod tests;
