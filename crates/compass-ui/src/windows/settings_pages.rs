use super::actions::{Apartment, ItemList};
use super::apps::shell::{fixture_folder, for_each_item, property_key, take};
use crate::windows_settings::control_panel::{self, Listed};
use crate::windows_settings::{build, WindowsSetting, WindowsSettings};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::IBindCtx;
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST,
};
use windows::Win32::UI::Shell::{
    IShellItem, IShellItem2, SHCreateItemFromParsingName, SHLoadIndirectString,
    SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};

const FOLDER: &str = "ImmersiveControlPanel\\Settings";
const FILE_PREFIX: &str = "AllSystemSettings_";
const SYMBOLS: &str =
    "SystemResources\\Windows.UI.SettingsAppThreshold\\SystemSettings\\Assets\\Fonts\\SettingsIcons.ttf";

const TOOLS_FOLDER: PCWSTR = w!("shell:::{21EC2020-3AEA-1069-A2DD-08002B30309D}");
const TASKS_FOLDER: PCWSTR = w!("shell:::{ED7BA470-8E54-465E-825C-99712043E01C}");

const LONGEST_TEXT: usize = 8192;

#[derive(Default)]
pub struct Loaded {
    started: AtomicBool,
    settings: Mutex<Arc<WindowsSettings>>,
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
                let mut settings = load();
                loaded.publish(settings.clone());
                if fixture_folder().is_none() {
                    settings.all.extend(control_panel());
                    loaded.publish(settings);
                }
            });
        if let Err(error) = spawned {
            compass_log::warn(&format!("Windows settings cannot be read: {error}"));
        }
    }

    pub fn current(&self) -> Arc<WindowsSettings> {
        let settings = self.settings.lock();
        Arc::clone(&settings.unwrap_or_else(PoisonError::into_inner))
    }

    pub(crate) fn publish(&self, settings: WindowsSettings) {
        let held = self.settings.lock();
        *held.unwrap_or_else(PoisonError::into_inner) = Arc::new(settings);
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

pub(crate) fn control_panel() -> Vec<WindowsSetting> {
    // Logged first: listing runs the code of other programs' .cpl files.
    compass_log::info("listing the Control Panel's tools and tasks");
    let _apartment = Apartment::enter();
    let settings = control_panel::build(listed(TOOLS_FOLDER), listed(TASKS_FOLDER));
    let count = settings.len();
    compass_log::info(&format!("{count} Control Panel tools and tasks listed"));
    settings
}

fn listed(folder: PCWSTR) -> Vec<Listed> {
    list(folder).unwrap_or_else(|error| {
        compass_log::warn(&format!("cannot list the Control Panel: {error}"));
        Vec::new()
    })
}

fn list(folder: PCWSTR) -> windows::core::Result<Vec<Listed>> {
    // SAFETY: a constant string, on a thread in an apartment.
    let folder: IShellItem = unsafe { SHCreateItemFromParsingName(folder, None::<&IBindCtx>) }?;
    let tool = property_key("System.ApplicationName");
    let words = property_key("System.Keywords");
    let mut listed = Vec::new();
    for_each_item(&folder, |item| {
        match read_item(item, tool.as_ref(), words.as_ref()) {
            Ok(one) => listed.push(one),
            Err(error) => compass_log::info(&format!("a Control Panel item: {error}")),
        }
    })?;
    Ok(listed)
}

fn read_item(
    item: &IShellItem,
    tool: Option<&PROPERTYKEY>,
    words: Option<&PROPERTYKEY>,
) -> windows::core::Result<Listed> {
    let properties: IShellItem2 = item.cast()?;
    // SAFETY: COM calls on live interfaces of this thread; every string the
    // Shell allocates is freed by `take`.
    unsafe {
        let text = |key: &PROPERTYKEY| properties.GetString(key).ok().map(|text| take(text));
        Ok(Listed {
            id: take(item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING)?),
            name: take(item.GetDisplayName(SIGDN_NORMALDISPLAY)?),
            tool: tool.and_then(text),
            words: words.and_then(text).unwrap_or_default(),
            item: ItemList::of(item)?.to_bytes(),
        })
    }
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
