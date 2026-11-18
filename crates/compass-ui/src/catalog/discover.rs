//! The catalog from the Shell, built in the background.
//!
//! `Shell` is the real `Source`: the Start menu's app list
//! (`shell:AppsFolder`), package manifests, the execution aliases and the
//! Start Menu shortcuts; with `FIXTURE_VARIABLE` set, a fixture folder's
//! shortcuts alone. `CatalogHandle` owns one builder thread. It builds
//! once at startup and again when the catalog has grown stale and the window
//! is shown. A build never blocks searching or showing: until the first
//! one ends, the catalog is empty and the launcher works as before.
//!
//! The thread is in a COM apartment only while it builds, so it never sits
//! in one without pumping messages.

use super::shortcut::Root;
use super::watch::{self, Watched};
use super::{alias, build, shortcut, Alias, Catalog, ShellApp, Shortcut, Source};
use crate::actions::Apartment;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};
use windows::core::{Interface, PWSTR};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Storage::EnhancedStorage::{
    PKEY_AppUserModel_ID, PKEY_Link_Arguments, PKEY_Link_TargetParsingPath,
};
use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx};
use windows::Win32::UI::Shell::PropertiesSystem::PSGetPropertyKeyFromName;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, FOLDERID_Desktop, FOLDERID_PublicDesktop, IEnumShellItems,
    IShellItem, IShellItem2, SHGetKnownFolderItem, SHGetKnownFolderPath, KF_FLAG_DEFAULT,
    SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};

/// How old a catalog may be before showing the window rebuilds it.
const STALE_AFTER: Duration = Duration::from_secs(600);

/// For the window scripts (DEVELOPMENT.md): a folder that replaces the
/// machine's Start menu. The catalog then holds only the apps its shortcuts
/// make (`shortcut::as_apps`), so the scripts' results do not depend on what
/// the machine has installed. Unset, the catalog is the machine's.
pub const FIXTURE_VARIABLE: &str = "COMPASS_UI_CATALOG_FOLDER";

/// The Shell, the file system and the user's environment.
pub struct Shell {
    aliases: Option<PathBuf>,
    shortcuts: Vec<Root>,
    /// The fixture folder of `FIXTURE_VARIABLE`: the app list is made from
    /// `shortcuts` rather than read from `shell:AppsFolder`.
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
                // Quick Launch holds the taskbar's pins (`User Pinned\TaskBar`)
                // and the shortcuts apps leave there.
                root(
                    under("APPDATA", "Microsoft\\Internet Explorer\\Quick Launch"),
                    3,
                ),
                // The desktops themselves, not their folders.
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

/// The folder `FIXTURE_VARIABLE` names, if it is set and not empty.
fn fixture_folder() -> Option<PathBuf> {
    std::env::var_os(FIXTURE_VARIABLE)
        .filter(|folder| !folder.is_empty())
        .map(PathBuf::from)
}

impl Shell {
    /// The folders whose changes may add or remove apps.
    pub fn watched(&self) -> Vec<Watched> {
        let mut folders: Vec<Watched> = self
            .shortcuts
            .iter()
            .map(|root| Watched {
                folder: root.folder.clone(),
                subtree: root.depth > 0,
            })
            .collect();
        if let Some(aliases) = &self.aliases {
            folders.push(Watched {
                folder: aliases.clone(),
                subtree: true,
            });
        }
        // A folder for each package registered for this user.
        if self.apps_from_shortcuts {
            return folders;
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            folders.push(Watched {
                folder: PathBuf::from(local).join("Packages"),
                subtree: false,
            });
        }
        folders
    }
}

/// Where a known folder is (the desktop may have moved to OneDrive).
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
}

