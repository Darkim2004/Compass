//! The application catalog (issue #16): the applications of the Start
//! menu's "All apps" list, one per logical application, with what they are
//! found by and which raw files are verifiably the same application.
//!
//! The catalog is per user and lives in the launcher, apart from the
//! service and its index, which stay unchanged. It is built in the
//! background (`discover`), never per keystroke. Phase 2 merges it into the
//! launcher's results; until then nothing reads it but the tests.
//!
//! Identity, never by name:
//! - a packaged app is its AUMID;
//! - a desktop app is its target and arguments, so two shortcuts to the
//!   same program with different arguments are two apps, and two
//!   `Update.exe` in different folders are two apps;
//! - anything else (a web link, a document) is its own entry.
//!
//! A raw file is a duplicate of an app only on evidence: a Start Menu
//! shortcut with the app's target and arguments, the app's target itself
//! when the app has no arguments, a package's own executable, or an alias
//! whose reparse data names the app's AUMID.

pub mod alias;
#[cfg(windows)]
pub mod discover;
pub mod manifest;
pub mod shortcut;
#[cfg(windows)]
pub mod watch;

use compass_core::path_identity_key;
use std::collections::HashMap;

pub use alias::Alias;
pub use manifest::PackageApplication;
pub use shortcut::Shortcut;

/// An item of the Shell's app list (`shell:AppsFolder`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShellApp {
    /// The display name, localized ("Blocco note").
    pub name: String,
    /// Its parsing name in the folder: launched as `shell:AppsFolder\<it>`.
    pub parsing_name: String,
    /// `System.AppUserModel.ID`.
    pub aumid: Option<String>,
    /// `System.Link.TargetParsingPath`: a desktop app's program.
    pub target: Option<String>,
    /// `System.Link.Arguments`.
    pub arguments: String,
    /// `System.AppUserModel.PackageInstallPath`: a packaged app's folder.
    pub install_path: Option<String>,
}

/// Where the catalog's facts come from: the Shell, or a test's fake.
pub trait Source {
    /// The app list. Items that cannot be read are noted and skipped.
    fn apps(&mut self, problems: &mut Vec<String>) -> Vec<ShellApp>;
    /// The text of `install_path\AppxManifest.xml`.
    fn manifest(&mut self, install_path: &str) -> Result<String, String>;
    /// The execution aliases.
    fn aliases(&mut self, problems: &mut Vec<String>) -> Vec<Alias>;
    /// The shortcuts: Start Menu, taskbar and Quick Launch, desktops.
    fn shortcuts(&mut self, problems: &mut Vec<String>) -> Vec<Shortcut>;
    /// The `app-<version>` folders of a Squirrel install in `folder`, or
    /// none when `folder` holds no `Update.exe`.
    fn squirrel_versions(&mut self, folder: &str) -> Vec<String>;
    /// Whether a file or folder is at `path`; `None` when that is not
    /// known for sure and at once (a network or removable drive, a read
    /// refused).
    fn exists(&mut self, path: &str) -> Option<bool>;
}

/// One logical application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    /// Its identity (see the module comment), folded.
    pub id: String,
    pub name: String,
    /// Launched as `shell:AppsFolder\<launch_name>`.
    pub launch_name: String,
    pub aumid: Option<String>,
    /// A packaged app (from the Microsoft Store or Windows itself).
    pub packaged: bool,
    /// A desktop app's program; a packaged app's executable, inside its
    /// install folder.
    pub target: Option<String>,
    pub arguments: String,
    /// Other names it is found by, without extension: a package's
    /// executable and aliases (`notepad` for "Blocco note"), the program of
    /// a desktop app started without arguments (`cmd`).
    pub keys: Vec<String>,
    /// `path_identity_key` of each raw file that is this app.
    pub duplicates: Vec<String>,
}

impl App {
    /// The file "Open folder" shows and "Copy path" copies: a desktop app's
    /// program. A packaged app has none worth showing (its install folder
    /// is closed to the user).
    pub fn program(&self) -> Option<&str> {
        self.target.as_deref().filter(|_| !self.packaged)
    }
}

/// The applications, and which app each duplicate file belongs to.
#[derive(Debug, Default)]
pub struct Catalog {
    pub apps: Vec<App>,
    by_duplicate: HashMap<String, usize>,
    /// What could not be read; the rest of the catalog stands.
    pub problems: Vec<String>,
}

