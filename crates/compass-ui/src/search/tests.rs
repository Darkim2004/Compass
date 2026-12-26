use super::*;
use std::sync::mpsc;

fn context() -> Context<'static> {
    Context {
        today: chrono::NaiveDate::from_ymd_opt(2026, 11, 19).unwrap(),
        home: Some("C:\\Users\\A"),
        fuzzy: true,
        multi_word: true,
        limit: 50,
    }
}

fn build_request(query: &str) -> SearchRequest {
    match plan(query_syntax::parse(query, &context(), false)) {
        Ok(planned) => planned.request,
        Err(outcome) => panic!("{query:?}: {outcome:?}"),
    }
}

#[test]
fn what_is_not_sent_has_its_outcome() {
    let outcome = |text: &str| plan(query_syntax::parse(text, &context(), false)).unwrap_err();
    assert_eq!(outcome(""), Outcome::Empty);
    assert_eq!(outcome(":typ"), Outcome::Empty);
    assert!(matches!(
        outcome("x :size >1XB y"),
        Outcome::Invalid {
            code: code::QUERY_INVALID,
            ..
        }
    ));
    let Outcome::Ok {
        entries,
        complete,
        conditions,
        ..
    } = outcome("x :kind image :type pdf")
    else {
        panic!();
    };
    assert!(entries.is_empty() && complete);
    assert_eq!(conditions[0].code, code::QUERY_EXTENSIONS_EXCLUDED);
    let Planned { apps, notes, .. } = plan(query_syntax::parse(
        "x :kind dir :kind file",
        &context(),
        false,
    ))
    .unwrap();
    assert!(apps);
    assert_eq!(notes[0].code, code::QUERY_FLAG_REPEATED);
}

#[test]
fn wildcards_are_the_cores() {
    let index = compass_core::SearchIndex::new(Vec::new());
    for character in ['*', '?', '[', '{'] {
        let mut request = build_request("abc");
        request.query = Some(format!("ab{character}c"));
        assert!(has_wildcard(request.query.as_deref().unwrap()));
        assert!(index.search(&request).is_err(), "{character}");
    }
    assert!(!has_wildcard("a]b}c"));
    assert!(index.search(&build_request("a]b}c")).is_ok());
}

fn kind(outcome: &Outcome) -> (&'static str, Severity) {
    match outcome {
        Outcome::Invalid { code, severity, .. }
        | Outcome::NotRunning { code, severity, .. }
        | Outcome::NotResponding { code, severity, .. }
        | Outcome::Failed { code, severity, .. } => (code, *severity),
        other => panic!("not a failure: {other:?}"),
    }
}

#[test]
fn failures_are_told_apart_by_type_whatever_their_text() {
    let io = |kind| anyhow::Error::from(std::io::Error::from(kind));
    let missing = io(std::io::ErrorKind::NotFound).context("the pipe has vanished");
    assert!(matches!(failure(&missing), Outcome::NotRunning { .. }));
    assert_eq!(
        kind(&failure(&missing)),
        (code::SERVICE_NOT_RUNNING, Severity::Fatal)
    );
    let stalled = io(std::io::ErrorKind::TimedOut).context("anything at all");
    assert!(matches!(failure(&stalled), Outcome::NotResponding { .. }));
    assert_eq!(
        kind(&failure(&stalled)),
        (code::SERVICE_NOT_RESPONDING, Severity::Fatal)
    );
    let worded = anyhow::anyhow!("the Compass service did not reply within 2 s");
    assert_eq!(
        kind(&failure(&worded)),
        (code::SERVICE_ERROR, Severity::Error)
    );
    let denied = io(std::io::ErrorKind::PermissionDenied);
    assert!(matches!(failure(&denied), Outcome::Failed { .. }));
    assert_eq!(
        kind(&failure(&denied)),
        (code::SERVICE_ERROR, Severity::Error)
    );
    assert_eq!(
        kind(&Outcome::invalid("bad filter".into())),
        (code::QUERY_INVALID, Severity::Error)
    );
    assert_eq!(
        kind(&Outcome::unreachable(
            Unreachable::Refused,
            "owned by someone else".into()
        )),
        (code::SERVICE_REFUSED, Severity::Fatal)
    );
    assert_eq!(
        kind(&Outcome::unreachable(
            Unreachable::NotAdmitted,
            "not in the group".into()
        )),
        (code::SERVICE_NOT_ADMITTED, Severity::Fatal)
    );
}

#[test]
fn a_reply_is_one_flat_object_tagged_with_its_status() {
    let reply = SearchReply {
        seq: 7,
        generation: 2,
        outcome: Outcome::Ok {
            entries: vec![Row {
                path: r"C:\a\b.txt".into(),
                name: "b.txt".into(),
                is_dir: false,
                attributes: 2,
                modified: None,
                app: false,
                setting: None,
            }],
            complete: false,
            warnings: vec!["scanning".into()],
            indexing: true,
            conditions: vec![Condition::info(code::INDEX_LOADING, "scanning")],
        },
    };
    assert_eq!(
        serde_json::to_value(&reply).unwrap(),
        serde_json::json!({
            "seq": 7,
            "generation": 2,
            "status": "ok",
            "entries": [{
                "path": r"C:\a\b.txt", "name": "b.txt", "is_dir": false,
                "attributes": 2, "modified": null
            }],
            "complete": false,
            "warnings": ["scanning"],
            "indexing": true,
            "conditions": [{
                "severity": "info", "code": "index.loading", "message": "scanning",
                "count": 1
            }],
        })
    );
    let reply = SearchReply {
        seq: 8,
        generation: 0,
        outcome: Outcome::unreachable(Unreachable::NotRunning, "no pipe".into()),
    };
    assert_eq!(
        serde_json::to_value(&reply).unwrap(),
        serde_json::json!({
            "seq": 8, "generation": 0, "status": "not_running", "message": "no pipe",
            "severity": "fatal", "code": "service.not_running"
        })
    );
    let reply = SearchReply {
        seq: 9,
        generation: 0,
        outcome: Outcome::Empty,
    };
    assert_eq!(
        serde_json::to_value(&reply).unwrap(),
        serde_json::json!({ "seq": 9, "generation": 0, "status": "empty" })
    );
}

