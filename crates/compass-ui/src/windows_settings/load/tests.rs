use super::*;

fn entry(page: &str, name: &str) -> String {
    format!(
        "<SearchableContent><SettingIdentity><PageID>{page}</PageID></SettingIdentity>\
         <SettingInformation><Description>{name}</Description></SettingInformation></SearchableContent>"
    )
}

fn catalogue(entries: &[String]) -> String {
    format!(
        "\u{feff}<?xml version=\"1.0\"?><PCSettings>{}</PCSettings>",
        entries.concat()
    )
}

struct Folder(PathBuf);

impl Folder {
    fn with(name: &str, contents: &[(&str, String)]) -> Self {
        let folder = std::env::temp_dir().join(format!("compass-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        for (file, text) in contents {
            std::fs::write(folder.join(file), text).unwrap();
        }
        Self(folder)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn read(folder: &Folder) -> Vec<String> {
    let files = files(&folder.0).unwrap();
    first_usable(&files, true, text)
        .all
        .into_iter()
        .map(|setting| setting.id)
        .collect()
}

#[test]
fn the_largest_catalogue_is_read_and_other_files_are_not() {
    let small = catalogue(&[entry("Old", "Old")]);
    let large = catalogue(&[entry("Display", "Display"), entry("Sound", "Sound")]);
    let other = catalogue(&vec![entry("Other", "Other"); 9]);
    let folder = Folder::with(
        "settings-largest",
        &[
            ("AllSystemSettings_{A}.xml", small),
            ("AllSystemSettings_{B}.xml", large),
            ("Something.xml", other.clone()),
            ("AllSystemSettings_{C}.txt", other),
        ],
    );
    assert_eq!(read(&folder), ["Display", "Sound"]);
}

#[test]
fn a_file_that_gives_nothing_leaves_its_place_to_the_next() {
    let broken = format!("<PCSettings>{}<Broken", entry("Broken", "Broken").repeat(9));
    let empty = format!(
        "<PCSettings>{}</PCSettings>",
        "<Unknown>text</Unknown>".repeat(30)
    );
    let good = catalogue(&[entry("Display", "Display")]);
    let folder = Folder::with(
        "settings-broken",
        &[
            ("AllSystemSettings_{A}.xml", good),
            ("AllSystemSettings_{B}.xml", empty),
            ("AllSystemSettings_{C}.xml", broken),
        ],
    );
    assert_eq!(read(&folder), ["Display"]);
    assert!(files(&folder.0.join("missing")).is_err());
}

#[test]
fn a_resource_that_does_not_exist_has_no_text() {
    assert_eq!(text("Display").as_deref(), Some("Display"));
    assert_eq!(text(""), None);
    assert_eq!(
        text("@{windows?ms-resource://Windows.UI.SettingsAppThreshold/SearchResources/NoSuchEntry/Description}"),
        None
    );
}

#[test]
fn nothing_is_read_until_it_is_started() {
    let loaded = Arc::new(Loaded::default());
    assert!(loaded.current().all.is_empty());
}

#[test]
#[ignore = "reads this machine's Windows settings"]
fn live_windows_settings_are_read() {
    let clock = std::time::Instant::now();
    let settings = load();
    let pages: Vec<_> = settings.all.iter().filter(|one| one.is_page()).collect();
    println!(
        "{} settings, {} pages, {:?}",
        settings.all.len(),
        pages.len(),
        clock.elapsed()
    );
    for setting in settings.all.iter().step_by(settings.all.len() / 20 + 1) {
        println!(
            "{:?} {:?} {:?}",
            setting.names,
            setting.page_name,
            setting.requests()
        );
    }
    assert!(pages.len() > 100 && settings.all.len() > 500);
    assert!(settings.all.iter().all(|one| !one.names.is_empty()));
    let orphans = settings
        .all
        .iter()
        .filter(|one| !one.is_page() && one.page_name.is_none());
    println!("{} settings without a named page", orphans.count());
    assert!(symbols_file().is_some_and(|file| file.is_file()));
}