impl Catalog {
    /// A catalog of `apps`. A file claimed by two apps belongs to the first
    /// (it cannot be both).
    pub fn new(apps: Vec<App>, problems: Vec<String>) -> Self {
        let mut by_duplicate = HashMap::new();
        for (index, app) in apps.iter().enumerate() {
            for duplicate in &app.duplicates {
                by_duplicate.entry(duplicate.clone()).or_insert(index);
            }
        }
        Self {
            apps,
            by_duplicate,
            problems,
        }
    }

    /// The app launched as `shell:AppsFolder\<launch_name>`.
    pub fn by_launch_name(&self, launch_name: &str) -> Option<&App> {
        self.apps
            .iter()
            .find(|app| app.launch_name.eq_ignore_ascii_case(launch_name))
    }

    /// The app that the raw file at `path` verifiably is.
    #[cfg(test)]
    pub fn app_of(&self, path: &str) -> Option<&App> {
        self.index_of(path).map(|index| &self.apps[index])
    }

    /// The index in `apps` of `app_of(path)`.
    pub fn index_of(&self, path: &str) -> Option<usize> {
        self.by_duplicate.get(&path_identity_key(path)).copied()
    }
}

/// Build the catalog from `source`.
pub fn build(source: &mut impl Source) -> Catalog {
    let mut problems = Vec::new();
    let shell_apps = source.apps(&mut problems);
    let aliases = source.aliases(&mut problems);
    let shortcuts = source.shortcuts(&mut problems);

    let mut apps: Vec<App> = Vec::new();
    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut manifests: HashMap<String, Vec<PackageApplication>> = HashMap::new();

    for item in shell_apps {
        let app = if let Some((aumid, install_path)) = packaged(&item) {
            let applications = manifests.entry(install_path.to_owned()).or_insert_with(|| {
                match source.manifest(install_path) {
                    Ok(xml) => manifest::applications(&xml).unwrap_or_else(|error| {
                        problems.push(format!("{install_path}: {error}"));
                        Vec::new()
                    }),
                    Err(error) => {
                        problems.push(format!("{install_path}: {error}"));
                        Vec::new()
                    }
                }
            });
            package_app(&item, aumid, install_path, applications)
        } else {
            match desktop_app(&item, source) {
                Some(app) => app,
                None => continue,
            }
        };
        match by_id.get(&app.id) {
            Some(&index) => merge(&mut apps[index], app),
            None => {
                by_id.insert(app.id.clone(), apps.len());
                apps.push(app);
            }
        }
    }

    // Aliases: by the AUMID their reparse data names.
    let by_aumid: HashMap<String, usize> = apps
        .iter()
        .enumerate()
        .filter_map(|(index, app)| Some((path_identity_key(app.aumid.as_deref()?), index)))
        .collect();
    for alias in aliases {
        if let Some(&index) = by_aumid.get(&path_identity_key(&alias.aumid)) {
            let app = &mut apps[index];
            add_key(app, stem(&alias.path));
            add_duplicate(app, &alias.path);
        }
    }

    // Shortcuts: by target and arguments, like desktop apps themselves, or
    // by the AUMID they record.
    for shortcut in shortcuts {
        let (target, arguments) = started(&shortcut.target, &shortcut.arguments);
        let index = by_id.get(&desktop_id(&target, arguments)).or_else(|| {
            let aumid = shortcut.aumid.as_deref()?;
            by_aumid.get(&path_identity_key(aumid))
        });
        if let Some(&index) = index {
            add_duplicate(&mut apps[index], &shortcut.path);
        }
    }

    Catalog::new(apps, problems)
}

/// The AUMID and install folder of a packaged app.
fn packaged(item: &ShellApp) -> Option<(&str, &str)> {
    let aumid = item.aumid.as_deref()?;
    let install_path = item.install_path.as_deref()?;
    aumid.contains('!').then_some((aumid, install_path))
}

