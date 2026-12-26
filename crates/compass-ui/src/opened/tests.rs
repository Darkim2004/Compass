use super::*;
use crate::frecency::HALF_LIFE_SECS;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

const NOW: i64 = 1_763_500_000;

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let directory = std::env::temp_dir().join(format!(
            "compass-ui-opened-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&directory);
        Self(directory)
    }

    fn file(&self) -> PathBuf {
        self.0.join("Compass").join("ui-opened.json")
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn path(value: &str) -> Item {
    Item::Path(value.to_owned())
}

fn app(id: &str) -> Item {
    Item::App(id.to_owned())
}

fn open(opened: &mut Opened, item: Item, query: Option<&str>, now: i64) {
    if opened.record(item, query, now) {
        opened.save().unwrap();
    }
}

fn weight(opened: &Opened, item: &Item, query: Option<&str>, now: i64) -> (f64, f64) {
    let found = opened
        .snapshot()
        .weights(query, now)
        .into_iter()
        .find(|weight| weight.item.identity() == item.identity())
        .unwrap_or_else(|| panic!("{item:?} is not remembered"));
    (found.uses, found.picks)
}

#[test]
fn uses_count_and_fade_with_the_shared_half_life() {
    let mut opened = Opened::empty();
    let report = path(r"C:\Work\report.docx");
    open(&mut opened, report.clone(), None, NOW);
    open(&mut opened, report.clone(), None, NOW);
    assert_eq!(weight(&opened, &report, None, NOW), (2.0, 0.0));
    assert_eq!(
        weight(&opened, &report, None, NOW + HALF_LIFE_SECS),
        (1.0, 0.0)
    );
}

#[test]
fn a_pick_counts_fully_for_the_same_letters_and_partly_for_related_ones() {
    let mut opened = Opened::empty();
    let photoshop = app("aumid:adobe.photoshop");
    open(&mut opened, photoshop.clone(), Some("pho"), NOW);
    let picks = |query| weight(&opened, &photoshop, Some(query), NOW).1;
    assert_eq!(picks("pho"), SAME_QUERY);
    assert_eq!(picks(" PHO "), SAME_QUERY);
    assert_eq!(picks("ph"), LONGER_QUERY);
    assert_eq!(picks("phot"), SHORTER_QUERY);
    assert_eq!(picks("code"), 0.0);
    assert_eq!(weight(&opened, &photoshop, None, NOW).1, 0.0);
}

#[test]
fn picks_add_up_and_fade() {
    let mut opened = Opened::empty();
    let code = app("aumid:vscode");
    open(&mut opened, code.clone(), Some("code"), NOW);
    open(&mut opened, code.clone(), Some("Code"), NOW);
    open(&mut opened, code.clone(), Some("co"), NOW);
    assert_eq!(weight(&opened, &code, Some("code"), NOW), (3.0, 2.4));
    assert_eq!(
        weight(&opened, &code, Some("code"), NOW + HALF_LIFE_SECS),
        (1.5, 1.2)
    );
}

#[test]
fn several_words_are_one_pick_whatever_the_spacing_and_long_text_is_none() {
    let mut opened = Opened::empty();
    let item = path(r"C:\Work\annual report.pdf");
    open(&mut opened, item.clone(), Some("annual   Report"), NOW);
    assert_eq!(weight(&opened, &item, Some("annual report"), NOW).1, 1.0);
    let long = "x".repeat(MAX_QUERY_CHARS + 1);
    open(&mut opened, item.clone(), Some(&long), NOW);
    open(&mut opened, item.clone(), Some("   "), NOW);
    assert_eq!(opened.items[0].picks.len(), 1);
    assert_eq!(opened.items[0].count, 3);
    assert_eq!(
        pick_query(&"é".repeat(MAX_QUERY_CHARS)).map(|query| query.chars().count()),
        Some(MAX_QUERY_CHARS)
    );
}

#[test]
fn paths_merge_by_identity_keeping_the_latest_spelling_and_apps_by_id() {
    let (first, again) = if cfg!(windows) {
        (r"C:\Work\Report.docx", "c:/work/report.DOCX")
    } else {
        ("/work/report.docx", "/work/report.docx/")
    };
    let mut opened = Opened::empty();
    open(&mut opened, path(first), None, NOW);
    open(&mut opened, path(again), None, NOW + 1);
    open(
        &mut opened,
        app("desktop:c:/tools/report.docx\u{0}"),
        None,
        NOW,
    );
    open(&mut opened, app("aumid:x"), None, NOW);
    open(&mut opened, app("AUMID:X"), None, NOW);
    let items: Vec<(Item, u32)> = opened
        .items
        .iter()
        .map(|used| (used.item.clone(), used.count))
        .collect();
    assert_eq!(
        items,
        [
            (path(again), 2),
            (app("desktop:c:/tools/report.docx\u{0}"), 1),
            (app("aumid:x"), 1),
            (app("AUMID:X"), 1),
        ]
    );
}

#[test]
fn an_empty_item_is_not_remembered() {
    let temp = Temp::new();
    let (mut opened, _) = Opened::load(temp.file(), NOW);
    open(&mut opened, path("  "), Some("x"), NOW);
    open(&mut opened, app(""), Some("x"), NOW);
    assert!(opened.snapshot().is_empty());
    assert!(!temp.file().exists());
}

#[test]
fn the_store_keeps_at_most_the_cap_and_the_least_frecent_go() {
    let mut opened = Opened::empty();
    for _ in 0..3 {
        open(&mut opened, path(r"C:\often.txt"), None, NOW);
    }
    for number in 0..CAP {
        open(
            &mut opened,
            path(&format!(r"C:\once\{number:03}.txt")),
            None,
            NOW + 1,
        );
    }
    assert_eq!(opened.items.len(), CAP);
    assert!(opened
        .items
        .iter()
        .any(|used| used.item == path(r"C:\often.txt")));
    assert!(!opened
        .items
        .iter()
        .any(|used| used.item == path(&format!(r"C:\once\{:03}.txt", CAP - 1))));
}

#[test]
fn an_item_keeps_at_most_its_cap_of_picks() {
    let mut opened = Opened::empty();
    let item = path(r"C:\Work\notes.txt");
    open(&mut opened, item.clone(), Some("kept"), NOW);
    open(&mut opened, item.clone(), Some("kept"), NOW);
    for number in 0..PICKS_PER_ITEM {
        open(
            &mut opened,
            item.clone(),
            Some(&format!("q{number}")),
            NOW + 1,
        );
    }
    let picks = &opened.items[0].picks;
    assert_eq!(picks.len(), PICKS_PER_ITEM);
    assert!(picks.iter().any(|pick| pick.query == "kept"));
    assert!(!picks
        .iter()
        .any(|pick| pick.query == format!("q{}", PICKS_PER_ITEM - 1)));
}

#[test]
fn the_store_is_saved_and_loaded_back_in_the_documented_shape() {
    let temp = Temp::new();
    let (mut opened, problem) = Opened::load(temp.file(), NOW);
    assert_eq!(problem, None);
    open(&mut opened, path(r"C:\Work\report.docx"), Some("rep"), NOW);
    open(&mut opened, app("aumid:x"), None, NOW);
    let text = std::fs::read_to_string(temp.file()).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&text).unwrap(),
        serde_json::json!({
            "version": 1,
            "items": [
                {
                    "item": { "path": r"C:\Work\report.docx" },
                    "count": 1,
                    "last_used": NOW,
                    "picks": [{ "query": "rep", "count": 1, "last_used": NOW }]
                },
                { "item": { "app": "aumid:x" }, "count": 1, "last_used": NOW }
            ]
        })
    );
    let (loaded, problem) = Opened::load(temp.file(), NOW);
    assert_eq!(problem, None);
    assert_eq!(loaded.items, opened.items);
}

