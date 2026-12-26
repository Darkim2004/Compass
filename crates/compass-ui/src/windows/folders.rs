use std::path::PathBuf;
use tauri::{AppHandle, Manager};

pub const NO_DATA: &str = "LOCALAPPDATA is not set";

pub fn settings(app: &AppHandle) -> tauri::Result<PathBuf> {
    let app_data = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .map_or_else(|| app.path().config_dir(), Ok)?;
    Ok(app_data.join("Compass"))
}

pub fn data() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|local| !local.is_empty())
        .map(|local| PathBuf::from(local).join("Compass"))
}
