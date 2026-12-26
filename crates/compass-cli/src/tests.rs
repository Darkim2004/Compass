use super::*;

fn parse(arguments: &[&str]) -> Args {
    Args::try_parse_from(std::iter::once("compass").chain(arguments.iter().copied())).unwrap()
}

#[test]
fn type_takes_extensions_and_ext_is_an_alias() {
    assert_eq!(
        parse(&["x", "--type", "pdf,docx"]).extensions,
        ["pdf", "docx"]
    );
    assert_eq!(parse(&["x", "--ext", "pdf"]).extensions, ["pdf"]);
    assert_eq!(
        parse(&["x", "--type", "pdf", "--ext", "md"]).extensions,
        ["pdf", "md"]
    );
    assert!(check_extensions(&parse(&["x", "--type", "pdf"]).extensions).is_ok());
}

#[test]
fn kind_takes_the_kind_and_defaults_to_files() {
    assert_eq!(parse(&["x"]).kind.kind, "file");
    assert_eq!(parse(&["x", "--kind", "dir"]).kind.kind, "dir");
    assert_eq!(parse(&["x", "--kind", "folder"]).kind.kind, "dir");
    assert_eq!(parse(&["x", "--kind", "any"]).kind.kind, "any");
    let image = parse(&["x", "--kind", "image"]).kind;
    assert_eq!(
        (image.kind, image.category),
        ("file", Some(input::Category::Image))
    );
    assert!(Args::try_parse_from(["compass", "x", "--kind", "pdf"]).is_err());
}

#[test]
fn status_prints_the_documented_fields_at_the_top_level() {
    let status = compass_service::Status {
        indexed_entries: 2,
        complete: true,
        last_full_scan_unix: Some(1_795_000_000),
        last_update_unix: None,
        scan_in_progress: false,
        warnings: Vec::new(),
        last_rescan_reason: None,
        indexing: false,
        conditions: Vec::new(),
        unopened: None,
        volumes: vec![compass_service::VolumeStatus {
            path: "C:/".into(),
            state: compass_service::VolumeState::Ready,
            ..Default::default()
        }],
        limited: true,
    };
    let printed: serde_json::Value =
        serde_json::from_str(&status_output(Reply::Status(status), None).unwrap()).unwrap();
    let fields: Vec<&str> = printed
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    for field in [
        "indexed_entries",
        "complete",
        "last_full_scan_unix",
        "last_update_unix",
        "scan_in_progress",
        "indexing",
        "warnings",
        "conditions",
        "last_rescan_reason",
        "volumes",
        "limited",
    ] {
        assert!(fields.contains(&field), "{field} in {fields:?}");
    }
    let volume = serde_json::json!({
        "path": "C:/",
        "state": "ready",
        "complete": false,
        "files": 0,
        "folders": 0,
        "metadata_pending": false,
        "followed": "unknown",
        "denied": 0,
        "last_caught_up_unix": null,
        "last_update_unix": null,
        "last_scan_unix": null,
    });
    assert_eq!(printed["volumes"], serde_json::json!([volume]));
    assert_eq!(printed["complete"], true);
    assert_eq!(printed["indexed_entries"], 2);
}

#[test]
fn a_newer_version_is_an_info_condition_that_keeps_the_status_complete() {
    let status = |warnings: Vec<String>| compass_service::Status {
        indexed_entries: 2,
        complete: true,
        last_full_scan_unix: None,
        last_update_unix: None,
        scan_in_progress: false,
        warnings,
        last_rescan_reason: None,
        indexing: false,
        conditions: Vec::new(),
        unopened: None,
        volumes: Vec::new(),
        limited: false,
    };
    let note = || {
        Some(Condition::info(
            compass_core::condition::code::UPDATE_AVAILABLE,
            "Compass 9.0.0 is available",
        ))
    };
    let printed: serde_json::Value =
        serde_json::from_str(&status_output(Reply::Status(status(Vec::new())), note()).unwrap())
            .unwrap();
    assert_eq!(printed["complete"], true);
    assert_eq!(printed["conditions"][0]["code"], "update.available");
    assert_eq!(printed["conditions"][0]["severity"], "info");
    let printed: serde_json::Value = serde_json::from_str(
        &status_output(Reply::Status(status(vec!["old".into()])), note()).unwrap(),
    )
    .unwrap();
    let codes: Vec<&str> = printed["conditions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|condition| condition["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["legacy", "update.available"]);
}