#[test]
fn the_caps_hold_for_a_file_edited_by_hand_too() {
    let temp = Temp::new();
    let items: Vec<serde_json::Value> = (0..=CAP)
        .map(|number| {
            serde_json::json!({
                "item": { "path": format!(r"C:\{number}.txt") },
                "count": if number == CAP { 1 } else { 2 },
                "last_used": NOW,
                "picks": (0..=PICKS_PER_ITEM)
                    .map(|pick| serde_json::json!({ "query": format!("q{pick}"), "count": 1, "last_used": NOW }))
                    .collect::<Vec<_>>()
            })
        })
        .chain([
            serde_json::json!({ "item": { "path": "" }, "count": 9, "last_used": NOW }),
            serde_json::json!({
                "item": { "app": "aumid:x" },
                "count": 9,
                "last_used": NOW,
                "picks": [{ "query": "Not Folded", "count": 1, "last_used": NOW }]
            }),
        ])
        .collect();
    std::fs::create_dir_all(temp.file().parent().unwrap()).unwrap();
    std::fs::write(
        temp.file(),
        serde_json::json!({ "version": 1, "items": items }).to_string(),
    )
    .unwrap();
    let (loaded, problem) = Opened::load(temp.file(), NOW);
    assert_eq!(problem, None);
    assert_eq!(loaded.items.len(), CAP);
    assert!(loaded
        .items
        .iter()
        .all(|used| used.picks.len() <= PICKS_PER_ITEM));
    assert!(!loaded
        .items
        .iter()
        .any(|used| used.item == path(&format!(r"C:\{CAP}.txt"))));
    assert!(!loaded.items.iter().any(|used| used.item == path("")));
    let app = loaded
        .items
        .iter()
        .find(|used| used.item == app("aumid:x"))
        .unwrap();
    assert!(app.picks.is_empty());
}

