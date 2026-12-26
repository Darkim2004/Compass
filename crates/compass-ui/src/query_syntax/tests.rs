use super::*;
use crate::answer::answer;

const HOME: &str = if cfg!(windows) {
    "C:\\Users\\A"
} else {
    "/Users/A"
};

// The Windows paths of a text as this system writes them.
fn local(text: &str) -> String {
    if cfg!(windows) {
        text.to_owned()
    } else {
        text.replace("C:\\", "/").replace('\\', "/")
    }
}

fn context() -> Context<'static> {
    Context {
        today: NaiveDate::from_ymd_opt(2026, 11, 19).unwrap(),
        home: Some(HOME),
        fuzzy: true,
        multi_word: true,
        limit: 50,
    }
}

fn parsed(text: &str) -> Parsed {
    parse(text, &context(), false)
}

fn request(text: &str) -> SearchRequest {
    match parsed(text).plan {
        Plan::Search { request, .. } => *request,
        other => panic!("{text:?} planned {other:?}"),
    }
}

fn query(text: &str) -> Option<String> {
    request(text).query
}

fn plain(query: &str) -> SearchRequest {
    SearchRequest {
        query: Some(query.into()),
        fuzzy: true,
        kind: "any".into(),
        limit: Some(50),
        rank: true,
        multi_word: true,
        ..SearchRequest::default()
    }
}

#[test]
fn plain_text_is_a_ranked_fuzzy_request_for_everything() {
    assert_eq!(request("  discord "), plain("discord"));
    assert_eq!(query("my  file"), Some("my  file".into()));
    let off = Context {
        fuzzy: false,
        ..context()
    };
    let Plan::Search { request, apps, .. } = parse("discord", &off, false).plan else {
        panic!();
    };
    assert!(!request.fuzzy && apps);
    assert!(!request_of("*.rs").fuzzy);
    assert_eq!(parsed("").plan, Plan::Nothing);
    assert_eq!(parsed("  \t ").plan, Plan::Nothing);
}

fn request_of(text: &str) -> SearchRequest {
    request(text)
}

#[test]
fn flags_take_both_forms_and_every_alias() {
    for text in [
        ":type pdf",
        "--type pdf",
        ":ext pdf",
        "--ext pdf",
        ":TYPE pdf",
    ] {
        assert_eq!(request(text).extensions, ["pdf"], "{text}");
    }
    for text in [
        ":in ~\\Work",
        "--in ~\\Work",
        ":under ~\\Work",
        "--under ~\\Work",
    ] {
        assert_eq!(
            request(&local(text)).under,
            Some(local("C:\\Users\\A\\Work")),
            "{text}"
        );
    }
    for text in [
        ":case x",
        "--case x",
        "--case-sensitive x",
        ":case-sensitive x",
    ] {
        assert!(request(text).case_sensitive, "{text}");
    }
    for text in [":attr hidden", "--attributes hidden", ":attributes hidden"] {
        assert_eq!(request(text).attributes, ["hidden"], "{text}");
    }
    let all = request(
        "report :kind file :path *\\Work\\* :exact :size >10MB :created 7d \
             :modified >=2026-01-15 :attributes hidden,!system",
    );
    assert_eq!(
        all,
        SearchRequest {
            query: Some("report".into()),
            path: Some("*\\Work\\*".into()),
            exact: true,
            size: Some(">10MB".into()),
            created: Some(">=2026-11-13".into()),
            modified: Some(">=2026-01-15".into()),
            kind: "file".into(),
            attributes: vec!["hidden".into(), "!system".into()],
            limit: Some(50),
            rank: true,
            multi_word: true,
            ..SearchRequest::default()
        }
    );
}

#[test]
fn the_query_is_what_is_left() {
    assert_eq!(query("report :type pdf final"), Some("report final".into()));
    assert_eq!(query(":type pdf  report"), Some("report".into()));
    assert_eq!(query("\":type\""), Some(":type".into()));
    assert_eq!(query("\"my file\" :type pdf"), Some("my file".into()));
    assert_eq!(query("\"a\"b"), Some("ab".into()));
    assert_eq!(query("C:\\x"), Some("C:\\x".into()));
    assert_eq!(query(":)"), Some(":)".into()));
    assert_eq!(query("-v"), Some("-v".into()));
    assert_eq!(query("a :: b"), Some("a :: b".into()));
    let only = request(":type pdf");
    assert_eq!((only.query, only.fuzzy), (None, false));
}