#[test]
fn status_and_rebuild_report_errors_and_unexpected_replies() {
    let error = || Reply::Error("administrator privileges are required".into());
    for result in [
        status_output(error(), None).map(drop),
        rebuild_output(error()).map(drop),
    ] {
        assert_eq!(
            result.unwrap_err().to_string(),
            "administrator privileges are required"
        );
    }
    assert!(status_output(Reply::Ack, None).is_err());
    assert!(rebuild_output(Reply::Search(Response::default())).is_err());
    assert_eq!(
        rebuild_output(Reply::Ack).unwrap(),
        "Rebuild started; `compass status` shows its progress."
    );
}

const TODAY: (i32, u32, u32) = (2026, 11, 19);

fn search(arguments: &[&str]) -> Result<Search> {
    let today = NaiveDate::from_ymd_opt(TODAY.0, TODAY.1, TODAY.2).unwrap();
    search_request(parse(arguments), today, Some("C:\\Users\\A"))
}

fn sent(arguments: &[&str]) -> SearchRequest {
    let search = search(arguments).unwrap();
    assert_eq!(search.note, None, "{arguments:?}");
    search.request.expect("a request is sent")
}

#[test]
fn searches_are_ranked_and_fuzzy_by_default() {
    let request = sent(&["report"]);
    assert!(request.rank && request.fuzzy);
    assert_eq!(request.kind, "file");
    assert_eq!(request.limit, None);
    for arguments in [
        &["*.pdf"][..],
        &["rep?rt"],
        &["report.pdf", "--exact"],
        &["--type", "iso"],
        &[""],
    ] {
        let request = sent(arguments);
        assert!(request.rank && !request.fuzzy, "{arguments:?}");
    }
    let request = sent(&["report", "--no-rank"]);
    assert!(!request.rank && !request.fuzzy);
    let request = sent(&["report", "--no-fuzzy"]);
    assert!(request.rank && !request.fuzzy);
    let request = sent(&["report", "--no-rank", "--fuzzy"]);
    assert!(!request.rank && request.fuzzy);
    assert_eq!(sent(&["report", "--rank", "--fuzzy"]), sent(&["report"]));
    assert_eq!(
        sent(&["setings", "--max-edits", "1"]).max_edits,
        Some(1),
        "the default fuzzy takes an edit budget"
    );
}

#[test]
fn several_unquoted_words_are_one_query_matched_word_by_word() {
    let request = sent(&["report", "q3"]);
    assert_eq!(request.query.as_deref(), Some("report q3"));
    assert!(request.multi_word && request.rank && request.fuzzy);
    assert_eq!(sent(&["report q3"]), request);
    assert_eq!(sent(&["report", "--limit", "5", "q3"]).query, request.query);
    assert_eq!(
        sent(&["status", "report"]).query.as_deref(),
        Some("status report"),
        "the words left after `compass search`"
    );
    assert!(!sent(&["report", "q3", "--no-multi-word"]).multi_word);
    assert!(
        sent(&["*.pdf"]).multi_word,
        "the core ignores it for wildcards"
    );
    assert_eq!(sent(&["--type", "iso"]).query, None);
    let empty = sent(&["", "--exact"]);
    assert_eq!(empty.query.as_deref(), Some(""));
    assert!(empty.exact);
    let words = vec!["a"; 257];
    assert!(search(&words[..256]).is_ok());
    assert!(search(&words).is_err(), "at most 256 words");
    assert!(search(&[&words[..], &["--no-multi-word"]].concat()).is_ok());
}

