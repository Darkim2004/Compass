use super::shortcut::Root;
use super::watch::{self, Watched};
use super::{alias, build, shortcut, Alias, Catalog, ShellApp, Shortcut, Source};
use crate::actions::Apartment;
use compass_log::Recurring;
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};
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

const STALE_AFTER: Duration = Duration::from_secs(600);

const FIRST_BUILD_WAIT: Duration = Duration::from_secs(2);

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
        Err(error) => {
            return Catalog {
                failed: Some(format!("no COM apartment: {error}")),
                ..Catalog::default()
            }
        }
    };
    let catalog =
        catch_unwind(AssertUnwindSafe(|| build(&mut Shell::new()))).unwrap_or_else(|_| Catalog {
            failed: Some("building the catalog panicked".into()),
            ..Catalog::default()
        });
    drop(apartment);
    catalog
}

#[derive(Clone)]
pub struct CatalogHandle {
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

struct State {
    catalog: Arc<Catalog>,
    built: Option<Instant>,
    building: bool,
    wanted: bool,
}

impl CatalogHandle {
    pub fn start() -> std::io::Result<Self> {
        if let Some(folder) = fixture_folder() {
            compass_log::info(&format!(
                "the app catalog holds only the shortcuts of {} ({FIXTURE_VARIABLE})",
                folder.display()
            ));
        }
        Self::start_with(build_now, FIRST_BUILD_WAIT, |handle| {
            let changed = handle.clone();
            let opened = handle.clone();
            watch::spawn(
                "compass-catalog-watch",
                Shell::new().watched(),
                watch::TIMING,
                move || changed.rebuild(),
                move || opened.opened(),
            )
        })
    }

    fn start_with(
        build: impl Fn() -> Catalog + Send + 'static,
        first_wait: Duration,
        watch: impl FnOnce(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                catalog: Arc::new(Catalog::default()),
                built: None,
                building: false,
                wanted: false,
            }),
            wake: Condvar::new(),
        });
        let worker = Arc::clone(&shared);
        let first_by = Instant::now() + first_wait;
        thread::Builder::new()
            .name("compass-catalog".into())
            .spawn(move || run(&worker, &build, first_by))?;
        let handle = Self { shared };
        if let Err(error) = watch(&handle) {
            compass_log::warn(&format!(
                "the app catalog cannot watch for changes: {error}"
            ));
            handle.rebuild();
        }
        Ok(handle)
    }

    pub fn rebuild(&self) {
        let mut state = self.lock();
        if !state.wanted {
            state.wanted = true;
            self.shared.wake.notify_one();
        }
    }

    pub fn opened(&self) -> bool {
        let mut state = self.lock();
        let late = state.building || state.built.is_some();
        if !state.wanted {
            state.wanted = true;
            self.shared.wake.notify_one();
        }
        late
    }

    pub fn current(&self) -> Arc<Catalog> {
        Arc::clone(&self.lock().catalog)
    }

    pub fn refresh_if_stale(&self) {
        let mut state = self.lock();
        let stale = state
            .built
            .is_some_and(|when| when.elapsed() >= STALE_AFTER);
        if stale && !state.building && !state.wanted {
            state.wanted = true;
            self.shared.wake.notify_one();
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

fn run(shared: &Shared, build: &impl Fn() -> Catalog, first_by: Instant) {
    let mut first = true;
    let mut reports = CatalogReports::default();
    loop {
        {
            let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            if std::mem::take(&mut first) {
                let wait = first_by.saturating_duration_since(Instant::now());
                state = shared
                    .wake
                    .wait_timeout_while(state, wait, |state| !state.wanted)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            } else {
                state = shared
                    .wake
                    .wait_while(state, |state| !state.wanted)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            state.wanted = false;
            state.building = true;
        }
        let catalog = build();
        for line in reports.report(&catalog) {
            compass_log::warn(&line);
        }
        let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.catalog = Arc::new(catalog);
        state.built = Some(Instant::now());
        state.building = false;
    }
}

#[derive(Default)]
struct CatalogReports {
    items: Vec<String>,
    build: Recurring,
}

impl CatalogReports {
    fn report(&mut self, catalog: &Catalog) -> Vec<String> {
        if let Some(failure) = &catalog.failed {
            let line = format!("the app catalog could not be built: {failure}");
            return if self.build.failed(&line) {
                vec![line]
            } else {
                Vec::new()
            };
        }
        self.build.recovered();
        let added = added_since(&self.items, &catalog.problems);
        let lines = if added.is_empty() {
            Vec::new()
        } else {
            vec![format!(
                "the app catalog skipped {} item(s): {}",
                added.len(),
                added.join("; ")
            )]
        };
        self.items = catalog.problems.clone();
        lines
    }
}

fn added_since<'a>(before: &[String], now: &'a [String]) -> Vec<&'a str> {
    let mut remaining: HashMap<&str, usize> = HashMap::new();
    for problem in before {
        *remaining.entry(problem).or_default() += 1;
    }
    now.iter()
        .map(String::as_str)
        .filter(|problem| match remaining.get_mut(problem) {
            Some(count) if *count > 0 => {
                *count -= 1;
                false
            }
            _ => true,
        })
        .collect()
}

#[cfg(test)]
mod tests;