use crate::catalog::{App, APPS_FOLDER};
use crate::windows_settings::{Destination, Level, Place, Symbol};
use compass_core::path_identity_key;

const NOTEPAD_EXE: &str = "C:\\Program Files\\WindowsApps\\Microsoft.WindowsNotepad_11.2609.11.0_x64__8wekyb3d8bbwe\\Notepad\\Notepad.exe";
const NOTEPAD_ALIAS: &str = "C:\\Users\\A\\AppData\\Local\\Microsoft\\WindowsApps\\notepad.exe";

fn app(name: &str, launch_name: &str, keys: &[&str], duplicates: &[&str]) -> App {
    App {
        id: path_identity_key(launch_name),
        name: name.into(),
        launch_name: launch_name.into(),
        aumid: Some(launch_name.into()),
        packaged: launch_name.contains('!'),
        target: None,
        arguments: String::new(),
        keys: keys.iter().map(|key| (*key).to_owned()).collect(),
        duplicates: duplicates
            .iter()
            .map(|path| path_identity_key(path))
            .collect(),
    }
}

fn catalog() -> Catalog {
    Catalog::new(
        vec![
            app(
                "Blocco note",
                "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App",
                &["Notepad"],
                &[NOTEPAD_EXE, NOTEPAD_ALIAS],
            ),
            app(
                "Terminale",
                "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App",
                &[],
                &["C:\\Users\\A\\AppData\\Local\\Microsoft\\WindowsApps\\wt.exe"],
            ),
            app("Discord", "com.squirrel.Discord.Discord", &[], &[]),
            app("Google Chrome", "Chrome", &[], &[]),
            app("Impostazioni", "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel", &["settings", "SystemSettings"], &[]),
        ],
        Vec::new(),
    )
}

fn scorer(query: &str) -> Scorer {
    Scorer::new(&build_request(query)).unwrap()
}

fn file(path: &str) -> Row {
    Row {
        path: path.into(),
        name: path.rsplit('\\').next().unwrap().into(),
        is_dir: false,
        attributes: 0,
        modified: None,
        app: false,
        setting: None,
    }
}

fn service(query: &str, paths: &[&str]) -> Vec<Row> {
    let scorer = scorer(query);
    let mut rows: Vec<Row> = paths.iter().map(|path| file(path)).collect();
    rows.sort_by_key(|row| Reverse(scorer.score(&row.path, &row.name, false, 0, None).unwrap()));
    rows
}

fn merged(query: &str, paths: &[&str], limit: usize) -> Vec<String> {
    merge(
        service(query, paths),
        Vec::new(),
        &catalog(),
        &[],
        &scorer(query),
        &Lifts::default(),
        limit,
    )
    .into_iter()
    .map(|row| {
        if row.app {
            format!("app {}", row.name)
        } else {
            row.path
        }
    })
    .collect()
}

#[test]
fn an_app_takes_the_place_of_its_verified_duplicates_only() {
    let rows = merged(
        "notepad",
        &[
            "C:\\Windows\\System32\\notepad.exe",
            "C:\\Windows\\notepad.exe",
            NOTEPAD_ALIAS,
            NOTEPAD_EXE,
            "C:\\Users\\A\\Documents\\notepad tips.txt",
        ],
        50,
    );
    assert_eq!(
        rows,
        [
            "app Blocco note",
            "C:\\Windows\\notepad.exe",
            "C:\\Windows\\System32\\notepad.exe",
            "C:\\Users\\A\\Documents\\notepad tips.txt",
        ]
    );
}

#[test]
fn an_app_row_launches_through_the_apps_folder() {
    let rows = merge(
        Vec::new(),
        Vec::new(),
        &catalog(),
        &[],
        &scorer("settings"),
        &Lifts::default(),
        50,
    );
    assert_eq!(
        rows,
        [Row {
            path: APPS_FOLDER.to_owned() + "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel",
            name: "Impostazioni".into(),
            is_dir: false,
            attributes: 0,
            modified: None,
            app: true,
            setting: None,
        }]
    );
    assert_eq!(
        serde_json::to_value(&rows[0]).unwrap()["app"],
        serde_json::json!(true)
    );
}

#[test]
fn an_app_found_only_through_a_duplicate_takes_its_place() {
    let rows = merged(
        "wt",
        &[
            "C:\\Users\\A\\AppData\\Local\\Microsoft\\WindowsApps\\wt.exe",
            "C:\\Projects\\wt-notes.txt",
        ],
        50,
    );
    assert_eq!(rows, ["app Terminale", "C:\\Projects\\wt-notes.txt"]);
}

#[test]
fn files_without_evidence_stay_files() {
    let paths = [
        "C:\\Users\\A\\AppData\\Local\\Discord\\Update.exe",
        "C:\\Users\\A\\AppData\\Local\\slack\\Update.exe",
    ];
    let rows = merged("update", &paths, 50);
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| !row.starts_with("app ")), "{rows:?}");
}

#[test]
fn an_empty_catalog_changes_nothing() {
    let rows = service("notepad", &[NOTEPAD_ALIAS, "C:\\Windows\\notepad.exe"]);
    assert_eq!(
        merge(
            rows.clone(),
            Vec::new(),
            &Catalog::default(),
            &[],
            &scorer("notepad"),
            &Lifts::default(),
            50
        ),
        rows
    );
}