/// The items of `shell:AppsFolder`. The calling thread must be in an
/// apartment.
fn apps_folder(problems: &mut Vec<String>) -> windows::core::Result<Vec<ShellApp>> {
    // SAFETY: COM calls on a thread in an apartment; every string the Shell
    // allocates is freed by `take`.
    unsafe {
        let folder: IShellItem = SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
        let items: IEnumShellItems = folder.BindToHandler(None::<&IBindCtx>, &BHID_EnumItems)?;
        let install_path = property_key("System.AppUserModel.PackageInstallPath");
        let mut apps = Vec::new();
        loop {
            let mut batch = [None];
            let mut fetched = 0u32;
            items.Next(&mut batch, Some(&mut fetched))?;
            let Some(item) = batch[0].take().filter(|_| fetched == 1) else {
                break;
            };
            match app(&item, install_path.as_ref()) {
                Ok(app) => apps.push(app),
                Err(error) => problems.push(format!("an app: {error}")),
            }
        }
        Ok(apps)
    }
}

/// One item's facts. Missing properties are `None`.
///
/// # Safety
/// The calling thread must be in an apartment.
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

/// A property key the `windows` crate has no constant for, by its name.
fn property_key(name: &str) -> Option<PROPERTYKEY> {
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let mut key = PROPERTYKEY::default();
    // SAFETY: `wide` is NUL-terminated and outlives the call; `key` is ours.
    unsafe { PSGetPropertyKeyFromName(windows::core::PCWSTR(wide.as_ptr()), &mut key) }
        .ok()
        .map(|()| key)
}

/// A string the Shell allocated, copied and freed.
///
/// # Safety
/// `text` must be a NUL-terminated string from `CoTaskMemAlloc`.
unsafe fn take(text: PWSTR) -> String {
    unsafe {
        let copy = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0 as *const _));
        copy
    }
}

/// Build the catalog from the Shell on this thread.
pub fn build_now() -> Catalog {
    let apartment = match Apartment::enter() {
        Ok(apartment) => apartment,
        Err(error) => {
            return Catalog {
                problems: vec![format!("no COM apartment: {error}")],
                ..Catalog::default()
            }
        }
    };
    let catalog =
        catch_unwind(AssertUnwindSafe(|| build(&mut Shell::new()))).unwrap_or_else(|_| Catalog {
            problems: vec!["building the catalog panicked".into()],
            ..Catalog::default()
        });
    drop(apartment);
    catalog
}

/// The current catalog, and the thread that rebuilds it.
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
    /// When the current catalog was built.
    built: Option<Instant>,
    building: bool,
    wanted: bool,
}

impl CatalogHandle {
    /// Start the builder thread; it builds the first catalog at once.
    pub fn start() -> std::io::Result<Self> {
        if let Some(folder) = fixture_folder() {
            compass_log::info(&format!(
                "the app catalog holds only the shortcuts of {} ({FIXTURE_VARIABLE})",
                folder.display()
            ));
        }
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                catalog: Arc::new(Catalog::default()),
                built: None,
                building: false,
                wanted: true,
            }),
            wake: Condvar::new(),
        });
        let worker = Arc::clone(&shared);
        thread::Builder::new()
            .name("compass-catalog".into())
            .spawn(move || run(&worker))?;
        let handle = Self { shared };
        // Without the watcher the catalog still follows changes on show,
        // when stale: no notice.
        let watcher = handle.clone();
        if let Err(error) = watch::spawn(Shell::new().watched(), watch::TIMING, move || {
            watcher.rebuild()
        }) {
            compass_log::warn(&format!(
                "the app catalog cannot watch for changes: {error}"
            ));
        }
        Ok(handle)
    }

    /// Build again in the background, after any build under way: apps
    /// were installed or removed.
    pub fn rebuild(&self) {
        let mut state = self.lock();
        if !state.wanted {
            state.wanted = true;
            self.shared.wake.notify_one();
        }
    }

    /// The catalog as last built (empty before the first build ends).
    pub fn current(&self) -> Arc<Catalog> {
        Arc::clone(&self.lock().catalog)
    }

    /// Rebuild in the background if the catalog is older than
    /// `STALE_AFTER` and no build is under way or wanted.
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

