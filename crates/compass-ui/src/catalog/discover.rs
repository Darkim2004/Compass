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

/// How old a catalog may be before showing the window rebuilds it.
const STALE_AFTER: Duration = Duration::from_secs(600);

/// How long the first build waits for the watcher's notifications to open
/// (0.3 ms measured on 2026-11-29) before it starts anyway: a watched folder
/// on a slow drive must not leave the catalog empty (user decision,
/// 2026-11-29). A watcher open later asks for one more build, and for the
/// second rebuild after it, as a change does (issue #117).
const FIRST_BUILD_WAIT: Duration = Duration::from_secs(2);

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
    /// The folders whose changes may add, remove or change apps. A shortcut
    /// or an alias may be rewritten in place (a new target, arguments or
    /// package), so their writes count too.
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
        // A folder for each package registered for this user: only its
        // coming and going matters.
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

    fn exists(&mut self, path: &str) -> Option<bool> {
        exists_locally(path)
    }
}

/// `GetDriveTypeW`'s answers for a fixed disk and a RAM disk (WinBase.h;
/// the SDK's constants are behind a feature this crate does not build).
const DRIVE_FIXED: u32 = 3;
const DRIVE_RAMDISK: u32 = 6;

/// Whether a file or folder is at `path`, for a path on a local fixed
/// drive. A network share or a removable drive may be slow or away, a
/// refused read proves nothing: those are not known (`None`).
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