#[test]
fn the_rows_keep_their_order_and_the_limit_holds() {
    let paths = [
        "C:\\a\\note.txt",
        "C:\\a\\b\\notes.txt",
        "C:\\notepad-plus.exe",
        "C:\\x\\y\\z\\notebook.md",
        "C:\\Windows\\notepad.exe",
    ];
    let service_order: Vec<String> = service("note", &paths)
        .into_iter()
        .map(|row| row.path)
        .collect();
    let rows = merged("note", &paths, 50);
    let files: Vec<&String> = rows.iter().filter(|row| !row.starts_with("app ")).collect();
    assert_eq!(files, service_order.iter().collect::<Vec<_>>());
    assert!(rows.contains(&"app Blocco note".to_owned()), "{rows:?}");
    for limit in [0, 1, 3] {
        assert_eq!(merged("note", &paths, limit).len(), limit);
    }
}

#[test]
fn a_typo_in_one_word_of_an_app_name_finds_it() {
    let apps = |query: &str| -> Vec<String> {
        merge(
            Vec::new(),
            Vec::new(),
            &catalog(),
            &[],
            &scorer(query),
            &Lifts::default(),
            50,
        )
        .into_iter()
        .map(|row| row.name)
        .collect()
    };
    assert_eq!(apps("chorme"), ["Google Chrome"]);
    assert_eq!(apps("gogle"), ["Google Chrome"]);
    assert_eq!(apps("blocco ntoe"), ["Blocco note"]);
    assert!(apps("hc").is_empty());
    assert!(apps("xyzzy").is_empty());
    let words_of = |name| words(name).collect::<Vec<_>>();
    assert_eq!(words_of("Visual Studio Code"), ["Visual", "Studio", "Code"]);
    assert!(words_of("Discord").is_empty());
    assert_eq!(words_of("Python 3.14"), ["Python", "3", "14"]);
}

#[test]
fn several_words_find_an_app_in_any_order() {
    let catalog = Catalog::new(
        vec![
            app("Visual Studio Code", "Microsoft.VisualStudioCode", &[], &[]),
            app("Firefox", "Mozilla.Firefox", &[], &[]),
        ],
        Vec::new(),
    );
    let apps = |query: &str| -> Vec<String> {
        merge(
            Vec::new(),
            Vec::new(),
            &catalog,
            &[],
            &scorer(query),
            &Lifts::default(),
            50,
        )
        .into_iter()
        .map(|row| row.name)
        .collect()
    };
    assert_eq!(apps("visual code"), ["Visual Studio Code"]);
    assert_eq!(apps("code visual"), ["Visual Studio Code"]);
    assert_eq!(apps("firefox lnk"), ["Firefox"]);
}

const NOW: i64 = 1_800_000_000;

fn lifts_after(opens: &[(Item, Option<&str>)], typed: &str) -> Lifts {
    let mut opened = opened::Opened::empty();
    for (item, query) in opens {
        opened.record(item.clone(), *query, NOW);
    }
    Lifts::new(&opened.snapshot().weights(Some(typed), NOW))
}

#[test]
fn a_pick_crosses_a_match_class_and_uses_do_not() {
    let catalog = Catalog::new(
        vec![
            app(
                "Phone Link",
                "Microsoft.YourPhone_8wekyb3d8bbwe!App",
                &[],
                &[],
            ),
            app("Adobe Photoshop 2025", "com.adobe.photoshop", &[], &[]),
        ],
        Vec::new(),
    );
    let photoshop = Item::App(path_identity_key("com.adobe.photoshop"));
    let first = |opens: &[(Item, Option<&str>)]| {
        let lifts = lifts_after(opens, "ph");
        merge(
            Vec::new(),
            Vec::new(),
            &catalog,
            &[],
            &scorer("ph"),
            &lifts,
            50,
        )[0]
        .name
        .clone()
    };
    assert_eq!(first(&[]), "Phone Link");
    let used = vec![(photoshop.clone(), None); 100];
    assert_eq!(lifts_after(&used, "ph").of(&photoshop), USE_MAX);
    assert_eq!(first(&used), "Phone Link");
    assert_eq!(
        first(&[(photoshop.clone(), Some("ph"))]),
        "Adobe Photoshop 2025"
    );
    assert_eq!(first(&[(photoshop, Some("PH "))]), "Adobe Photoshop 2025");
}

#[test]
fn a_remembered_file_outside_the_rows_comes_back_only_through_also() {
    let query = "report";
    let rows = service(query, &["C:\\report.txt", "C:\\a\\report-2025.txt"]);
    let far = "C:\\Deep\\Er\\annual report.docx";
    let lifts = lifts_after(&[(Item::Path(far.into()), Some(query))], query);
    let shown = |extras: Vec<Row>| -> Vec<String> {
        merge(
            rows.clone(),
            extras,
            &Catalog::default(),
            &[],
            &scorer(query),
            &lifts,
            2,
        )
        .into_iter()
        .map(|row| row.path)
        .collect()
    };
    assert_eq!(
        shown(Vec::new()),
        ["C:\\report.txt", "C:\\a\\report-2025.txt"]
    );
    let reported = if cfg!(windows) {
        "c:\\deep\\er\\annual report.docx".to_owned()
    } else {
        far.to_owned()
    };
    assert_eq!(
        shown(vec![file(&reported), file("C:\\report.txt")]),
        ["C:\\report.txt", reported.as_str()]
    );
}