#[test]
fn quoted_values_and_literal_backslashes() {
    assert_eq!(
        request(&local(":in \"C:\\My Files\" x")).under,
        Some(local("C:\\My Files"))
    );
    assert_eq!(request(":path \":type\" x").path.as_deref(), Some(":type"));
    let flags = parsed(":in :type pdf").flags;
    assert!(flags[0].draft && flags[0].problem.is_none());
    assert_eq!(request(":path \"a\\b\"").path.as_deref(), Some("a\\b"));
    assert_eq!(
        request(&local(":in \"C:\\My Fi")).under,
        Some(local("C:\\My Fi"))
    );
}

#[test]
fn chips_read_back_as_the_same_flag() {
    for text in [
        ":type pdf",
        "--ext pdf,docx",
        ":in \"C:\\My Files\"",
        ":in \":type\"",
        ":exact",
        "--case-sensitive",
        ":kind Folder",
        ":no-fuzzy",
        ":multi-word",
        "--no-multi-word",
    ] {
        let flags = parsed(text).flags;
        assert_eq!(flags.len(), 1, "{text}");
        let chip = &flags[0].chip;
        let again = parsed(chip).flags;
        assert_eq!(again.len(), 1, "{chip}");
        assert_eq!(again[0].chip, *chip);
        assert_eq!(
            (again[0].field, &again[0].value),
            (flags[0].field, &flags[0].value)
        );
    }
    assert_eq!(parsed("--ext pdf").flags[0].chip, ":type pdf");
    assert_eq!(parsed(":in \"C:\\x\"").flags[0].chip, ":in C:\\x");
}

#[test]
fn switches_and_fuzzy() {
    assert!(!request("report :exact").fuzzy);
    assert!(!request("report :exact :fuzzy").fuzzy);
    let off = Context {
        fuzzy: false,
        ..context()
    };
    let fuzzy = |text: &str, context: &Context| match parse(text, context, false).plan {
        Plan::Search { request, .. } => request.fuzzy,
        other => panic!("{other:?}"),
    };
    assert!(fuzzy("report :fuzzy", &off));
    assert!(!fuzzy("report :no-fuzzy", &context()));
    assert!(fuzzy("report", &context()));
    assert!(!fuzzy("report", &off));
    assert!(matches!(parsed("*.rs :fuzzy").plan, Plan::Invalid(_)));
}

#[test]
fn multi_word_follows_the_setting_and_the_switches() {
    let off = Context {
        multi_word: false,
        ..context()
    };
    let multi_word = |text: &str, context: &Context| match parse(text, context, false).plan {
        Plan::Search { request, .. } => request.multi_word,
        other => panic!("{other:?}"),
    };
    assert!(multi_word("visual code", &context()));
    assert!(!multi_word("visual code", &off));
    assert!(!multi_word("visual code :no-multi-word", &context()));
    assert!(multi_word("visual code :multi-word", &off));
    assert!(multi_word("visual code :no-multi-word :multi-word", &off));
    let repeated = parsed("x :multi-word :no-multi-word");
    assert_eq!(
        repeated
            .notes
            .iter()
            .map(|note| note.message.as_str())
            .collect::<Vec<_>>(),
        [":multi-word is given more than once; the last one counts."]
    );
    let words = vec!["a"; 257].join(" ");
    assert!(matches!(parsed(&words).plan, Plan::Invalid(_)));
    assert!(!multi_word(&format!("{words} :no-multi-word"), &context()));
}

