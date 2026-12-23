use super::{build, WindowsSettings};
use crate::actions::Apartment;
use crate::catalog::discover::fixture_folder;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use windows::core::PCWSTR;
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST,
};
use windows::Win32::UI::Shell::SHLoadIndirectString;

const FOLDER: &str = "ImmersiveControlPanel\\Settings";
const FILE_PREFIX: &str = "AllSystemSettings_";
const SYMBOLS: &str =
    "SystemResources\\Windows.UI.SettingsAppThreshold\\SystemSettings\\Assets\\Fonts\\SettingsIcons.ttf";

const LONGEST_TEXT: usize = 8192;

#[derive(Default)]
pub struct Loaded {
    started: AtomicBool,
    settings: OnceLock<Arc<WindowsSettings>>,
}

impl Loaded {
    pub fn start(self: &Arc<Self>) {
        if self.started.swap(true, Ordering::Relaxed) {
            return;
        }
        let loaded = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("compass-windows-settings".into())
            .spawn(move || {
                // SAFETY: the pseudo-handle is this thread's own.
                let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST) };
                let _ = loaded.settings.set(Arc::new(load()));
            });
        if let Err(error) = spawned {
            compass_log::warn(&format!("Windows settings cannot be read: {error}"));
        }
    }

    pub fn current(&self) -> Arc<WindowsSettings> {
        self.settings.get().cloned().unwrap_or_default()
    }
}

pub fn symbols_file() -> Option<PathBuf> {
    Some(windows_folder()?.join(SYMBOLS))
}

fn windows_folder() -> Option<PathBuf> {
    std::env::var_os("WINDIR").map(PathBuf::from)
}

fn load() -> WindowsSettings {
    let Some(folder) = fixture_folder().or_else(|| Some(windows_folder()?.join(FOLDER))) else {
        return WindowsSettings::default();
    };
    let files = match files(&folder) {
        Ok(files) => files,
        Err(error) => {
            let line = format!(
                "cannot list Windows settings in {}: {error}",
                folder.display()
            );
            compass_log::warn(&line);
            return WindowsSettings::default();
        }
    };
    let own_font_exists = symbols_file().is_some_and(|file| file.is_file());
    let _apartment = Apartment::enter();
    first_usable(&files, own_font_exists, text)
}

fn files(folder: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files: Vec<(u64, PathBuf)> = std::fs::read_dir(folder)?
        .flatten()
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.starts_with(FILE_PREFIX) && name.ends_with(".xml")
        })
        .filter_map(|entry| Some((entry.metadata().ok()?.len(), entry.path())))
        .collect();
    files.sort_by(|left, right| right.cmp(left));
    Ok(files.into_iter().map(|(_, path)| path).collect())
}

fn first_usable(
    files: &[PathBuf],
    own_font_exists: bool,
    resolve: impl Fn(&str) -> Option<String>,
) -> WindowsSettings {
    for file in files {
        let settings = std::fs::read_to_string(file)
            .map_err(|error| error.to_string())
            .and_then(|xml| build(&xml, own_font_exists, &resolve));
        let count = settings.as_ref().map_or(0, |settings| settings.all.len());
        compass_log::info(&format!(
            "{count} Windows settings read from {}{}",
            file.display(),
            settings
                .as_ref()
                .err()
                .map_or(String::new(), |error| format!(": {error}"))
        ));
        if let Ok(settings) = settings {
            if count > 0 {
                return settings;
            }
        }
    }
    WindowsSettings::default()
}

fn text(source: &str) -> Option<String> {
    if !source.starts_with('@') {
        return (!source.is_empty()).then(|| source.to_owned());
    }
    let wide: Vec<u16> = source.encode_utf16().chain([0]).collect();
    let mut buffer = [0u16; LONGEST_TEXT];
    // SAFETY: `wide` is NUL-terminated and outlives the call, which writes no
    // more than the buffer's length.
    unsafe { SHLoadIndirectString(PCWSTR(wide.as_ptr()), &mut buffer, None) }.ok()?;
    let end = buffer.iter().position(|&unit| unit == 0)?;
    let text = String::from_utf16_lossy(&buffer[..end]);
    (!text.is_empty() && !text.starts_with('@')).then_some(text)
}

#[cfg(test)]
mod tests;