#[test]
fn contradictory_or_misplaced_switches_are_refused() {
    for arguments in [
        &["x", "--fuzzy", "--no-fuzzy"][..],
        &["x", "--rank", "--no-rank"],
        &["x", "--exact", "--fuzzy"],
        &["x", "--no-fuzzy", "--max-edits", "1"],
        &["x", "--size", "1", "--size", "2"],
    ] {
        let parsed =
            Args::try_parse_from(std::iter::once("compass").chain(arguments.iter().copied()));
        assert!(parsed.is_err(), "{arguments:?}");
    }
    for arguments in [
        &["*.pdf", "--fuzzy"][..],
        &["--type", "iso", "--fuzzy"],
        &["*.pdf", "--max-edits", "1"],
        &["x", "--no-rank", "--max-edits", "1"],
    ] {
        assert!(search(arguments).is_err(), "{arguments:?}");
    }
}

#[test]
fn the_launchers_names_are_aliases() {
    assert_eq!(
        sent(&["x", "--in", "C:\\Work"]),
        sent(&["x", "--under", "C:\\Work"])
    );
    assert_eq!(sent(&["x", "--case"]), sent(&["x", "--case-sensitive"]));
    assert_eq!(
        sent(&["x", "--attributes", "hidden,!system"]),
        sent(&["x", "--attr", "hidden,!system"])
    );
}

#[test]
fn shared_values_are_resolved_before_sending() {
    let request = sent(&["x", "--modified", "7d", "--created", "today"]);
    assert_eq!(request.modified.as_deref(), Some(">=2026-11-13"));
    assert_eq!(request.created.as_deref(), Some("=2026-11-19"));
    assert_eq!(
        sent(&["x", "--modified", ">=2026-01-15"])
            .modified
            .as_deref(),
        Some(">=2026-01-15")
    );
    assert!(search(&["x", "--modified", "0d"]).is_err());

    let absolute = |path: &str| {
        std::path::absolute(path)
            .unwrap()
            .to_string_lossy()
            .into_owned()
    };
    let documents = format!("{}Documents", std::path::MAIN_SEPARATOR);
    assert_eq!(
        sent(&["x", "--under", &format!("~{documents}")]).under,
        Some(absolute(&format!("C:\\Users\\A{documents}")))
    );
    assert_eq!(
        sent(&["x", "--in", "~"]).under,
        Some(absolute("C:\\Users\\A"))
    );

    let request = sent(&["x", "--kind", "image"]);
    assert_eq!(request.kind, "file");
    assert_eq!(request.extensions, input::Category::Image.extensions());
    assert_eq!(sent(&["x", "--kind", "folder"]).kind, "dir");
}

#[cfg(windows)]
#[test]
fn a_folder_is_sent_as_it_is_named() {
    let under = |typed: &str| sent(&["x", "--under", typed]).under.unwrap();
    for (typed, named) in [
        ("C:\\x\\folder.", "C:\\x\\folder."),
        ("C:\\x\\folder ", "C:\\x\\folder "),
        ("C:/x/folder./sub", "C:\\x\\folder.\\sub"),
        ("C:\\a\\..\\folder.\\.\\sub", "C:\\folder.\\sub"),
        ("C:\\..\\folder.", "C:\\folder."),
        ("C:\\x\\D:sub\\folder.", "C:\\x\\D:sub\\folder."),
        ("\\\\server\\share\\folder.", "\\\\server\\share\\folder."),
        ("~\\folder.", "C:\\Users\\A\\folder."),
    ] {
        assert_eq!(under(typed), named, "{typed:?}");
    }
    let here = std::env::current_dir().unwrap();
    assert_eq!(under("folder."), here.join("folder.").to_str().unwrap());
    let above = here.parent().unwrap().join("folder.");
    assert_eq!(under("..\\folder."), above.to_str().unwrap());
    for typed in [
        ".",
        "C:",
        "\\x",
        "C:\\a\\..\\b",
        "\\\\server",
        "\\\\?\\C:\\x.",
    ] {
        let read = std::path::absolute(typed).unwrap();
        assert_eq!(under(typed), read.to_str().unwrap(), "{typed:?}");
    }
    assert_eq!(under("\\\\?\\C:\\a\\..\\b"), "\\\\?\\C:\\b");
}

