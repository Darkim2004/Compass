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
        Ok((request, _, _)) => request,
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
    let (_, apps, notes) = plan(query_syntax::parse(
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
        kind(&Outcome::refused("owned by someone else".into())),
        (code::SERVICE_REFUSED, Severity::Fatal)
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
        outcome: Outcome::not_running("no pipe".into()),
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

use crate::catalog::App;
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
    }
}

fn service(query: &str, paths: &[&str]) -> Vec<Row> {
    let scorer = scorer(query);
    let mut rows: Vec<Row> = paths.iter().map(|path| file(path)).collect();
    rows.sort_by_key(|row| Reverse(scorer.score(&row.path, &row.name, false, 0, None).unwrap()));
    rows
}

fn merged(query: &str, paths: &[&str], limit: usize) -> Vec<String> {
    merge(service(query, paths), &catalog(), &scorer(query), limit)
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
    let rows = merge(Vec::new(), &catalog(), &scorer("settings"), 50);
    assert_eq!(
        rows,
        [Row {
            path: "shell:AppsFolder\\windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel".into(),
            name: "Impostazioni".into(),
            is_dir: false,
            attributes: 0,
            modified: None,
            app: true,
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
        merge(rows.clone(), &Catalog::default(), &scorer("notepad"), 50),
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
        merge(Vec::new(), &catalog(), &scorer(query), 50)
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
        merge(Vec::new(), &catalog, &scorer(query), 50)
            .into_iter()
            .map(|row| row.name)
            .collect()
    };
    assert_eq!(apps("visual code"), ["Visual Studio Code"]);
    assert_eq!(apps("code visual"), ["Visual Studio Code"]);
    assert_eq!(apps("firefox lnk"), ["Firefox"]);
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
    });
    assert_eq!(live.get().1, 0);
    assert_eq!(live.update(|options| options.limit = 50), None);
    assert_eq!(live.update(|options| options.limit = 10), Some(1));
    assert_eq!(live.update(|options| options.fuzzy = false), Some(2));
    assert_eq!(live.update(|options| options.multi_word = true), None);
    assert_eq!(live.update(|options| options.multi_word = false), Some(3));
    assert_eq!(
        live.get(),
        (
            Options {
                limit: 10,
                fuzzy: false,
                multi_word: false
            },
            3
        )
    );
}