#[test]
fn repeated_flags() {
    let repeated = parsed("x :kind dir :kind file :size >1 :size >2 :fuzzy :no-fuzzy");
    let Plan::Search { request: first, .. } = &repeated.plan else {
        panic!("{:?}", repeated.plan);
    };
    assert_eq!(first.kind, "file");
    assert_eq!(first.size.as_deref(), Some(">2"));
    assert!(!first.fuzzy);
    let notes: Vec<&str> = repeated
        .notes
        .iter()
        .map(|note| note.message.as_str())
        .collect();
    assert_eq!(
        notes,
        [
            ":kind is given more than once; the last one counts.",
            ":size is given more than once; the last one counts.",
            ":fuzzy is given more than once; the last one counts.",
        ]
    );
    assert!(repeated
        .notes
        .iter()
        .all(|note| note.code == code::QUERY_FLAG_REPEATED
            && note.severity == compass_core::Severity::Info));
    let lists = parsed(":type pdf :type docx,md :attr hidden :attr !system");
    let Plan::Search {
        request: listed, ..
    } = &lists.plan
    else {
        panic!();
    };
    assert_eq!(listed.extensions, ["pdf", "docx", "md"]);
    assert_eq!(listed.attributes, ["hidden", "!system"]);
    assert!(lists.notes.is_empty());
    assert_eq!(
        request(":kind dir :kind image").extensions,
        Category::Image.extensions()
    );
    assert_eq!(
        request(":kind image :kind dir").extensions,
        Vec::<String>::new()
    );
}

#[test]
fn a_category_and_types_intersect_and_an_empty_one_sends_nothing() {
    let kept = parsed(":kind image :type png,pdf");
    let Plan::Search { request, .. } = &kept.plan else {
        panic!();
    };
    assert_eq!(request.extensions, ["png"]);
    assert_eq!(kept.notes[0].code, code::QUERY_EXTENSIONS_EXCLUDED);
    let none = parsed("x :kind image :type pdf");
    assert_eq!(none.plan, Plan::NoMatch);
    assert_eq!(
        none.notes[0].message,
        "The type pdf is not in the image category, so nothing can match."
    );
    assert_eq!(parsed(":type pdf :kind image").plan, Plan::NoMatch);
}

#[test]
fn drafts_are_left_out_until_finished() {
    for text in [
        "report :typ",
        "report --ty",
        "report :mod",
        "report :",
        "report --",
    ] {
        let result = parsed(text);
        assert_eq!(
            result.plan,
            Plan::Search {
                request: Box::new(plain("report")),
                apps: true,
                settings: true
            },
            "{text}"
        );
        assert!(
            result.flags[0].draft && result.flags[0].problem.is_some(),
            "{text}"
        );
    }
    assert_eq!(query("\":typ\""), Some(":typ".into()));
    for text in ["report :type", "report :type ", "report :in  "] {
        let result = parsed(text);
        assert_eq!(
            result.plan,
            Plan::Search {
                request: Box::new(plain("report")),
                apps: true,
                settings: true
            },
            "{text}"
        );
        assert_eq!(result.flags[0].problem, None);
    }
    let typing = parsed("report :modified >=2026-");
    assert_eq!(
        typing.plan,
        Plan::Search {
            request: Box::new(plain("report")),
            apps: true,
            settings: true
        }
    );
    assert!(typing.flags[0].draft);
    assert!(typing.flags[0]
        .problem
        .as_deref()
        .unwrap()
        .starts_with(":modified >=2026-:"));
    assert!(matches!(
        parsed("report :modified >=2026- ").plan,
        Plan::Invalid(_)
    ));
    assert!(matches!(
        parse("report :modified >=2026-", &context(), true).plan,
        Plan::Invalid(_)
    ));
    assert!(matches!(parsed("report :typ x").plan, Plan::Invalid(_)));
    assert!(matches!(
        parse("report :typ", &context(), true).plan,
        Plan::Invalid(_)
    ));
    assert_eq!(parsed(":typ").plan, Plan::Nothing);
}

#[test]
fn invalid_values_are_refused_with_the_cores_message() {
    let invalid = |text: &str| match parsed(text).plan {
        Plan::Invalid(message) => message,
        other => panic!("{text:?} planned {other:?}"),
    };
    assert_eq!(
        invalid("x :size >10XB y"),
        ":size >10XB: unknown size unit 'XB'; expected B, KB, MB, GB, TB or KiB, MiB, GiB, TiB"
    );
    assert!(invalid("x :kind pdf y").starts_with(":kind pdf: unknown kind 'pdf'"));
    assert!(invalid("x :attr shiny y").contains("unknown attribute"));
    assert!(invalid("x :created 0d y").contains("covers no time"));
    assert_eq!(
        invalid("x :in Work y"),
        format!(":in takes a full folder path, such as {FOLDER_EXAMPLES}")
    );
    assert!(invalid("x :type , y").contains("needs a value"));
    assert!(invalid("x :size >1XB :kind pdf y").starts_with(":size"));
    let homeless = Context {
        home: None,
        ..context()
    };
    assert!(matches!(
        parse(":in ~/x y", &homeless, false).plan,
        Plan::Invalid(_)
    ));
}