#[cfg(not(windows))]
#[test]
fn a_folder_is_sent_without_the_steps_back_up_in_it() {
    let under = |typed: &str| sent(&["x", "--under", typed]).under.unwrap();
    for (typed, named) in [
        ("/a/b/..", "/a"),
        ("/a/../b./c", "/b./c"),
        ("/..", "/"),
        ("/a/b/", "/a/b/"),
        ("/a\\b/c ", "/a\\b/c "),
    ] {
        assert_eq!(under(typed), named, "{typed:?}");
    }
    let here = std::env::current_dir().unwrap();
    let above = here.parent().unwrap();
    assert_eq!(under("."), here.to_str().unwrap());
    assert_eq!(under(".."), above.to_str().unwrap());
    assert_eq!(under("../x"), above.join("x").to_str().unwrap());
}

#[cfg(unix)]
const ODD: (&[u8], &str) = (b"/w/caf\xE9.txt", "/w/caf\u{10f0e9}.txt");
// On Windows, an unpaired surrogate as Rust encodes it, in three bytes.
#[cfg(windows)]
const ODD: (&[u8], &str) = (b"C:\\w\\caf\xED\xA0\x80.txt", "C:\\w\\caf\u{10f000}.txt");

#[test]
fn a_path_that_is_not_unicode_is_exact_for_programs_and_readable_for_people() {
    let (exact, text) = ODD;
    let mut response = Response::new(vec![compass_core::Entry {
        path: text.into(),
        name: "x".into(),
        size: None,
        created: None,
        modified: None,
        is_dir: false,
        attributes: 0,
        access: Default::default(),
        inode: 0,
        linked: false,
    }]);
    response.warnings = vec![format!("cannot scan {text}")];
    let written = |format| {
        let mut out = Vec::new();
        write_results(&mut out, &response, format).unwrap();
        out
    };
    let readable = text.replace(|character| character >= '\u{10f000}', "\u{fffd}");
    assert_eq!(
        written(Format::Print0 { exact: true }),
        [exact, b"\0"].concat()
    );
    assert_eq!(
        written(Format::Print0 { exact: false }),
        format!("{readable}\0").as_bytes()
    );
    assert_eq!(written(Format::Lines), format!("{readable}\n").as_bytes());
    let value: serde_json::Value = serde_json::from_slice(&written(Format::Json)).unwrap();
    assert_eq!(value["entries"][0]["path"], text);
    let mut err = Vec::new();
    write_warnings(&mut err, &response).unwrap();
    assert_eq!(
        String::from_utf8(err).unwrap(),
        format!("compass: cannot scan {readable}\n")
    );
}

#[test]
fn a_folder_that_is_not_unicode_is_sent_as_the_index_knows_it() {
    let (_, text) = ODD;
    let raw = native::path(Path::new(text)).into_owned();
    let copied_from_json = native::typed(text.as_ref()).into_owned();
    let given_by_the_shell = native::typed(raw.as_os_str()).into_owned();
    let below = |folder: &str, rest: &str| format!("{folder}{}{rest}", std::path::MAIN_SEPARATOR);
    for typed in [copied_from_json, given_by_the_shell] {
        assert_eq!(sent(&["x", "--under", &typed]).under.unwrap(), text);
        let up = below(&typed, "..");
        let parent = Path::new(text).parent().unwrap().to_str().unwrap();
        assert_eq!(sent(&["x", "--under", &up]).under.unwrap(), parent);
        let dotted = below(&typed, "a.");
        assert_eq!(
            sent(&["x", "--under", &dotted]).under.unwrap(),
            below(text, "a.")
        );
    }
}

#[test]
fn a_category_and_the_types_intersect() {
    let search_ = search(&["x", "--kind", "image", "--type", "png,pdf"]).unwrap();
    let request = search_.request.unwrap();
    assert_eq!(request.extensions, ["png"]);
    let note = search_.note.unwrap();
    assert_eq!(
        note.code,
        compass_core::condition::code::QUERY_EXTENSIONS_EXCLUDED
    );
    assert_eq!(note.severity, compass_core::Severity::Info);

    let none = search(&["x", "--kind", "image", "--type", "pdf"]).unwrap();
    assert_eq!(none.request, None);
    assert!(none.note.is_some());
    assert!(search(&["x", "--kind", "image", "--type", "pdf", "--size", ">10XB"]).is_err());

    let response = with_note(Response::new(Vec::new()), none.note);
    assert_eq!(exit_code(&response), 1);
    let mut err = Vec::new();
    write_warnings(&mut err, &response).unwrap();
    assert_eq!(
        String::from_utf8(err).unwrap(),
        "compass: The type pdf is not in the image category, so nothing can match.\n"
    );
    let mut json = Vec::new();
    write_results(&mut json, &response, Format::Json).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(value["conditions"][0]["code"], "query.extensions_excluded");
    assert_eq!(value["entries"], serde_json::json!([]));
}