#[test]
fn an_extra_keeps_its_own_score_whatever_came_before() {
    let scorer = scorer("report");
    let score = |row: &Row| scorer.score(&row.path, &row.name, false, 0, None).unwrap();
    let row = file("C:\\report.txt");
    let low = file("C:\\x\\myreport.txt");
    let high = file("C:\\x\\report2.txt");
    assert!(score(&low) + 1 < score(&high) && score(&high) < score(&row));
    let lift = score(&row) - score(&high) + 1;
    let lifts = Lifts(HashMap::from([(
        Item::Path(path_identity_key(&high.path)),
        lift,
    )]));
    let shown = merge(
        vec![row],
        vec![low, high.clone()],
        &Catalog::default(),
        &[],
        &scorer,
        &lifts,
        1,
    );
    assert_eq!(shown, [high]);
}

#[test]
fn the_paths_asked_for_are_the_lifted_ones_that_fit() {
    let long = |letter: char| format!("C:\\{}\\x.txt", letter.to_string().repeat(400 * 1024));
    let weight = |item: Item, uses: f64| Weight {
        item,
        uses,
        picks: 0.0,
    };
    let weights = [
        weight(Item::Path(long('a')), 1.0),
        weight(Item::Path(long('b')), 3.0),
        weight(Item::App("chrome".into()), 5.0),
        weight(Item::Path(long('c')), 2.0),
        weight(Item::Path("C:\\faded.txt".into()), 0.0),
    ];
    let lifts = Lifts::new(&weights);
    assert_eq!(also_paths(&weights, &lifts), [long('b'), long('c')]);
}

struct Random(u64);

impl Random {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) % bound as u64) as usize
    }
}

#[test]
fn the_lifted_top_limit_is_exact() {
    let query = "note";
    let scorer = scorer(query);
    let names = [
        "note", "Notes", "notebook", "my note", "keynote", "nte", "denote", "notepad", "note 2",
        "x-note", "ntoe",
    ];
    let folders = ["C:\\", "C:\\a\\", "C:\\a\\b\\c\\", "D:\\work\\"];
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    for _ in 0..500 {
        let mut candidates: Vec<(i32, i32, Row)> = (0..1 + random.below(40))
            .filter_map(|index| {
                let name = names[random.below(names.len())];
                let folder = folders[random.below(folders.len())];
                let row = file(&format!("{folder}{name} {index}.txt"));
                let score = scorer.score(&row.path, &row.name, false, 0, None)?;
                let lift = match random.below(3) {
                    0 => 1 + random.below((PICK_MAX + USE_MAX) as usize) as i32,
                    _ => 0,
                };
                Some((score, lift, row))
            })
            .collect();
        candidates.sort_by_key(|&(score, _, _)| Reverse(score));
        let limit = random.below(11);
        let rows: Vec<Row> = candidates
            .iter()
            .take(limit)
            .map(|(_, _, row)| row.clone())
            .collect();
        let mut extras: Vec<&(i32, i32, Row)> =
            candidates.iter().filter(|(_, lift, _)| *lift > 0).collect();
        extras.sort_by_key(|&&(_, lift, _)| Reverse(lift));
        let lifts = Lifts(
            extras
                .iter()
                .map(|(_, lift, row)| (Item::Path(path_identity_key(&row.path)), *lift))
                .collect(),
        );
        let extras = extras.into_iter().map(|(_, _, row)| row.clone()).collect();
        let lifted: HashMap<&str, i32> = candidates
            .iter()
            .map(|(score, lift, row)| (row.path.as_str(), score + lift))
            .collect();
        let shown = merge(
            rows,
            extras,
            &Catalog::default(),
            &[],
            &scorer,
            &lifts,
            limit,
        );
        let distinct: HashSet<&str> = shown.iter().map(|row| row.path.as_str()).collect();
        assert_eq!(distinct.len(), shown.len());
        let shown: Vec<i32> = shown.iter().map(|row| lifted[row.path.as_str()]).collect();
        let mut expected: Vec<i32> = lifted.values().copied().collect();
        expected.sort_by_key(|&score| Reverse(score));
        expected.truncate(limit);
        assert_eq!(shown, expected);
    }
}

fn windows_setting(id: &str, names: &[&str], words: &[&str]) -> WindowsSetting {
    let (page, target) = match id.split_once('/') {
        Some((page, target)) => (page, Some(target.to_owned())),
        None => (id, None),
    };
    WindowsSetting {
        id: id.into(),
        page_name: target.is_some().then(|| "The page".to_owned()),
        destination: Destination::Settings(vec![Place {
            level: Level::Page,
            page: page.into(),
            target,
        }]),
        names: names.iter().map(|name| (*name).to_owned()).collect(),
        words: words.iter().map(|word| (*word).to_owned()).collect(),
        symbol: Some(Symbol {
            glyph: '\u{E7F4}',
            own_font: true,
        }),
    }
}

fn panel(id: &str, name: &str, tool: Option<&str>) -> WindowsSetting {
    WindowsSetting {
        destination: Destination::ControlPanel {
            item: vec![0, 0],
            task: tool.is_some(),
        },
        symbol: None,
        page_name: tool.map(str::to_owned),
        ..windows_setting(id, &[name], &[])
    }
}

struct Shown<'a> {
    query: &'a str,
    apps: Vec<App>,
    settings: Vec<WindowsSetting>,
    rows: Vec<Row>,
    lifts: Lifts,
}

impl<'a> Shown<'a> {
    fn of(query: &'a str, settings: Vec<WindowsSetting>, rows: Vec<Row>) -> Self {
        Self {
            query,
            apps: Vec::new(),
            settings,
            rows,
            lifts: Lifts::default(),
        }
    }

    fn rows(mut self, limit: usize) -> Vec<Row> {
        let request = build_request(self.query);
        let scorer = Scorer::new(&request).unwrap();
        let score = |row: &Row| {
            scorer.score(
                &row.path,
                &row.name,
                row.is_dir,
                row.attributes,
                row.modified,
            )
        };
        self.rows.sort_by_key(|row| Reverse(score(row).unwrap()));
        let settings = WindowsSettings { all: self.settings };
        let found = find_settings(&settings, &scorer, &request);
        let catalog = Catalog::new(self.apps, Vec::new());
        merge(
            self.rows,
            Vec::new(),
            &catalog,
            &found,
            &scorer,
            &self.lifts,
            limit,
        )
    }