#[cfg(not(windows))]
#[test]
fn folders_are_full_paths() {
    for folder in ["/", "/home/a", "//x", "/a\\b"] {
        assert_eq!(
            request(&format!(":in {folder}")).under.as_deref(),
            Some(folder)
        );
    }
    assert_eq!(request(":in ~").under.as_deref(), Some(HOME));
    for typed in ["C:", "C:\\x", "\\\\server\\share", "~\\x", "a/b"] {
        let plan = parsed(&format!("x :in {typed} y")).plan;
        assert!(matches!(plan, Plan::Invalid(_)), "{typed}: {plan:?}");
    }
}

#[cfg(windows)]
#[test]
fn folders_are_full_paths() {
    assert_eq!(request(":in C:").under.as_deref(), Some("C:\\"));
    assert_eq!(request(":in d:\\").under.as_deref(), Some("d:\\"));
    assert_eq!(
        request(":in \\\\server\\share").under.as_deref(),
        Some("\\\\server\\share")
    );
    assert_eq!(request(":in ~").under.as_deref(), Some(HOME));
}

#[test]
fn which_filters_keep_the_apps() {
    let apps = |text: &str| match parsed(text).plan {
        Plan::Search { apps, .. } => apps,
        other => panic!("{text:?} planned {other:?}"),
    };
    for text in [
        "notepad",
        "notepad :kind file",
        "notepad :kind any",
        "notepad :kind app",
        ":kind app",
        "notepad :exact",
        "notepad :case",
        "notepad :no-fuzzy",
    ] {
        assert!(apps(text), "{text}");
    }
    for text in [
        "notepad :kind dir",
        "notepad :kind image",
        "notepad :type exe",
        "notepad :kind app :type exe",
        "notepad :in C:\\",
        "notepad :path x",
        "notepad :size >1",
        "notepad :created today",
        "notepad :modified 7d",
        "notepad :attr hidden",
        "notepad.exe",
        "note*",
    ] {
        assert!(!apps(&local(text)), "{text}");
    }
    assert_eq!(request(":kind app").extensions, Category::App.extensions());
}

#[test]
fn only_plain_text_keeps_the_windows_settings() {
    let settings = |text: &str| match parsed(text).plan {
        Plan::Search { settings, .. } => settings,
        other => panic!("{text:?} planned {other:?}"),
    };
    for text in [
        "display",
        "display :kind any",
        "display :exact",
        "display :case",
    ] {
        assert!(settings(text), "{text}");
    }
    for text in [
        "display :kind file",
        "display :kind app",
        "display :kind dir",
        "display :type txt",
        "display :in C:\\",
        "display.txt",
        "disp*",
    ] {
        assert!(!settings(&local(text)), "{text}");
    }
}

#[test]
fn every_built_request_passes_the_core_validation() {
    let index = SearchIndex::new(Vec::new());
    for text in [
        "a",
        "ab",
        "abc",
        "*.rs",
        "repo?t",
        "[ab]c",
        "{a,b}",
        "a*b?c",
        "C:\\x",
        ":)",
        "\"q\"",
        "caf\u{e9}",
        "a b c",
        "]",
        "}",
        ":type pdf",
        ":kind app",
        "x :exact",
        "x :case :fuzzy",
        ":modified today",
        ":in ~ x",
        "\"",
        "\"\"",
        ":in \"",
        "x :size >1KB :attr !hidden",
    ] {
        for fuzzy in [true, false] {
            for settled in [true, false] {
                let context = Context { fuzzy, ..context() };
                if let Plan::Search { request, .. } = parse(text, &context, settled).plan {
                    if let Err(error) = index.search(&request) {
                        panic!("{text:?} (fuzzy {fuzzy}) was refused: {error:#}");
                    }
                }
            }
        }
    }
}

#[test]
fn spans_cover_the_flag_and_its_value() {
    let text = "report :type pdf :in \"C:\\My Files\" :exact";
    let flags = parsed(text).flags;
    let spans: Vec<&str> = flags.iter().map(|flag| &text[flag.span.clone()]).collect();
    assert_eq!(spans, [":type pdf", ":in \"C:\\My Files\"", ":exact"]);
    assert_eq!(
        flags.iter().map(|flag| flag.finished).collect::<Vec<_>>(),
        [true, true, false]
    );
}