fn package_app(
    item: &ShellApp,
    aumid: &str,
    install_path: &str,
    applications: &[PackageApplication],
) -> App {
    let mut app = App {
        id: path_identity_key(aumid),
        name: item.name.clone(),
        launch_name: item.parsing_name.clone(),
        aumid: Some(aumid.to_owned()),
        packaged: true,
        target: None,
        arguments: String::new(),
        keys: Vec::new(),
        duplicates: Vec::new(),
    };
    let id = aumid.rsplit_once('!').map_or("", |(_, id)| id);
    if let Some(application) = applications.iter().find(|application| application.id == id) {
        if let Some(executable) = &application.executable {
            let path = format!("{}\\{}", install_path.trim_end_matches('\\'), executable);
            add_key(&mut app, stem(executable));
            add_duplicate(&mut app, &path);
            app.target = Some(path);
        }
        for alias in &application.aliases {
            add_key(&mut app, stem(alias));
        }
    }
    app
}

/// A desktop app, or none when the program its shortcut starts is
/// verifiably gone (a shortcut an uninstall left behind): a row that
/// launches nothing would hide the shortcut's file row. A program that
/// cannot be checked keeps its app.
fn desktop_app(item: &ShellApp, source: &mut impl Source) -> Option<App> {
    let raw = item.target.as_deref().filter(|target| !target.is_empty());
    // What the shortcut itself starts: Squirrel's `Update.exe`, not its stub.
    if raw.is_some_and(|target| source.exists(target) == Some(false)) {
        return None;
    }
    let started = raw.map(|target| started(target, &item.arguments));
    let target = started.as_ref().map(|(target, _)| target.as_str());
    let arguments = started
        .as_ref()
        .map_or("", |(_, arguments)| *arguments)
        .to_owned();
    let mut app = App {
        id: match target {
            Some(target) => desktop_id(target, &arguments),
            None => format!("item:{}", path_identity_key(&item.parsing_name)),
        },
        name: item.name.clone(),
        launch_name: item.parsing_name.clone(),
        aumid: item.aumid.clone(),
        packaged: false,
        target: target.map(str::to_owned),
        arguments: arguments.clone(),
        keys: Vec::new(),
        duplicates: Vec::new(),
    };
    // Started with no arguments, the app is its program: found by its name
    // (`cmd` for "Prompt dei comandi") and the same as the raw file. With
    // arguments the program may be a host for something else
    // (`msiexec /x {...}`, Squirrel's `Update.exe --processStart ...`).
    if let Some(target) = target.filter(|_| arguments.is_empty()) {
        if is_program(target) {
            add_key(&mut app, stem(target));
        }
        add_duplicate(&mut app, target);
        // A Squirrel stub (`Discord.exe` beside `Update.exe`) starts the
        // program of the same name in the newest `app-<version>` folder.
        if let Some((folder, file)) = target.rsplit_once(['\\', '/']) {
            for version in source.squirrel_versions(folder) {
                add_duplicate(&mut app, &format!("{folder}\\{version}\\{file}"));
            }
        }
    }
    Some(app)
}

/// What `target` with `arguments` starts, as a program and its arguments.
/// Squirrel's launcher (Discord, Slack, Teams) is seen through:
/// `<folder>\Update.exe --processStart X.exe` starts what the stub
/// `<folder>\X.exe` starts without arguments.
fn started<'a>(target: &str, arguments: &'a str) -> (String, &'a str) {
    match squirrel_stub(target, arguments) {
        Some(stub) => (stub, ""),
        None => (target.to_owned(), arguments.trim()),
    }
}

/// The stub `<folder>\X.exe` that `<folder>\Update.exe --processStart X.exe`
/// stands for. Any other argument, or a program named with a folder, is not
/// such a start.
fn squirrel_stub(target: &str, arguments: &str) -> Option<String> {
    let (folder, file) = target.rsplit_once(['\\', '/'])?;
    if !file.eq_ignore_ascii_case("Update.exe") {
        return None;
    }
    const FLAG: &str = "--processStart";
    let arguments = arguments.trim();
    let rest = arguments
        .get(..FLAG.len())
        .filter(|flag| flag.eq_ignore_ascii_case(FLAG))
        .map(|_| &arguments[FLAG.len()..])?;
    let rest = rest
        .strip_prefix('=')
        .or_else(|| rest.strip_prefix(' '))?
        .trim_start();
    let (program, after) = match rest.strip_prefix('"') {
        Some(quoted) => {
            let end = quoted.find('"')?;
            (&quoted[..end], &quoted[end + 1..])
        }
        None => rest.split_at(rest.find(' ').unwrap_or(rest.len())),
    };
    let plain = !program.is_empty() && !program.contains(['\\', '/', '"']);
    (plain && after.trim().is_empty()).then(|| format!("{folder}\\{program}"))
}