#[test]
fn the_old_type_values_are_refused_with_a_hint() {
    for kind in ["file", "dir", "any"] {
        let error = check_extensions(&parse(&["x", "--type", kind]).extensions)
            .unwrap_err()
            .to_string();
        assert!(error.contains(&format!("--kind {kind}")), "{error}");
    }
    assert!(check_extensions(&parse(&["x", "--type", ".dir"]).extensions).is_ok());
    assert!(check_extensions(&parse(&["x", "--type", "dir,pdf"]).extensions).is_ok());
}

#[test]
fn json_carries_the_conditions_and_text_and_exit_codes_are_unchanged() {
    use compass_core::condition::code;
    use compass_core::Condition;

    let entry = |path: &str| compass_core::Entry {
        path: path.into(),
        name: path.rsplit('\\').next().unwrap().into(),
        size: Some(1),
        created: None,
        modified: None,
        is_dir: false,
        attributes: 0,
        access: Default::default(),
        inode: 0,
        linked: false,
    };
    let response = Response {
        entries: vec![entry("C:\\w\\a.txt")],
        complete: false,
        warnings: vec!["cannot scan C:\\w\\private: Access is denied".into()],
        indexing: false,
        conditions: vec![Condition::warning(
            code::SCAN_ACCESS_DENIED,
            "cannot scan C:\\w\\private: Access is denied",
        )
        .with_path("C:\\w\\private")],
        ..Response::new(Vec::new())
    };

    let mut json = Vec::new();
    write_results(&mut json, &response, Format::Json).unwrap();
    let value: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(value["conditions"][0]["code"], "scan.access_denied");
    assert_eq!(value["conditions"][0]["severity"], "warning");
    assert_eq!(value["warnings"][0], response.warnings[0]);

    let mut text = Vec::new();
    write_results(&mut text, &response, Format::Lines).unwrap();
    assert_eq!(String::from_utf8(text).unwrap(), "C:\\w\\a.txt\n");
    let mut err = Vec::new();
    write_warnings(&mut err, &response).unwrap();
    assert_eq!(
        String::from_utf8(err).unwrap(),
        "compass: cannot scan C:\\w\\private: Access is denied\n"
    );

    assert_eq!(exit_code(&response), 3);
    let complete = Response {
        complete: true,
        ..response.clone()
    };
    assert_eq!(exit_code(&complete), 0);
    let empty = Response {
        entries: Vec::new(),
        ..complete
    };
    assert_eq!(exit_code(&empty), 1);
}

#[test]
fn an_index_that_is_still_changing_is_told_once_on_standard_error() {
    use compass_core::condition::code;
    use compass_core::Condition;

    let told = |complete: bool, indexing: bool, conditions: Vec<Condition>| {
        let response = Response {
            complete,
            indexing,
            warnings: conditions.iter().map(|one| one.message.clone()).collect(),
            conditions,
            ..Response::new(Vec::new())
        };
        let mut err = Vec::new();
        write_warnings(&mut err, &response).unwrap();
        String::from_utf8(err).unwrap()
    };
    let changing =
        "compass: the index is still being built or updated; some files may be missing\n";
    let denied = || Condition::warning(code::SCAN_ACCESS_DENIED, "denied");
    let loading = Condition::info(code::INDEX_LOADING, "loading");
    assert_eq!(told(true, false, Vec::new()), "");
    assert_eq!(told(false, true, Vec::new()), changing);
    assert_eq!(told(false, true, vec![loading]), "compass: loading\n");
    assert_eq!(told(false, false, vec![denied()]), "compass: denied\n");
    assert_eq!(
        told(false, true, vec![denied()]),
        format!("compass: denied\n{changing}")
    );
}