    fn paths(self) -> Vec<String> {
        self.rows(50).into_iter().map(|row| row.path).collect()
    }
}

fn recent(path: &str) -> Row {
    Row {
        modified: Some(frecency::unix_now()),
        ..file(path)
    }
}

fn hidden(row: Row) -> Row {
    Row {
        attributes: 2,
        ..row
    }
}

fn deep(depth: usize, name: &str) -> String {
    format!("C:\\{}{name}", "f\\".repeat(depth - 2))
}

#[test]
fn an_equal_match_shows_apps_pages_tools_files_then_single_settings_and_tasks() {
    for (query, name) in [
        ("display", "Display"),
        ("disp", "Display"),
        ("play", "Display"),
        ("color", "Display color"),
        ("display color", "Display color"),
        ("color display", "Display color"),
    ] {
        let best = recent(&format!("C:\\{name}.txt"));
        let worst = file(&deep(12, &format!("{name}.md")));
        let shown = Shown {
            apps: vec![app(name, "Display.App", &[], &[])],
            ..Shown::of(
                query,
                vec![
                    windows_setting("Page/Single", &[name], &[]),
                    panel("{task}", name, Some("The tool")),
                    panel("::{tool}", name, None),
                    windows_setting("Page", &[name], &[]),
                ],
                vec![best.clone(), worst.clone()],
            )
        };
        assert_eq!(
            shown.paths(),
            [
                &format!("{APPS_FOLDER}Display.App"),
                "settings:Page",
                "settings:::{tool}",
                &best.path,
                &worst.path,
                "settings:Page/Single",
                "settings:{task}",
            ],
            "{query}"
        );
    }
}

#[test]
fn a_page_comes_before_a_tool_with_a_shorter_name() {
    let settings = vec![
        panel("::{power}", "Power Options", None),
        windows_setting("Power", &["Power, sleep, and battery settings"], &[]),
    ];
    assert_eq!(
        Shown::of("power", settings, Vec::new()).paths(),
        ["settings:Power", "settings:::{power}"]
    );
}

#[test]
fn a_tool_named_as_the_query_follows_the_page_that_holds_it_in_its_name() {
    let files = || {
        vec![
            file("C:\\a\\mouse.txt"),
            file("C:\\a\\mousepad.txt"),
            recent("C:\\mouses.txt"),
        ]
    };
    for page in ["Mouse settings", "Impostazioni del mouse", "Mouse"] {
        for query in ["mouse", "Mouse ", ":no-multi-word mouse", ":no-fuzzy mouse"] {
            let settings = vec![
                panel("::{mouse}", "Mouse", None),
                windows_setting("Mouse", &[page], &[]),
                windows_setting("Other", &["Impostazioni del nuovo mouse"], &[]),
            ];
            let paths = Shown::of(query, settings, files()).paths();
            let place = |path: &str| paths.iter().position(|one| one == path).unwrap();
            let page_place = place("settings:Mouse");
            assert_eq!(
                place("settings:::{mouse}"),
                page_place + 1,
                "{page} {query}"
            );
            assert!(page_place < place("C:\\mouses.txt"), "{page} {query}");
            assert!(page_place < place("C:\\a\\mousepad.txt"), "{page} {query}");
            if page != "Mouse" {
                assert!(place("C:\\a\\mouse.txt") < page_place, "{page} {query}");
            }
        }
    }
}

#[test]
fn a_page_that_does_not_hold_the_query_in_its_name_leaves_the_tool_alone() {
    let score = |query: &str, name: &str, page: Option<WindowsSetting>| {
        let mut all = vec![panel("::{tool}", name, None)];
        all.extend(page);
        let request = build_request(query);
        let settings = WindowsSettings { all };
        let found = find_settings(&settings, &Scorer::new(&request).unwrap(), &request);
        (found[0].score, found.len())
    };
    for (query, name, page) in [
        (
            "mouse",
            "Mouse",
            windows_setting("Page", &["Devices"], &["mouse"]),
        ),
        (
            "fonts",
            "Fonts",
            windows_setting("Page", &["Font settings"], &[]),
        ),
        (
            "internet options",
            "Internet Options",
            windows_setting("Page", &["Options of the internet"], &[]),
        ),
    ] {
        let (alone, _) = score(query, name, None);
        assert_eq!(score(query, name, Some(page)), (alone, 2), "{query}");
    }
}

#[test]
fn a_pick_puts_a_tool_above_the_page_even_for_its_own_name() {
    let mut opened = opened::Opened::empty();
    opened.record(Item::Setting("::{mouse}".into()), Some("mouse"), 1_000);
    let weights = opened.snapshot().weights(Some("mouse"), 1_000);
    let shown = Shown {
        lifts: Lifts::new(&weights),
        ..Shown::of(
            "mouse",
            vec![
                windows_setting("Mouse", &["Mouse settings"], &[]),
                panel("::{mouse}", "Mouse", None),
            ],
            vec![file("C:\\mouse.txt")],
        )
    };
    assert_eq!(
        shown.paths(),
        ["settings:::{mouse}", "C:\\mouse.txt", "settings:Mouse"]
    );
}

