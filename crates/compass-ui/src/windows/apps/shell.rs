use super::shortcut::Root;
use super::{alias, build, shortcut, Alias, ShellApp, Shortcut, Source};
use crate::catalog::{Catalog, CatalogHandle};
use crate::windows::actions::Apartment;
use crate::windows::watch::{self, Watched};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use windows::core::{Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Storage::EnhancedStorage::{
    PKEY_AppUserModel_ID, PKEY_Link_Arguments, PKEY_Link_TargetParsingPath,
};
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx};
use windows::Win32::UI::Shell::PropertiesSystem::PSGetPropertyKeyFromName;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, FOLDERID_Desktop, FOLDERID_PublicDesktop, IEnumShellItems,
    IShellItem, IShellItem2, SHGetKnownFolderItem, SHGetKnownFolderPath, KF_FLAG_DEFAULT,
    SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};

pub const FIXTURE_VARIABLE: &str = "COMPASS_UI_CATALOG_FOLDER";

pub struct Shell {
    aliases: Option<PathBuf>,
    shortcuts: Vec<Root>,
    apps_from_shortcuts: bool,
}

impl Shell {
    pub fn new() -> Self {
        if let Some(folder) = fixture_folder() {
            return Self {
                aliases: None,
                shortcuts: vec![Root { folder, depth: 12 }],
                apps_from_shortcuts: true,
            };
        }
        let under = |variable: &str, rest: &str| {
            std::env::var_os(variable).map(|base| PathBuf::from(base).join(rest))
        };
        let root =
            |folder: Option<PathBuf>, depth: usize| folder.map(|folder| Root { folder, depth });
        Self {
            aliases: under("LOCALAPPDATA", "Microsoft\\WindowsApps"),
            shortcuts: [
                root(
                    under("ProgramData", "Microsoft\\Windows\\Start Menu\\Programs"),
                    12,
                ),
                root(
                    under("APPDATA", "Microsoft\\Windows\\Start Menu\\Programs"),
                    12,
                ),
                root(
                    under("APPDATA", "Microsoft\\Internet Explorer\\Quick Launch"),
                    3,
                ),
                root(known_folder(&FOLDERID_Desktop), 0),
                root(known_folder(&FOLDERID_PublicDesktop), 0),
            ]
            .into_iter()
            .flatten()
            .collect(),
            apps_from_shortcuts: false,
        }
    }
}

pub(crate) fn fixture_folder() -> Option<PathBuf> {
    std::env::var_os(FIXTURE_VARIABLE)
        .filter(|folder| !folder.is_empty())
        .map(PathBuf::from)
}

impl Shell {
    pub fn watched(&self) -> Vec<Watched> {
        let mut folders: Vec<Watched> = self
            .shortcuts
            .iter()
            .map(|root| Watched {
                folder: root.folder.clone(),
                subtree: root.depth > 0,
                writes: true,
            })
            .collect();
        if let Some(aliases) = &self.aliases {
            folders.push(Watched {
                folder: aliases.clone(),
                subtree: true,
                writes: true,
            });
        }
        if self.apps_from_shortcuts {
            return folders;
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            folders.push(Watched {
                folder: PathBuf::from(local).join("Packages"),
                subtree: false,
                writes: false,
            });
        }
        folders
    }
}

fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    // SAFETY: no token; the string the Shell allocates is freed by `take`.
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        Some(PathBuf::from(take(path))).filter(|path| !path.as_os_str().is_empty())
    }
}

impl Source for Shell {
    fn apps(&mut self, problems: &mut Vec<String>) -> Vec<ShellApp> {
        if self.apps_from_shortcuts {
            return shortcut::as_apps(&shortcut::read_all(&self.shortcuts, problems));
        }
        match apps_folder(problems) {
            Ok(apps) => apps,
            Err(error) => {
                problems.push(format!("the app list: {error}"));
                Vec::new()
            }
        }
    }

    fn manifest(&mut self, install_path: &str) -> Result<String, String> {
        std::fs::read_to_string(PathBuf::from(install_path).join("AppxManifest.xml"))
            .map_err(|error| error.to_string())
    }

    fn aliases(&mut self, problems: &mut Vec<String>) -> Vec<Alias> {
        match &self.aliases {
            Some(folder) => alias::read_all(folder, problems),
            None => Vec::new(),
        }
    }

    fn shortcuts(&mut self, problems: &mut Vec<String>) -> Vec<Shortcut> {
        shortcut::read_all(&self.shortcuts, problems)
    }

    fn squirrel_versions(&mut self, folder: &str) -> Vec<String> {
        let folder = PathBuf::from(folder);
        if !folder.join("Update.exe").is_file() {
            return Vec::new();
        }
        let Ok(entries) = std::fs::read_dir(&folder) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| {
                name.get(..4)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("app-"))
            })
            .collect()
    }

    fn exists(&mut self, path: &str) -> Option<bool> {
        exists_locally(path)
    }
}