/// The root (`C:\`) of a path that starts with a drive letter.
fn drive_root(path: &str) -> Option<String> {
    match path.as_bytes() {
        [letter, b':', b'\\' | b'/', ..] if letter.is_ascii_alphabetic() => {
            Some(format!("{}:\\", char::from(*letter)))
        }
        _ => None,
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
    /// Start the builder thread and the watcher. The first build starts
    /// once the watcher's notifications are open, so that a change made
    /// while it reads the folders is followed (issue #115), and at most
    /// `FIRST_BUILD_WAIT` after the start in any case.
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
                Shell::new().watched(),
                watch::TIMING,
                move || changed.rebuild(),
                move || opened.opened(),
            )
        })
    }

    /// `start`, with what builds a catalog, how long the first build waits
    /// for the watcher, and what starts the watcher: it calls `opened` once
    /// its notifications are open.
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
            // Without the watcher the catalog still follows changes on
            // show, when stale: no notice. Build at once.
            compass_log::warn(&format!(
                "the app catalog cannot watch for changes: {error}"
            ));
            handle.rebuild();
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

    /// The watcher's notifications are open: start the first build, which
    /// waits for this, or build again if it has begun (it waited
    /// `FIRST_BUILD_WAIT` in vain). Returns whether the open came late, so
    /// that the watcher asks for the second rebuild too.
    pub fn opened(&self) -> bool {
        let mut state = self.lock();
        // Decided under the lock the builder takes the first build under.
        let late = state.building || state.built.is_some();
        if !state.wanted {
            state.wanted = true;
            self.shared.wake.notify_one();
        }
        late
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

/// The builder thread: build when wanted, forever (the launcher is
/// resident), and the first time at `first_by` if not wanted before.
fn run(shared: &Shared, build: &impl Fn() -> Catalog, first_by: Instant) {
    let mut first = true;
    loop {
        {
            let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            if std::mem::take(&mut first) {
                // Under the same lock as taking `wanted`: a watcher open
                // after this asks for one more build.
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
    use std::sync::mpsc;

    /// A build that sends when it starts, and builds an empty catalog.
    fn counted() -> (
        impl Fn() -> Catalog + Send + 'static,
        mpsc::Receiver<Instant>,
    ) {
        let (sender, builds) = mpsc::channel();
        let build = move || {
            let _ = sender.send(Instant::now());
            Catalog::default()
        };
        (build, builds)
    }

    #[test]
    fn the_first_build_waits_for_the_watcher_to_be_open() {
        let (build, builds) = counted();
        // A watcher started, whose notifications are not open yet.
        let handle = CatalogHandle::start_with(build, Duration::from_secs(60), |_| Ok(())).unwrap();
        assert!(builds.recv_timeout(Duration::from_millis(300)).is_err());
        // Open: what the watcher does.
        assert!(!handle.opened(), "on time");
        builds
            .recv_timeout(Duration::from_secs(10))
            .expect("the first build");
        assert!(
            builds.recv_timeout(Duration::from_millis(500)).is_err(),
            "only one"
        );
    }

    #[test]
    fn the_first_build_starts_anyway_and_a_late_watcher_asks_for_one_more() {
        let (build, builds) = counted();
        let first_wait = Duration::from_millis(200);
        let before = Instant::now();
        let handle = CatalogHandle::start_with(build, first_wait, |_| Ok(())).unwrap();
        let first = builds
            .recv_timeout(Duration::from_secs(10))
            .expect("a build with no watcher open");
        assert!(first - before >= first_wait, "{:?}", first - before);
        assert!(handle.opened(), "late");
        builds
            .recv_timeout(Duration::from_secs(10))
            .expect("one more once it is open");
        assert!(
            builds.recv_timeout(Duration::from_millis(500)).is_err(),
            "only one"
        );
    }

    #[test]
    fn the_first_build_starts_at_once_without_a_watcher() {
        let (build, builds) = counted();
        let before = Instant::now();
        let _handle = CatalogHandle::start_with(build, Duration::from_secs(60), |_| {
            Err(std::io::Error::other("no thread"))
        })
        .unwrap();
        builds
            .recv_timeout(Duration::from_secs(10))
            .expect("a build at once");
        assert!(before.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_change_made_while_the_first_build_reads_is_followed() {
        let folder = std::env::temp_dir().join(format!(
            "compass-ui-first-build-{}-{:?}",
            std::process::id(),
            thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let (sender, builds) = mpsc::channel();
        let shortcut = folder.join("app.lnk");
        // The first build has read the folder when a shortcut comes. Once:
        // a build after the test, the folder gone, writes nothing.
        let written = std::sync::atomic::AtomicBool::new(false);
        let build = move || {
            if !written.swap(true, std::sync::atomic::Ordering::Relaxed) {
                std::fs::write(&shortcut, b"x").unwrap();
            }
            let _ = sender.send(());
            Catalog::default()
        };
        let timing = watch::Timing {
            settle: Duration::from_millis(300),
            again: Duration::from_secs(60),
            retry: Duration::from_secs(60),
        };
        let watched = vec![Watched {
            folder: folder.clone(),
            subtree: true,
            writes: false,
        }];
        let _handle = CatalogHandle::start_with(build, Duration::from_secs(60), |handle| {
            let changed = handle.clone();
            let opened = handle.clone();
            watch::spawn(
                watched,
                timing,
                move || changed.rebuild(),
                move || opened.opened(),
            )
        })
        .unwrap();
        let wait = Duration::from_secs(10);
        builds.recv_timeout(wait).expect("the first build");
        builds.recv_timeout(wait).expect("a build for the shortcut");
        assert!(
            builds.recv_timeout(Duration::from_secs(1)).is_err(),
            "and no third: the open is the first build's"
        );
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// A catalog started with a real watcher of an empty folder of the
    /// test's own, opened after `open_after`; its builds report when they
    /// ran and whether the Shell listed the shortcut by then (from
    /// `listed_after` on).
    fn watched_start(
        name: &str,
        first_wait: Duration,
        open_after: Duration,
        listed_after: Duration,
        timing: watch::Timing,
    ) -> (CatalogHandle, mpsc::Receiver<(Duration, bool)>, PathBuf) {
        let folder = std::env::temp_dir().join(format!(
            "compass-ui-{name}-{}-{:?}",
            std::process::id(),
            thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let start = Instant::now();
        let (sender, builds) = mpsc::channel();
        let build = move || {
            let ran = start.elapsed();
            let _ = sender.send((ran, ran >= listed_after));
            Catalog::default()
        };
        let watched = vec![Watched {
            folder: folder.clone(),
            subtree: true,
            writes: false,
        }];
        let handle = CatalogHandle::start_with(build, first_wait, |handle| {
            let (changed, opened) = (handle.clone(), handle.clone());
            thread::spawn(move || {
                thread::sleep(open_after);
                watch::spawn(
                    watched,
                    timing,
                    move || changed.rebuild(),
                    move || opened.opened(),
                )
            });
            Ok(())
        })
        .unwrap();
        (handle, builds, folder)
    }

    /// A watcher open after the first build began (issue #117): a shortcut
    /// made just before the open left no notification, and the Shell lists
    /// it only after the build the open asks for. The second rebuild,
    /// `again` after the open, has it.
    #[test]
    fn a_late_watcher_open_is_followed_by_the_second_rebuild() {
        let timing = watch::Timing {
            settle: Duration::from_millis(300),
            again: Duration::from_millis(1000),
            retry: Duration::from_secs(60),
        };
        let (_handle, builds, folder) = watched_start(
            "late-open",
            Duration::from_millis(100),
            Duration::from_millis(400),
            Duration::from_millis(900),
            timing,
        );
        let wait = Duration::from_secs(10);
        let (_, listed) = builds.recv_timeout(wait).expect("the first build");
        assert!(!listed);
        let (opened, listed) = builds.recv_timeout(wait).expect("a build at the open");
        assert!(!listed, "before the Shell lists it");
        let (second, listed) = builds.recv_timeout(wait).expect("the second rebuild");
        assert!(listed, "the shortcut is in the catalog");
        // A timed wait may end a timer tick early.
        assert!(second - opened >= timing.again - Duration::from_millis(50));
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// An open on time is the first build's: no second rebuild follows it.
    #[test]
    fn an_open_on_time_asks_for_one_build() {
        let timing = watch::Timing {
            settle: Duration::from_millis(300),
            again: Duration::from_millis(500),
            retry: Duration::from_secs(60),
        };
        let (_handle, builds, folder) = watched_start(
            "on-time-open",
            Duration::from_secs(60),
            Duration::ZERO,
            Duration::ZERO,
            timing,
        );
        builds
            .recv_timeout(Duration::from_secs(10))
            .expect("the first build");
        assert!(
            builds.recv_timeout(timing.again * 3).is_err(),
            "and no second"
        );
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn only_drive_letter_paths_have_a_root() {
        assert_eq!(drive_root("c:\\Tools\\a.exe").as_deref(), Some("c:\\"));
        assert_eq!(drive_root("D:/a.exe").as_deref(), Some("D:\\"));
        for path in [
            "\\\\server\\share\\a.exe",
            "\\\\?\\C:\\a.exe",
            "C:a.exe",
            "a.exe",
            "::{GUID}",
            "",
        ] {
            assert_eq!(drive_root(path), None, "{path}");
        }
    }

    #[test]
    fn a_missing_local_file_is_known_missing_and_a_share_is_not_known() {
        let folder = std::env::temp_dir().join(format!("compass-ui-exists-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("app.exe");
        std::fs::write(&file, b"x").unwrap();
        let text = |path: &std::path::Path| path.to_str().unwrap().to_owned();
        assert_eq!(exists_locally(&text(&file)), Some(true));
        assert_eq!(exists_locally(&text(&folder)), Some(true));
        assert_eq!(exists_locally(&text(&folder.join("gone.exe"))), Some(false));
        assert_eq!(
            exists_locally(&text(&folder.join("gone\\app.exe"))),
            Some(false)
        );
        assert_eq!(exists_locally("\\\\server\\share\\app.exe"), None);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// The real catalog of this machine:
    /// `cargo test -p compass-ui live_catalog -- --ignored --nocapture`.
    #[test]
    #[ignore = "reads this machine's Start menu, packages and aliases"]
    fn live_results_on_this_machine() {
        const OPTIONS: crate::search::Options = crate::search::Options {
            limit: 50,
            fuzzy: true,
        };
        let catalog = build_now();
        let queries = std::env::var("COMPASS_LIVE_QUERIES")
            .unwrap_or_else(|_| "chrome,discord,notepad".into());
        for query in queries.split(',') {
            println!("== {query} (raw rows a shown app would claim)");
            if let crate::search::Outcome::Ok { entries, .. } = crate::search::run(
                query,
                false,
                OPTIONS,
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
            match crate::search::run(query, false, OPTIONS, &catalog, &mut Default::default()) {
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