/// The builder thread: build when wanted, forever (the launcher is resident).
fn run(shared: &Shared) {
    loop {
        {
            let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            while !state.wanted {
                state = shared
                    .wake
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            state.wanted = false;
            state.building = true;
        }
        let catalog = build_now();
        if !catalog.problems.is_empty() {
            compass_log::warn(&format!(
                "the app catalog skipped {} item(s): {}",
                catalog.problems.len(),
                catalog.problems.join("; ")
            ));
        }
        let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.catalog = Arc::new(catalog);
        state.built = Some(Instant::now());
        state.building = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real catalog of this machine:
    /// `cargo test -p compass-ui live_catalog -- --ignored --nocapture`.
    #[test]
    #[ignore = "reads this machine's Start menu, packages and aliases"]
    fn live_results_on_this_machine() {
        let catalog = build_now();
        let queries = std::env::var("COMPASS_LIVE_QUERIES")
            .unwrap_or_else(|_| "chrome,discord,notepad".into());
        for query in queries.split(',') {
            println!("== {query} (raw rows a shown app would claim)");
            if let crate::search::Outcome::Ok { entries, .. } = crate::search::run(
                query,
                50,
                true,
                &Catalog::default(),
                &mut Default::default(),
            ) {
                for (rank, row) in entries.iter().enumerate().take(6) {
                    println!("  raw {rank}: {}", row.path);
                }
                for row in &entries {
                    if let Some(app) = catalog.app_of(&row.path) {
                        println!("  {}  <- {} [{}]", row.path, app.name, app.id);
                    }
                }
            }
            println!("== {query}");
            match crate::search::run(query, 50, true, &catalog, &mut Default::default()) {
                crate::search::Outcome::Ok { entries, .. } => {
                    for (rank, row) in entries.iter().enumerate() {
                        if row.app {
                            println!("  APP  #{rank} {}  [{}]", row.name, row.path);
                        } else if rank < 15 {
                            println!("       {}", row.path);
                        }
                    }
                }
                other => println!("  {other:?}"),
            }
        }
        for app in &catalog.apps {
            let name = app.name.to_lowercase();
            if name.contains("chrome") || name.contains("discord") || name.contains("blocco") {
                println!("{app:#?}");
            }
        }
    }

    #[test]
    #[ignore = "reads this machine's Start menu, packages and aliases"]
    fn live_catalog_on_this_machine() {
        let started = Instant::now();
        let catalog = build_now();
        let took = started.elapsed();
        let keyed = catalog
            .apps
            .iter()
            .filter(|app| !app.keys.is_empty())
            .count();
        let duplicates: usize = catalog.apps.iter().map(|app| app.duplicates.len()).sum();
        println!(
            "{} apps ({keyed} with extra keys, {duplicates} duplicate files) in {took:?}; {} problem(s)",
            catalog.apps.len(),
            catalog.problems.len()
        );
        for problem in &catalog.problems {
            println!("  problem: {problem}");
        }
        for app in &catalog.apps {
            let id = app.aumid.as_deref().unwrap_or("").to_ascii_lowercase();
            if id.contains("notepad")
                || id.contains("chrome")
                || id.contains("discord")
                || id.contains("calculator")
            {
                println!("{app:#?}");
            }
        }
        let notepad = catalog
            .apps
            .iter()
            .find(|app| {
                app.aumid
                    .as_deref()
                    .is_some_and(|aumid| aumid.starts_with("Microsoft.WindowsNotepad_"))
            })
            .expect("the Notepad package (Windows 11)");
        assert!(
            notepad
                .keys
                .iter()
                .any(|key| key.eq_ignore_ascii_case("notepad")),
            "{:?}",
            notepad.keys
        );
        let alias = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap())
            .join("Microsoft\\WindowsApps\\notepad.exe");
        assert_eq!(
            catalog.app_of(&alias.to_string_lossy()).map(|app| &app.id),
            Some(&notepad.id)
        );
    }
}