#[test]
fn used_values_are_what_the_search_applied() {
    let text = "x :type PDF,.docx :kind dir :kind Folder :in ~\\Work :size >1 :typ";
    let uses = used_values(&parsed(&local(text)));
    assert_eq!(
        uses,
        [
            ("type", "pdf".to_owned()),
            ("type", "docx".to_owned()),
            ("kind", "folder".to_owned()),
            ("in", local("C:\\Users\\A\\Work")),
        ]
    );
    assert!(used_values(&parsed("x :size >1XB y")).is_empty());
}

#[test]
fn the_end_of_the_text_is_completed_as_a_name_or_a_value() {
    let name = |prefix| Some(Completing::Name { prefix });
    let value = |field, typed, quoted| {
        Some(Completing::Value {
            field,
            typed,
            quoted,
        })
    };
    assert_eq!(completing("report :mo"), name("mo"));
    assert_eq!(completing("--ty"), name("ty"));
    assert_eq!(completing(":"), name(""));
    assert_eq!(completing("report :type "), value(Field::Type, "", false));
    assert_eq!(completing(":type p"), value(Field::Type, "p", false));
    assert_eq!(
        completing(":type pdf,d"),
        value(Field::Type, "pdf,d", false)
    );
    assert_eq!(
        completing(":in \"C:\\My F"),
        value(Field::In, "C:\\My F", true)
    );
    assert_eq!(completing(":kind "), value(Field::Kind, "", false));
    for text in [
        "report",
        "report :type pdf ",
        ":type",
        ":exact",
        ":in \"C:\\x\"",
        "",
        ":mo ",
    ] {
        assert_eq!(completing(text), None, "{text:?}");
    }
}

#[test]
fn the_page_gets_utf16_spans_and_a_key_per_request() {
    let view = |text: &str| View::new(text, parsed(text), None, None);
    let text = "caf\u{e9} \u{1f600} :type pdf";
    let shown = view(text);
    assert_eq!((shown.flags[0].start, shown.flags[0].end), (8, 17));
    let ViewPlan::Search { key } = shown.plan else {
        panic!();
    };
    for same in [
        "caf\u{e9} \u{1f600} :type pdf ",
        "caf\u{e9} \u{1f600} :type pdf :typ",
    ] {
        assert_eq!(
            view(same).plan,
            ViewPlan::Search { key: key.clone() },
            "{same}"
        );
    }
    assert_ne!(view("caf\u{e9} :type pdf").plan, ViewPlan::Search { key });
    assert_eq!(
        serde_json::to_value(view("x :size >1XB y")).unwrap(),
        serde_json::json!({
            "status": "invalid",
            "message": ":size >1XB: unknown size unit 'XB'; expected B, KB, MB, GB, TB or KiB, MiB, GiB, TiB",
            "flags": [{
                "start": 2, "end": 12, "chip": ":size >1XB", "finished": true,
                "draft": true, "problem": ":size >1XB: unknown size unit 'XB'; expected B, KB, MB, GB, TB or KiB, MiB, GiB, TiB"
            }],
            "notes": [],
            "completion": null,
            "answer": null,
        })
    );
}

#[test]
fn an_answer_alone_plans_no_search_and_flags_drop_it() {
    let view = |text: &str| View::new(text, parsed(text), None, answer(text, '.', None));
    let beside = view("2*21");
    assert!(matches!(beside.plan, ViewPlan::Search { .. }));
    assert_eq!(beside.answer.unwrap().ghost, " = 42");
    let alone = view("2*21=");
    assert_eq!(alone.plan, ViewPlan::Nothing);
    assert_eq!(alone.answer.unwrap().value, "42");
    assert!(matches!(view("checksum=").plan, ViewPlan::Search { .. }));
    for text in ["2*21 :kind file", "2*21= :kind file", "2*21 :", "2*21= :ty"] {
        let flagged = view(text);
        assert_eq!(flagged.answer, None, "{text}");
        assert_ne!(flagged.plan, ViewPlan::Nothing, "{text}");
    }
    assert_eq!(
        serde_json::to_value(view("2*21=")).unwrap()["answer"],
        serde_json::json!({ "value": "42", "ghost": " 42" })
    );
}