#[test]
fn a_missing_file_is_empty_and_a_corrupt_one_is_a_problem_until_the_next_save() {
    let temp = Temp::new();
    let (opened, problem) = Opened::load(temp.file(), NOW);
    assert_eq!((opened.snapshot().is_empty(), problem), (true, None));
    std::fs::create_dir_all(temp.file().parent().unwrap()).unwrap();
    for text in [
        "not json",
        r#"{ "version": 1 }"#,
        r#"{ "version": 2, "items": [] }"#,
        r#"{ "version": 1, "items": [{ "item": { "folder": "x" }, "count": 1, "last_used": 0 }] }"#,
    ] {
        std::fs::write(temp.file(), text).unwrap();
        let (mut opened, problem) = Opened::load(temp.file(), NOW);
        let problem = problem.unwrap_or_else(|| panic!("{text}: no problem"));
        assert!(problem.contains("ui-opened.json"), "{problem}");
        assert!(opened.snapshot().is_empty());
        assert_eq!(std::fs::read_to_string(temp.file()).unwrap(), text);
        open(&mut opened, app("aumid:x"), None, NOW);
        let (loaded, problem) = Opened::load(temp.file(), NOW);
        assert_eq!((loaded.items.len(), problem), (1, None));
    }
}

#[test]
fn clearing_deletes_the_file_and_a_failed_delete_keeps_the_items() {
    let temp = Temp::new();
    let (mut opened, _) = Opened::load(temp.file(), NOW);
    open(&mut opened, app("aumid:x"), None, NOW);
    opened.clear().unwrap();
    assert!(opened.snapshot().is_empty());
    assert!(!temp.file().exists());

    open(&mut opened, app("aumid:x"), None, NOW);
    std::fs::remove_file(temp.file()).unwrap();
    std::fs::create_dir(temp.file()).unwrap();
    std::fs::write(temp.file().join("inside"), "keeps the folder").unwrap();
    assert!(opened.clear().is_err());
    assert!(!opened.snapshot().is_empty());
}

#[test]
fn with_the_history_off_a_clear_deletes_the_file_alone() {
    let temp = Temp::new();
    let (mut opened, _) = Opened::load(temp.file(), NOW);
    open(&mut opened, app("aumid:x"), None, NOW);
    drop(opened);
    clear(None, Some(&temp.file())).unwrap();
    assert!(!temp.file().exists());
    clear(None, None).unwrap();
}

#[test]
fn a_failed_save_is_returned_and_memory_is_still_updated() {
    let temp = Temp::new();
    std::fs::create_dir_all(&temp.0).unwrap();
    std::fs::write(temp.0.join("Compass"), "a file").unwrap();
    let (mut opened, _) = Opened::load(temp.file(), NOW);
    assert!(opened.record(app("aumid:x"), None, NOW));
    assert!(opened.save().is_err());
    assert!(!opened.snapshot().is_empty());
}

const DATA: &str = r"C:\Users\someone\AppData\Local\Compass";

#[test]
fn the_file_sits_beside_the_flag_history_or_its_fixture() {
    assert_eq!(
        path_from(None, Some(Path::new(DATA))),
        Some(Path::new(DATA).join("ui-opened.json"))
    );
    let fixture = r"D:\repo\.tools\ui-test\ui-history.json";
    assert_eq!(
        path_from(Some(fixture.into()), Some(Path::new(DATA))),
        Some(PathBuf::from(format!("{fixture}.opened.json")))
    );
    assert_eq!(
        path_from(Some(OsString::new()), Some(Path::new(DATA))),
        path_from(None, Some(Path::new(DATA)))
    );
    assert_eq!(path_from(None, None), None);
}