#[test]
fn hidden_and_noisy_files_come_after_single_settings_but_for_the_known_overlaps() {
    let order = |query: &str, row: Row| {
        let path = row.path.clone();
        let setting = vec![windows_setting("Page/Single", &["Display"], &[])];
        let paths = Shown::of(query, setting, vec![row]).paths();
        assert_eq!(paths.len(), 2);
        paths[0] != path
    };
    let setting_first = |row| order("display", row);
    assert!(setting_first(hidden(file("C:\\Display.txt"))));
    assert!(setting_first(hidden(recent("C:\\a\\b\\c\\d\\Display.txt"))));
    assert!(setting_first(recent("C:\\node_modules\\Display.txt")));
    assert!(!setting_first(hidden(recent("C:\\Display.txt"))));
    assert!(!setting_first(hidden(file("C:\\Display"))));
    assert!(!setting_first(file(&deep(16, "Display.txt"))));
    assert!(setting_first(file(&deep(17, "Display.txt"))));
}

#[test]
fn a_loose_program_counts_as_an_app() {
    let program = recent("C:\\Display.exe");
    let shown = Shown::of(
        "display",
        vec![windows_setting("Page", &["Display"], &[])],
        vec![program.clone()],
    );
    assert_eq!(shown.paths(), [program.path.as_str(), "settings:Page"]);
}

#[test]
fn a_better_match_beats_the_order_of_the_kinds() {
    let shown = Shown {
        apps: vec![app("My displays", "Tool", &[], &[])],
        ..Shown::of(
            "display",
            vec![
                windows_setting("Page", &["Display options"], &[]),
                windows_setting("Page/Single", &["Display"], &[]),
            ],
            vec![recent("C:\\displays.txt")],
        )
    };
    assert_eq!(
        shown.paths(),
        [
            "settings:Page/Single",
            "settings:Page",
            "C:\\displays.txt",
            &format!("{APPS_FOLDER}Tool"),
        ]
    );
}

#[test]
fn the_word_settings_puts_no_page_above_a_file_of_that_name() {
    let shown = Shown::of(
        "settings",
        vec![
            windows_setting("Mouse", &["Mouse settings"], &[]),
            windows_setting("Sound", &["Settings for sound"], &[]),
        ],
        vec![file("C:\\Users\\A\\project\\settings.json")],
    );
    assert_eq!(
        shown.paths(),
        [
            "C:\\Users\\A\\project\\settings.json",
            "settings:Sound",
            "settings:Mouse",
        ]
    );
}

#[test]
fn a_hidden_search_word_ranks_two_classes_lower_and_is_never_dropped() {
    let page = || {
        vec![windows_setting(
            "Network",
            &["Ethernet"],
            &["wlan", "wireless adapter"],
        )]
    };
    let files = || vec![file("C:\\a\\my wlan.txt"), file("C:\\a\\xwlanx.txt")];
    assert_eq!(
        Shown::of("wlan", page(), files()).paths(),
        [
            "settings:Network",
            "C:\\a\\my wlan.txt",
            "C:\\a\\xwlanx.txt"
        ]
    );
    assert_eq!(
        Shown::of("wireless", page(), vec![file("C:\\a\\xwirelessx.txt")]).paths(),
        ["settings:Network", "C:\\a\\xwirelessx.txt"]
    );
    let rows = Shown::of("apter", page(), Vec::new()).rows(50);
    assert_eq!(rows[0].name, "Ethernet");
    assert!(Shown::of("wlam", page(), Vec::new()).paths().is_empty());
}

#[test]
fn the_name_that_matches_best_is_the_one_shown() {
    let shown = |query| {
        let names = ["Turn on night light", "Night light", "Blue light"];
        let setting = windows_setting("Display/Night", &names, &["warm colors"]);
        let rows = Shown::of(query, vec![setting], Vec::new()).rows(50);
        rows.into_iter().map(|row| row.name).collect::<Vec<_>>()
    };
    assert_eq!(shown("night light"), ["Night light"]);
    assert_eq!(shown("blue"), ["Blue light"]);
    assert_eq!(shown("light"), ["Turn on night light"]);
    assert_eq!(shown("warm"), ["Turn on night light"]);
}

#[test]
fn a_typo_in_one_word_of_a_page_name_finds_it_and_a_slash_costs_nothing() {
    let page = |name| vec![windows_setting("Page", &[name], &[])];
    let found = |query, name| !Shown::of(query, page(name), Vec::new()).paths().is_empty();
    assert!(found("bluetoth", "Bluetooth & devices"));
    assert!(found("devises", "Bluetooth & devices"));
    let score = |name| {
        let settings = WindowsSettings { all: page(name) };
        let request = build_request("sleep");
        find_settings(&settings, &Scorer::new(&request).unwrap(), &request)[0].score
    };
    assert_eq!(score("Sleep/hibernate"), score("Sleep hibernate"));
}

#[test]
fn a_typo_in_one_word_of_any_name_of_a_page_finds_it_under_that_name() {
    let names = ["Network options", "Ethernet connection"];
    let shown = |id| {
        let setting = windows_setting(id, &names, &[]);
        let rows = Shown::of("ethrnet", vec![setting], Vec::new()).rows(50);
        rows.into_iter().map(|row| row.name).collect::<Vec<_>>()
    };
    assert_eq!(shown("Page"), ["Ethernet connection"]);
    assert!(shown("Page/Setting").is_empty());
}

#[test]
fn a_setting_row_carries_its_page_and_its_symbol() {
    let settings = vec![windows_setting("Display/Night", &["Night light"], &[])];
    let rows = Shown::of("night", settings, Vec::new()).rows(50);
    assert_eq!(
        serde_json::to_value(&rows[0]).unwrap(),
        serde_json::json!({
            "path": "settings:Display/Night",
            "name": "Night light",
            "is_dir": false,
            "attributes": 0,
            "modified": null,
            "setting": { "page": "The page", "symbol": "\u{E7F4}", "own_font": true },
        })
    );
    let plain = serde_json::to_value(file("C:\\a.txt")).unwrap();
    assert_eq!(plain.get("setting"), None);
}

