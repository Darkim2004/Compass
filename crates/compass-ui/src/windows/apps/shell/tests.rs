use super::*;
use std::time::Instant;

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

#[test]
#[ignore = "reads this machine's Start menu, packages and aliases"]
fn live_results_on_this_machine() {
    const OPTIONS: crate::search::Options = crate::search::Options {
        limit: 50,
        fuzzy: true,
        multi_word: true,
        windows_settings: false,
    };
    let catalog = build_now();
    let queries =
        std::env::var("COMPASS_LIVE_QUERIES").unwrap_or_else(|_| "chrome,discord,notepad".into());
    for query in queries.split(',') {
        println!("== {query} (raw rows a shown app would claim)");
        if let crate::search::Outcome::Ok { entries, .. } = crate::search::run(
            query,
            false,
            OPTIONS,
            &Catalog::default(),
            &Default::default(),
            &Default::default(),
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
        match crate::search::run(
            query,
            false,
            OPTIONS,
            &catalog,
            &Default::default(),
            &Default::default(),
            &mut Default::default(),
        ) {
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