const DRIVE_FIXED: u32 = 3;
const DRIVE_RAMDISK: u32 = 6;

fn exists_locally(path: &str) -> Option<bool> {
    let root: Vec<u16> = drive_root(path)?.encode_utf16().chain([0]).collect();
    // SAFETY: `root` is NUL-terminated and outlives the call.
    let kind = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
    if kind != DRIVE_FIXED && kind != DRIVE_RAMDISK {
        return None;
    }
    match std::fs::symlink_metadata(path) {
        Ok(_) => Some(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

pub(crate) fn drive_root(path: &str) -> Option<String> {
    match path.as_bytes() {
        [letter, b':', b'\\' | b'/', ..] if letter.is_ascii_alphabetic() => {
            Some(format!("{}:\\", char::from(*letter)))
        }
        _ => None,
    }
}

fn apps_folder(problems: &mut Vec<String>) -> windows::core::Result<Vec<ShellApp>> {
    // SAFETY: a COM call on a thread in an apartment.
    let folder: IShellItem =
        unsafe { SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None) }?;
    let install_path = property_key("System.AppUserModel.PackageInstallPath");
    let mut apps = Vec::new();
    for_each_item(&folder, |item| {
        // SAFETY: as above; every string the Shell allocates is freed by `take`.
        match unsafe { app(item, install_path.as_ref()) } {
            Ok(app) => apps.push(app),
            Err(error) => problems.push(format!("an app: {error}")),
        }
    })?;
    Ok(apps)
}

pub(crate) fn for_each_item(
    folder: &IShellItem,
    mut visit: impl FnMut(&IShellItem),
) -> windows::core::Result<()> {
    // SAFETY: COM calls on a live interface, on the thread it belongs to.
    unsafe {
        let items: IEnumShellItems = folder.BindToHandler(None::<&IBindCtx>, &BHID_EnumItems)?;
        loop {
            let mut batch = [None];
            let mut fetched = 0u32;
            items.Next(&mut batch, Some(&mut fetched))?;
            let Some(item) = batch[0].take().filter(|_| fetched == 1) else {
                return Ok(());
            };
            visit(&item);
        }
    }
}

unsafe fn app(
    item: &IShellItem,
    install_path: Option<&PROPERTYKEY>,
) -> windows::core::Result<ShellApp> {
    unsafe {
        let item2: IShellItem2 = item.cast()?;
        let text = |key: &PROPERTYKEY| item2.GetString(key).ok().map(|text| take(text));
        Ok(ShellApp {
            name: take(item.GetDisplayName(SIGDN_NORMALDISPLAY)?),
            parsing_name: take(item.GetDisplayName(SIGDN_PARENTRELATIVEPARSING)?),
            aumid: text(&PKEY_AppUserModel_ID),
            target: text(&PKEY_Link_TargetParsingPath),
            arguments: text(&PKEY_Link_Arguments).unwrap_or_default(),
            install_path: install_path.and_then(text),
        })
    }
}

pub(crate) fn property_key(name: &str) -> Option<PROPERTYKEY> {
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let mut key = PROPERTYKEY::default();
    // SAFETY: `wide` is NUL-terminated and outlives the call; `key` is ours.
    unsafe { PSGetPropertyKeyFromName(windows::core::PCWSTR(wide.as_ptr()), &mut key) }
        .ok()
        .map(|()| key)
}

pub(crate) unsafe fn take(text: PWSTR) -> String {
    unsafe {
        let copy = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0 as *const _));
        copy
    }
}

pub fn build_now() -> Catalog {
    let apartment = match Apartment::enter() {
        Ok(apartment) => apartment,
        Err(error) => return Catalog::not_built(format!("no COM apartment: {error}")),
    };
    let catalog = catch_unwind(AssertUnwindSafe(|| build(&mut Shell::new())))
        .unwrap_or_else(|_| Catalog::not_built("building the catalog panicked".into()));
    drop(apartment);
    catalog
}

pub fn follow_changes(catalog: &CatalogHandle) -> std::io::Result<()> {
    if let Some(folder) = fixture_folder() {
        compass_log::info(&format!(
            "the app catalog holds only the shortcuts of {} ({FIXTURE_VARIABLE})",
            folder.display()
        ));
    }
    let changed = catalog.clone();
    let opened = catalog.clone();
    watch::spawn(
        "compass-catalog-watch",
        Shell::new().watched(),
        watch::TIMING,
        move || changed.rebuild(),
        move || opened.opened(),
    )
}

#[cfg(test)]
mod tests;