#[test]
fn a_control_panel_row_has_no_symbol_and_a_task_names_its_tool() {
    let settings = vec![
        panel("::{mouse}", "Mouse", None),
        panel("{speed}", "Change the mouse speed", Some("Mouse")),
    ];
    let rows = Shown::of("mouse", settings, Vec::new()).rows(50);
    let setting = |row: &Row| serde_json::to_value(row).unwrap()["setting"].clone();
    assert_eq!(rows[0].path, "settings:::{mouse}");
    assert_eq!(
        setting(&rows[0]),
        serde_json::json!({ "page": null, "symbol": null, "own_font": false })
    );
    assert_eq!(
        setting(&rows[1]),
        serde_json::json!({ "page": "Mouse", "symbol": null, "own_font": false })
    );
}

#[test]
fn a_pick_lifts_a_setting_and_it_is_never_asked_of_the_service() {
    let item = Item::Setting("Display/Night".into());
    let mut opened = opened::Opened::empty();
    opened.record(item, Some("nig"), 1_000);
    let weights = opened.snapshot().weights(Some("nig"), 1_000);
    let lifts = Lifts::new(&weights);
    assert!(also_paths(&weights, &lifts).is_empty());
    let shown = Shown {
        lifts,
        ..Shown::of(
            "nig",
            vec![
                windows_setting("Nightly", &["Nightly builds"], &[]),
                windows_setting("Display/Night", &["Turn on night light"], &[]),
            ],
            vec![file("C:\\nights.txt")],
        )
    };
    assert_eq!(
        shown.paths(),
        [
            "settings:Display/Night",
            "settings:Nightly",
            "C:\\nights.txt"
        ]
    );
}

#[test]
fn settings_compete_inside_the_limit_and_leave_the_files_in_order() {
    let settings = || {
        (0..4)
            .map(|index| windows_setting(&format!("P{index}"), &[&format!("Note {index}")], &[]))
            .collect::<Vec<_>>()
    };
    let files = || {
        vec![
            file("C:\\note.txt"),
            file("C:\\notes.txt"),
            file("C:\\a\\notes.txt"),
            file("C:\\my note.txt"),
        ]
    };
    let all: Vec<String> = Shown::of("note", settings(), files()).paths();
    let of_files: Vec<&String> = all.iter().filter(|path| path.starts_with('C')).collect();
    assert_eq!(
        of_files,
        [
            "C:\\note.txt",
            "C:\\notes.txt",
            "C:\\a\\notes.txt",
            "C:\\my note.txt"
        ]
    );
    for limit in 0..=all.len() {
        let mut held = files();
        held.truncate(limit);
        let top = Shown::of("note", settings(), held).rows(limit);
        let top: Vec<String> = top.into_iter().map(|row| row.path).collect();
        assert_eq!(top, all[..limit]);
    }
}

#[test]
fn file_searches_are_told_from_app_names() {
    for query in ["notepad.exe", "report.PDF", "node.js", "*.rs", "a?c"] {
        assert!(is_file_search(query), "{query}");
    }
    for query in [
        "notepad",
        "python 3.14",
        ".gitignore",
        "v1.2",
        "settings",
        "a. b",
    ] {
        assert!(!is_file_search(query), "{query}");
    }
}

struct Held {
    searcher: Searcher,
    starts: mpsc::Receiver<String>,
    release: mpsc::Sender<()>,
    answers: mpsc::Receiver<Answer>,
}

fn held() -> Held {
    let (started, starts) = mpsc::channel::<String>();
    let (release, released) = mpsc::channel::<()>();
    let (delivered, answers) = mpsc::channel::<Answer>();
    let searcher = Searcher::with(
        move |job| {
            let answer = match job {
                Job::Search { seq, text, .. } => {
                    started.send(text.clone()).unwrap();
                    Answer::Search(SearchReply {
                        seq,
                        generation: 0,
                        outcome: Outcome::invalid(text),
                    })
                }
                Job::Probe { seq } => {
                    started.send(format!("probe {seq}")).unwrap();
                    Answer::Service(ServiceReply {
                        seq,
                        state: ServiceState::Ok,
                    })
                }
            };
            released.recv().unwrap();
            answer
        },
        move |answer| delivered.send(answer).unwrap(),
    )
    .unwrap();
    Held {
        searcher,
        starts,
        release,
        answers,
    }
}

const WAIT: Duration = Duration::from_secs(10);

fn search_seq(answer: Answer) -> (u64, Outcome) {
    match answer {
        Answer::Search(reply) => (reply.seq, reply.outcome),
        other => panic!("{other:?}"),
    }
}

#[test]
fn only_the_newest_waiting_request_is_run() {
    let held = held();
    held.searcher.submit(1, "d".into(), false);
    assert_eq!(held.starts.recv_timeout(WAIT).unwrap(), "d");
    held.searcher.submit(2, "di".into(), false);
    held.searcher.submit(3, "dis".into(), false);
    held.release.send(()).unwrap();
    assert_eq!(search_seq(held.answers.recv_timeout(WAIT).unwrap()).0, 1);
    assert_eq!(held.starts.recv_timeout(WAIT).unwrap(), "dis");
    held.release.send(()).unwrap();
    assert_eq!(
        search_seq(held.answers.recv_timeout(WAIT).unwrap()),
        (3, Outcome::invalid("dis".into()))
    );
    assert!(held.starts.try_recv().is_err());
    assert!(held.answers.try_recv().is_err());
}