/// A desktop app's identity: its program and arguments.
fn desktop_id(target: &str, arguments: &str) -> String {
    format!(
        "desktop:{}\u{0}{}",
        path_identity_key(target),
        arguments.trim()
    )
}

/// Two Shell items with one identity are one app.
fn merge(into: &mut App, other: App) {
    for key in other.keys {
        add_key(into, &key);
    }
    for duplicate in other.duplicates {
        if !into.duplicates.contains(&duplicate) {
            into.duplicates.push(duplicate);
        }
    }
}

fn add_key(app: &mut App, key: &str) {
    if !key.is_empty()
        && !app.keys.iter().any(|known| known.eq_ignore_ascii_case(key))
        && !app.name.eq_ignore_ascii_case(key)
    {
        app.keys.push(key.to_owned());
    }
}

fn add_duplicate(app: &mut App, path: &str) {
    let key = path_identity_key(path);
    if !app.duplicates.contains(&key) {
        app.duplicates.push(key);
    }
}

/// The file name of `path` without its extension.
fn stem(path: &str) -> &str {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    }
}

/// Whether `path` names a program (not a document or a web page).
fn is_program(path: &str) -> bool {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    name.rsplit_once('.').is_some_and(|(_, extension)| {
        ["exe", "com", "bat", "cmd", "msc", "cpl"]
            .iter()
            .any(|known| extension.eq_ignore_ascii_case(known))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake {
        apps: Vec<ShellApp>,
        manifests: HashMap<String, String>,
        aliases: Vec<Alias>,
        shortcuts: Vec<Shortcut>,
        /// Squirrel installs: folder → its `app-<version>` folders.
        squirrel: HashMap<String, Vec<String>>,
        /// What `exists` answers for a path; anything else exists.
        found: HashMap<String, Option<bool>>,
        manifest_reads: usize,
    }

    impl Source for Fake {
        fn apps(&mut self, _problems: &mut Vec<String>) -> Vec<ShellApp> {
            self.apps.clone()
        }
        fn manifest(&mut self, install_path: &str) -> Result<String, String> {
            self.manifest_reads += 1;
            self.manifests
                .get(install_path)
                .cloned()
                .ok_or_else(|| "cannot read the manifest".to_owned())
        }
        fn aliases(&mut self, _problems: &mut Vec<String>) -> Vec<Alias> {
            self.aliases.clone()
        }
        fn shortcuts(&mut self, _problems: &mut Vec<String>) -> Vec<Shortcut> {
            self.shortcuts.clone()
        }
        fn squirrel_versions(&mut self, folder: &str) -> Vec<String> {
            self.squirrel.get(folder).cloned().unwrap_or_default()
        }
        fn exists(&mut self, path: &str) -> Option<bool> {
            self.found.get(path).copied().unwrap_or(Some(true))
        }
    }

    const NOTEPAD_FOLDER: &str =
        "C:\\Program Files\\WindowsApps\\Microsoft.WindowsNotepad_11.2609.11.0_x64__8wekyb3d8bbwe";
    const NOTEPAD_AUMID: &str = "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App";

    fn notepad() -> ShellApp {
        ShellApp {
            name: "Blocco note".into(),
            parsing_name: NOTEPAD_AUMID.into(),
            aumid: Some(NOTEPAD_AUMID.into()),
            install_path: Some(NOTEPAD_FOLDER.into()),
            ..ShellApp::default()
        }
    }

    fn desktop(name: &str, target: &str, arguments: &str) -> ShellApp {
        ShellApp {
            name: name.into(),
            parsing_name: name.into(),
            aumid: Some(name.into()),
            target: Some(target.into()),
            arguments: arguments.into(),
            install_path: None,
        }
    }

    fn shortcut(path: &str, target: &str, arguments: &str) -> Shortcut {
        Shortcut {
            path: path.into(),
            target: target.into(),
            arguments: arguments.into(),
            aumid: None,
        }
    }

    const CHROME: &str = "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe";
    const DISCORD: &str = "C:\\Users\\A\\AppData\\Local\\Discord";

    #[test]
    fn a_shortcut_recording_the_app_aumid_is_the_app() {
        let pinned = "C:\\Users\\A\\AppData\\Roaming\\Microsoft\\Internet Explorer\\Quick Launch\\User Pinned\\TaskBar\\Google Chrome.lnk";
        let mut fake = Fake {
            apps: vec![desktop(
                "Chrome",
                CHROME,
                "--source-shortcut-location=start-menu",
            )],
            shortcuts: vec![
                Shortcut {
                    aumid: Some("chrome".into()),
                    ..shortcut(pinned, CHROME, "--source-shortcut-location=taskbar")
                },
                // A web app Chrome installed: its own AUMID, another app.
                Shortcut {
                    aumid: Some("Chrome._crx_abc".into()),
                    ..shortcut("C:\\Desktop\\YouTube.lnk", CHROME, "--app-id=abc")
                },
                // Chrome's program without its AUMID: no evidence.
                shortcut("C:\\Desktop\\Chrome guest.lnk", CHROME, "--guest"),
            ],
            ..Fake::default()
        };
        let catalog = build(&mut fake);
        assert_eq!(
            catalog.app_of(pinned).map(|app| app.name.as_str()),
            Some("Chrome")
        );
        assert!(catalog.app_of("C:\\Desktop\\YouTube.lnk").is_none());
        assert!(catalog.app_of("C:\\Desktop\\Chrome guest.lnk").is_none());
    }

    #[test]
    fn an_app_whose_program_is_gone_is_left_out() {
        let gone = "C:\\Program Files\\Old\\old.exe";
        let away = "\\\\server\\tools\\tool.exe";
        let left_behind = "C:\\Start Menu\\Old.lnk";
        let mut fake = Fake {
            apps: vec![
                desktop("Old", gone, ""),
                desktop("Tool", away, ""),
                desktop("Chrome", CHROME, ""),
            ],
            shortcuts: vec![shortcut(left_behind, gone, "")],
            found: HashMap::from([(gone.to_owned(), Some(false)), (away.to_owned(), None)]),
            ..Fake::default()
        };
        let catalog = build(&mut fake);
        let names: Vec<&str> = catalog.apps.iter().map(|app| app.name.as_str()).collect();
        // A program that cannot be checked keeps its app.
        assert_eq!(names, ["Tool", "Chrome"]);
        // The shortcut left behind stays a file row of its own.
        assert!(catalog.app_of(left_behind).is_none());
        assert!(catalog.app_of(gone).is_none());
    }

    #[test]
    fn squirrel_starts_are_seen_through() {
        let mut fake = Fake {
            apps: vec![
                // The Shell lists the stub; a shortcut names Update.exe.
                desktop("Discord", &format!("{DISCORD}\\Discord.exe"), ""),
                desktop(
                    "Slack",
                    "C:\\Users\\A\\AppData\\Local\\slack\\Update.exe",
                    "--processStart \"slack.exe\"",
                ),
            ],
            shortcuts: vec![shortcut(
                "C:\\Start Menu\\Discord Inc\\Discord.lnk",
                &format!("{DISCORD}\\Update.exe"),
                "--processStart Discord.exe",
            )],
            squirrel: HashMap::from([
                (DISCORD.to_owned(), vec!["app-1.0.9267".to_owned()]),
                (
                    "C:\\Users\\A\\AppData\\Local\\slack".to_owned(),
                    vec!["app-4.41.0".to_owned(), "app-4.40.1".to_owned()],
                ),
            ]),
            ..Fake::default()
        };
        let catalog = build(&mut fake);
        let app = |path: &str| catalog.app_of(path).map(|app| app.name.as_str());
        assert_eq!(
            app("C:\\Start Menu\\Discord Inc\\Discord.lnk"),
            Some("Discord")
        );
        assert_eq!(
            app(&format!("{DISCORD}\\app-1.0.9267\\Discord.exe")),
            Some("Discord")
        );
        assert_eq!(app(&format!("{DISCORD}\\Discord.exe")), Some("Discord"));
        assert_eq!(
            app("C:\\Users\\A\\AppData\\Local\\slack\\slack.exe"),
            Some("Slack")
        );
        assert_eq!(
            app("C:\\Users\\A\\AppData\\Local\\slack\\app-4.40.1\\slack.exe"),
            Some("Slack")
        );
        // Its program's name is its own name: no extra key.
        assert!(
            catalog.apps[1].keys.is_empty(),
            "{:?}",
            catalog.apps[1].keys
        );
        // Update.exe itself updates every Squirrel app: never one of them.
        assert_eq!(app(&format!("{DISCORD}\\Update.exe")), None);
    }

    #[test]
    fn squirrel_stubs_are_parsed_strictly() {
        let update = "C:\\D\\Update.exe";
        for arguments in [
            "--processStart Discord.exe",
            "--processStart \"Discord.exe\"",
            "--processStart=Discord.exe",
            "  --PROCESSSTART   Discord.exe  ",
        ] {
            assert_eq!(
                squirrel_stub(update, arguments).as_deref(),
                Some("C:\\D\\Discord.exe"),
                "{arguments}"
            );
        }
        for arguments in [
            "",
            "--processStart",
            "--processStart Discord.exe --process-start-args \"--x\"",
            "--processStart ..\\other\\a.exe",
            "--processStartAndWait Discord.exe",
            "--processStart \"Discord.exe",
            "--install .",
        ] {
            assert_eq!(squirrel_stub(update, arguments), None, "{arguments}");
        }
        assert_eq!(
            squirrel_stub("C:\\D\\Discord.exe", "--processStart a.exe"),
            None
        );
    }

    fn alias(path: &str, aumid: &str) -> Alias {
        Alias {
            path: path.into(),
            package_family: aumid.split('!').next().unwrap().into(),
            aumid: aumid.into(),
            target: "C:\\somewhere.exe".into(),
        }
    }

    fn with_notepad_manifest(fake: &mut Fake) {
        fake.manifests.insert(
            NOTEPAD_FOLDER.into(),
            r#"<Package><Applications>
                 <Application Id="App" Executable="Notepad\Notepad.exe">
                   <desktop:ExecutionAlias Alias="notepad.exe"/>
                 </Application>
               </Applications></Package>"#
                .into(),
        );
    }

    #[test]
    fn a_localized_package_is_found_by_its_executable_and_aliases() {
        let mut fake = Fake {
            apps: vec![notepad()],
            aliases: vec![
                alias("C:\\Users\\A\\AppData\\Local\\Microsoft\\WindowsApps\\notepad.exe", NOTEPAD_AUMID),
                alias(
                    "C:\\Users\\A\\AppData\\Local\\Microsoft\\WindowsApps\\Microsoft.WindowsNotepad_8wekyb3d8bbwe\\notepad.exe",
                    "microsoft.windowsnotepad_8wekyb3d8bbwe!app",
                ),
            ],
            ..Fake::default()
        };
        with_notepad_manifest(&mut fake);
        let catalog = build(&mut fake);
        assert_eq!(catalog.apps.len(), 1);
        let app = &catalog.apps[0];
        assert_eq!(app.name, "Blocco note");
        assert!(
            app.keys
                .iter()
                .any(|key| key.eq_ignore_ascii_case("notepad")),
            "{:?}",
            app.keys
        );
        for file in [
            &format!("{NOTEPAD_FOLDER}\\Notepad\\Notepad.exe"),
            "c:/users/a/appdata/local/microsoft/windowsapps/NOTEPAD.EXE",
            "C:\\Users\\A\\AppData\\Local\\Microsoft\\WindowsApps\\Microsoft.WindowsNotepad_8wekyb3d8bbwe\\notepad.exe",
        ] {
            assert_eq!(catalog.app_of(file).map(|app| app.name.as_str()), Some("Blocco note"), "{file}");
        }
        // The stubs in Windows have no verifiable link to the package.
        assert!(catalog
            .app_of("C:\\Windows\\System32\\notepad.exe")
            .is_none());
        assert!(catalog.problems.is_empty(), "{:?}", catalog.problems);
    }

    #[test]
    fn an_alias_is_attached_only_by_its_aumid() {
        let mut fake = Fake {
            apps: vec![notepad()],
            aliases: vec![
                alias("C:\\WindowsApps\\notepad2.exe", "Someone.Notepad_abc!App"),
                alias(
                    "C:\\WindowsApps\\wt.exe",
                    "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App",
                ),
            ],
            ..Fake::default()
        };
        with_notepad_manifest(&mut fake);
        let catalog = build(&mut fake);
        assert!(catalog.app_of("C:\\WindowsApps\\notepad2.exe").is_none());
        assert!(catalog.app_of("C:\\WindowsApps\\wt.exe").is_none());
        assert!(!catalog.apps[0].keys.iter().any(|key| key == "notepad2"));
    }

    #[test]
    fn shortcuts_with_the_same_target_and_arguments_are_the_app() {
        let chrome = "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe";
        let mut fake = Fake {
            apps: vec![desktop(
                "Google Chrome",
                chrome,
                "--source-shortcut-location=start-menu",
            )],
            shortcuts: vec![
                shortcut(
                    "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\Google Chrome.lnk",
                    "C:\\PROGRAM FILES\\Google\\Chrome\\Application\\chrome.exe",
                    " --source-shortcut-location=start-menu ",
                ),
                shortcut("C:\\Start Menu\\Chrome Guest.lnk", chrome, "--guest"),
                shortcut("C:\\Start Menu\\Chrome plain.lnk", chrome, ""),
            ],
            ..Fake::default()
        };
        let catalog = build(&mut fake);
        assert_eq!(catalog.apps.len(), 1);
        assert!(catalog
            .app_of("C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\Google Chrome.lnk")
            .is_some());
        assert!(catalog.app_of("C:\\Start Menu\\Chrome Guest.lnk").is_none());
        assert!(catalog.app_of("C:\\Start Menu\\Chrome plain.lnk").is_none());
        // With arguments, the program alone is not verifiably the same app.
        assert!(catalog.app_of(chrome).is_none());
        assert!(catalog.apps[0].keys.is_empty());
    }

    #[test]
    fn a_fixture_folder_of_shortcuts_is_a_catalog_of_its_own() {
        // The window scripts' fixture (`discover::FIXTURE_VARIABLE`): the
        // folder's shortcuts are the whole Start menu.
        let shortcuts = vec![
            shortcut(
                "C:\\Fixture\\Start Menu\\Programs\\Notepad Copy.lnk",
                "C:\\Fixture\\Projects\\alpha\\notepad-copy.exe",
                "",
            ),
            shortcut(
                "C:\\Fixture\\Start Menu\\Programs\\Tool Safe.LNK",
                "C:\\Tool\\tool.exe",
                "--safe",
            ),
            // A shortcut to a shell item has no program: no app.
            shortcut("C:\\Fixture\\Start Menu\\Programs\\Settings.lnk", "", ""),
        ];
        let mut fake = Fake {
            apps: shortcut::as_apps(&shortcuts),
            shortcuts,
            ..Fake::default()
        };
        let catalog = build(&mut fake);
        let names: Vec<&str> = catalog.apps.iter().map(|app| app.name.as_str()).collect();
        assert_eq!(names, ["Notepad Copy", "Tool Safe"]);
        let notepad = &catalog.apps[0];
        assert_eq!(
            notepad.launch_name,
            "C:\\Fixture\\Projects\\alpha\\notepad-copy.exe"
        );
        assert!(!notepad.packaged);
        // Its shortcut and its program are rows the app takes the place of.
        for row in [
            "C:\\Fixture\\Start Menu\\Programs\\Notepad Copy.lnk",
            "C:\\Fixture\\Projects\\alpha\\notepad-copy.exe",
        ] {
            assert_eq!(
                catalog.app_of(row).map(|app| app.name.as_str()),
                Some("Notepad Copy"),
                "{row}"
            );
        }
        // A program started with arguments is not the app itself.
        assert!(catalog.app_of("C:\\Tool\\tool.exe").is_none());
    }

    #[test]
    fn different_arguments_or_folders_are_different_apps() {
        let mut fake = Fake {
            apps: vec![
                desktop("Tool", "C:\\Tool\\tool.exe", ""),
                desktop("Tool (safe mode)", "C:\\Tool\\tool.exe", "--safe"),
                desktop(
                    "Discord",
                    "C:\\Users\\A\\AppData\\Local\\Discord\\Update.exe",
                    "--processStart Discord.exe",
                ),
                desktop(
                    "Slack",
                    "C:\\Users\\A\\AppData\\Local\\slack\\Update.exe",
                    "--processStart slack.exe",
                ),
                desktop("Same tool again", "c:/tool/TOOL.exe", ""),
            ],
            shortcuts: vec![shortcut(
                "C:\\Start Menu\\Tool.lnk",
                "C:\\Tool\\tool.exe",
                "",
            )],
            ..Fake::default()
        };
        let catalog = build(&mut fake);
        let names: Vec<&str> = catalog.apps.iter().map(|app| app.name.as_str()).collect();
        assert_eq!(names, ["Tool", "Tool (safe mode)", "Discord", "Slack"]);
        assert_eq!(catalog.app_of("C:\\Tool\\tool.exe").unwrap().name, "Tool");
        assert_eq!(
            catalog.app_of("C:\\Start Menu\\Tool.lnk").unwrap().name,
            "Tool"
        );
        assert!(catalog
            .app_of("C:\\Users\\A\\AppData\\Local\\Discord\\Update.exe")
            .is_none());
    }

    #[test]
    fn only_a_program_started_without_arguments_lends_its_name() {
        let mut fake = Fake {
            apps: vec![
                desktop(
                    "Uninstall Node.js",
                    "C:\\Windows\\SysWOW64\\msiexec.exe",
                    "/x {1B257839}",
                ),
                desktop("Prompt dei comandi", "C:\\Windows\\System32\\cmd.exe", ""),
                desktop(
                    "Discord",
                    "C:\\Users\\A\\AppData\\Local\\Discord\\Update.exe",
                    "--processStart Discord.exe",
                ),
            ],
            ..Fake::default()
        };
        let catalog = build(&mut fake);
        assert!(
            catalog.apps[0].keys.is_empty(),
            "{:?}",
            catalog.apps[0].keys
        );
        assert!(
            catalog.apps[2].keys.is_empty(),
            "{:?}",
            catalog.apps[2].keys
        );
        assert_eq!(catalog.apps[1].keys, vec!["cmd".to_owned()]);
        assert!(catalog.app_of("C:\\Windows\\System32\\cmd.exe").is_some());
        assert!(catalog
            .app_of("C:\\Windows\\SysWOW64\\msiexec.exe")
            .is_none());
    }

    #[test]
    fn links_and_documents_are_their_own_entries() {
        let mut fake = Fake {
            apps: vec![
                ShellApp {
                    name: "Python 3.14 Online Documentation".into(),
                    parsing_name: "https://docs.python.org/3.14/".into(),
                    ..ShellApp::default()
                },
                desktop(
                    "Python 3.14 Manuals",
                    "C:\\Python\\Doc\\html\\index.html",
                    "",
                ),
            ],
            ..Fake::default()
        };
        let catalog = build(&mut fake);
        assert_eq!(catalog.apps.len(), 2);
        assert!(catalog.apps.iter().all(|app| app.keys.is_empty()));
        assert_eq!(catalog.apps[0].launch_name, "https://docs.python.org/3.14/");
    }

    #[test]
    fn a_missing_or_broken_manifest_leaves_the_app_without_keys() {
        let other = ShellApp {
            name: "Calcolatrice".into(),
            parsing_name: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into(),
            aumid: Some("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into()),
            install_path: Some("C:\\Calc".into()),
            ..ShellApp::default()
        };
        let mut second = notepad();
        second.name = "Notepad (again)".into();
        let mut fake = Fake {
            apps: vec![notepad(), other, second],
            ..Fake::default()
        };
        fake.manifests
            .insert("C:\\Calc".into(), "<Package><Application Id=".into());
        let catalog = build(&mut fake);
        assert_eq!(catalog.apps.len(), 2, "the second Notepad is the same app");
        assert!(catalog.apps.iter().all(|app| app.keys.is_empty()));
        assert_eq!(catalog.problems.len(), 2, "{:?}", catalog.problems);
        assert_eq!(fake.manifest_reads, 2, "one read per package");
    }

    #[test]
    fn stems() {
        assert_eq!(stem("C:\\A\\Notepad.exe"), "Notepad");
        assert_eq!(stem("Notepad\\Notepad.exe"), "Notepad");
        assert_eq!(stem("a.b.exe"), "a.b");
        assert_eq!(stem("C:/x/.hidden"), ".hidden");
        assert_eq!(stem("noext"), "noext");
    }
}
