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