#[test]
fn a_newer_probe_replaces_an_older_waiting_one() {
    let held = held();
    held.searcher.probe(1);
    assert_eq!(held.starts.recv_timeout(WAIT).unwrap(), "probe 1");
    held.searcher.probe(2);
    held.searcher.probe(3);
    held.release.send(()).unwrap();
    assert!(matches!(
        held.answers.recv_timeout(WAIT).unwrap(),
        Answer::Service(ServiceReply { seq: 1, .. })
    ));
    assert_eq!(held.starts.recv_timeout(WAIT).unwrap(), "probe 3");
    held.release.send(()).unwrap();
    assert!(matches!(
        held.answers.recv_timeout(WAIT).unwrap(),
        Answer::Service(ServiceReply { seq: 3, .. })
    ));
    assert!(held.starts.try_recv().is_err());
    assert!(held.answers.try_recv().is_err());
}

#[test]
fn a_waiting_search_runs_before_a_waiting_probe() {
    let held = held();
    held.searcher.submit(1, "first".into(), false);
    assert_eq!(held.starts.recv_timeout(WAIT).unwrap(), "first");
    held.searcher.probe(2);
    held.searcher.submit(3, "second".into(), false);
    held.release.send(()).unwrap();
    assert_eq!(held.starts.recv_timeout(WAIT).unwrap(), "second");
    held.release.send(()).unwrap();
    assert_eq!(held.starts.recv_timeout(WAIT).unwrap(), "probe 2");
    held.release.send(()).unwrap();
    let seqs: Vec<u64> = (0..3)
        .map(|_| match held.answers.recv_timeout(WAIT).unwrap() {
            Answer::Search(reply) => reply.seq,
            Answer::Service(reply) => reply.seq,
        })
        .collect();
    assert_eq!(seqs, [1, 3, 2]);
}

#[test]
fn a_probe_tells_unreachable_from_answering_by_error_type() {
    let io = |kind| anyhow::Error::from(std::io::Error::from(kind));
    let down = |code, error: anyhow::Error| {
        let state = classify(&Err(error));
        let ServiceState::Down {
            severity,
            code: found,
            ..
        } = state
        else {
            panic!("{state:?}");
        };
        assert_eq!((severity, found), (Severity::Fatal, code));
    };
    down(
        code::SERVICE_NOT_RUNNING,
        io(std::io::ErrorKind::NotFound).context("anything"),
    );
    down(
        code::SERVICE_NOT_RESPONDING,
        io(std::io::ErrorKind::TimedOut).context("the pipe has vanished"),
    );
    assert_eq!(classify(&Ok(Reply::Error("busy".into()))), ServiceState::Ok);
    assert_eq!(
        classify(&Err(io(std::io::ErrorKind::PermissionDenied))),
        ServiceState::Ok
    );
    assert_eq!(
        classify(&Err(anyhow::anyhow!("the Compass service is not running"))),
        ServiceState::Ok
    );
}

#[test]
fn a_service_reply_is_one_flat_object_tagged_with_its_state() {
    let up = ServiceReply {
        seq: 4,
        state: ServiceState::Ok,
    };
    assert_eq!(
        serde_json::to_value(&up).unwrap(),
        serde_json::json!({ "seq": 4, "state": "ok" })
    );
    let down = ServiceReply {
        seq: 5,
        state: ServiceState::Down {
            severity: Severity::Fatal,
            code: code::SERVICE_NOT_RESPONDING,
            message: "late".into(),
        },
    };
    assert_eq!(
        serde_json::to_value(&down).unwrap(),
        serde_json::json!({
            "seq": 5, "state": "down", "severity": "fatal",
            "code": "service.not_responding", "message": "late"
        })
    );
}

#[test]
fn live_options_count_a_generation_only_for_a_change() {
    let live = LiveOptions::new(Options {
        limit: 50,
        fuzzy: true,
        multi_word: true,
        windows_settings: true,
    });
    assert_eq!(live.get().1, 0);
    assert_eq!(live.update(|options| options.limit = 50), None);
    assert_eq!(live.update(|options| options.limit = 10), Some(1));
    assert_eq!(live.update(|options| options.fuzzy = false), Some(2));
    assert_eq!(live.update(|options| options.multi_word = true), None);
    assert_eq!(live.update(|options| options.multi_word = false), Some(3));
    let switch = |options: &mut Options| options.windows_settings = false;
    assert_eq!(live.update(switch), Some(4));
    assert_eq!(live.update(switch), None);
    assert_eq!(
        live.get(),
        (
            Options {
                limit: 10,
                fuzzy: false,
                multi_word: false,
                windows_settings: false,
            },
            4
        )
    );
}

#[test]
fn an_app_is_found_by_its_initials_and_by_continued_words() {
    let catalog = Catalog::new(
        vec![
            app("Visual Studio Code", "Microsoft.VisualStudioCode", &[], &[]),
            app("VSCode Tools", "Tools", &[], &[]),
            app("Google Chrome", "Chrome", &[], &[]),
        ],
        Vec::new(),
    );
    let shown = |query: &str, paths: &[&str]| -> Vec<String> {
        merge(
            service(query, paths),
            Vec::new(),
            &catalog,
            &[],
            &scorer(query),
            &Lifts::default(),
            50,
        )
        .into_iter()
        .map(|row| if row.app { row.name } else { row.path })
        .collect()
    };
    assert_eq!(
        shown("vsc", &["C:\\a\\vscode.svg", "C:\\a\\vsc"]),
        [
            "C:\\a\\vsc",
            "VSCode Tools",
            "Visual Studio Code",
            "C:\\a\\vscode.svg"
        ]
    );
    assert_eq!(
        shown("vscode", &["C:\\a\\vscode.svg"]),
        ["Visual Studio Code", "C:\\a\\vscode.svg", "VSCode Tools"]
    );
    assert_eq!(
        shown("gc", &["C:\\a\\gc.py", "C:\\a\\gcc.exe"]),
        ["C:\\a\\gc.py", "Google Chrome", "C:\\a\\gcc.exe"]
    );
    assert!(shown("vsc :exact", &[]).is_empty());
}
