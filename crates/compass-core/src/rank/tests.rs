use super::*;

fn class(name: &str, query: &str) -> MatchClass {
    classify(name, query, false, false, None, 0, None)
        .unwrap()
        .0
}

#[test]
fn names_are_classified_from_exact_to_substring() {
    assert_eq!(class("Discord", "discord"), MatchClass::Exact);
    assert_eq!(class("Discord.exe", "discord"), MatchClass::Exact);
    assert_eq!(class("Discord.exe", "disc"), MatchClass::Prefix);
    assert_eq!(class("Update Discord.lnk", "disc"), MatchClass::WordStart);
    assert_eq!(class("my-discord.txt", "disc"), MatchClass::WordStart);
    assert_eq!(class("my_disc.iso", "disc"), MatchClass::WordStart);
    assert_eq!(class("old.disc", "disc"), MatchClass::WordStart);
    assert_eq!(class("BetterDiscord.zip", "disc"), MatchClass::WordStart);
    assert_eq!(class("(discord).png", "disc"), MatchClass::WordStart);
    assert_eq!(class("undiscovered.txt", "disc"), MatchClass::Substring);
    assert_eq!(class("betterdiscord.zip", "disc"), MatchClass::Substring);
    assert_eq!(
        class(
            "\u{39f}\u{394}\u{39f}\u{3a3}",
            "\u{3bf}\u{3b4}\u{3bf}\u{3c3}"
        ),
        MatchClass::Exact
    );
    assert_eq!(class("Caf\u{c9} Menu", "caf\u{e9}"), MatchClass::Prefix);
    assert_eq!(
        class("Le Caf\u{c9}.txt", "caf\u{e9}"),
        MatchClass::WordStart
    );
}

#[test]
fn an_exact_name_is_kept_apart_from_an_exact_stem_and_case_can_count() {
    let classify = |name, query, case_sensitive| {
        classify(name, query, case_sensitive, false, None, 0, None).unwrap()
    };
    assert_eq!(
        classify("Discord", "discord", false),
        (MatchClass::Exact, true)
    );
    assert_eq!(
        classify("Discord.lnk", "discord", false),
        (MatchClass::Exact, false)
    );
    assert_eq!(classify("Discord.lnk", "Disc", true).0, MatchClass::Prefix);
    assert_eq!(
        classify("my discord.lnk", "Disc", true).0,
        MatchClass::Substring
    );
}

#[test]
fn an_application_whose_stem_ends_with_the_query_is_exact() {
    let classify = |name, query, application| {
        classify(name, query, false, application, None, 0, None).unwrap()
    };
    for (name, query) in [
        ("Google Chrome.lnk", "chrome"),
        ("Windows PowerShell.lnk", "powershell"),
        ("Google Chrome.lnk", "google chrome"),
        ("WindowsTerminal.exe", "terminal"),
        ("SystemSettings.exe", "settings"),
        ("01a - Windows PowerShell.lnk", "windows powershell"),
        ("Microsoft Edge.appref-ms", "edge"),
    ] {
        assert_eq!(
            classify(name, query, true),
            (MatchClass::Exact, false),
            "{name}"
        );
    }
    assert_eq!(
        classify("Google Chrome.txt", "chrome", false).0,
        MatchClass::WordStart
    );
    assert_eq!(
        classify("Notepad++.lnk", "notepad", true).0,
        MatchClass::Prefix
    );
    assert_eq!(
        classify("Windows PowerShell (x86).lnk", "powershell", true).0,
        MatchClass::WordStart
    );
    assert_eq!(
        classify("windowsterminal.exe", "terminal", true).0,
        MatchClass::Substring
    );
    let sensitive = |query| {
        super::classify("Google Chrome.lnk", query, true, true, None, 0, None)
            .unwrap()
            .0
    };
    assert_eq!(sensitive("Chrome"), MatchClass::Exact);
    assert_ne!(sensitive("chrome"), MatchClass::Exact);
    assert_eq!(
        super::classify(
            "Google Chrome.lnk",
            "chrome",
            false,
            true,
            None,
            0,
            Some(MatchClass::Exact.weight() + 1)
        ),
        None
    );
}

#[test]
fn fuzzy_matches_are_classified_by_their_distance() {
    let fuzzy = FuzzyMatcher::new("discord", 2, false);
    let classify = |name, distance| {
        classify(name, "discord", false, false, Some(&fuzzy), distance, None)
            .unwrap()
            .0
    };
    assert_eq!(classify("dsicord.exe", 1), MatchClass::Typo);
    assert_eq!(classify("dsicodr.exe", 2), MatchClass::FarTypo);
    assert_eq!(classify("xdiscord.txt", 0), MatchClass::Typo);
    assert_eq!(classify("undiscordant.txt", 0), MatchClass::Substring);
}

#[test]
fn classification_gives_up_once_only_weaker_classes_remain() {
    let needed = Some(MatchClass::Prefix.weight());
    assert_eq!(
        classify("Discord.exe", "disc", false, false, None, 0, needed),
        Some((MatchClass::Prefix, false))
    );
    assert_eq!(
        classify("my disc.iso", "disc", false, false, None, 0, needed),
        None
    );
    let exact = MatchClass::Exact.weight();
    assert_eq!(
        classify(
            "disc",
            "disc",
            false,
            false,
            None,
            0,
            Some(exact + EXACT_NAME_BONUS)
        ),
        Some((MatchClass::Exact, true))
    );
    assert_eq!(
        classify("disc.iso", "disc", false, false, None, 0, Some(exact + 1)),
        None
    );
}

fn words_class(query: &str, name: &str, case_sensitive: bool) -> (WordsClass, i32) {
    let request = crate::SearchRequest {
        query: Some(query.into()),
        multi_word: true,
        fuzzy: true,
        rank: true,
        case_sensitive,
        ..Default::default()
    };
    let (matcher, _) = NameMatcher::compile(&request).unwrap();
    let distance = matcher
        .distance(name, &mut String::new())
        .unwrap_or_else(|| panic!("{query:?} does not match {name:?}"));
    classify_words(
        name,
        matcher.words().unwrap(),
        distance,
        true,
        None,
        &mut WordsScratch::default(),
    )
    .unwrap()
}

fn words_kind(query: &str, name: &str) -> WordsClass {
    words_class(query, name, false).0
}

#[test]
fn several_words_are_classified_from_a_phrase_to_typos() {
    assert_eq!(
        words_kind("q3 report", "Annual Q3 report.pdf"),
        WordsClass::Phrase
    );
    assert_eq!(
        words_kind("q3 report", "Q3_Report.docx"),
        WordsClass::Phrase
    );
    assert_eq!(words_kind("report q3", "ReportQ3.txt"), WordsClass::Phrase);
    assert_eq!(
        words_kind("report q3", "Q3 Annual Report.pdf"),
        WordsClass::ExactWords
    );
    assert_eq!(
        words_kind("report q3", "Q3Report.txt"),
        WordsClass::Substring,
        "a digit then a capital starts no word, as for one word"
    );
    assert_eq!(
        words_kind("rep q3", "Report Q3.pdf"),
        WordsClass::WordPrefix
    );
    assert_eq!(
        words_kind("port q3", "Report Q3.pdf"),
        WordsClass::Substring
    );
    assert_eq!(words_kind("repotr q3", "Report Q3.pdf"), WordsClass::Fuzzy);
}

#[test]
fn order_adjacency_and_coverage_are_added_within_a_class() {
    let coverage = |typed: f64, length: f64| (60.0 * typed / length).round() as i32;
    assert_eq!(
        words_class("report q3", "Report Q3.pdf", false),
        (
            WordsClass::Phrase,
            coverage(8.0, 13.0) + 60 + EXACT_NAME_BONUS
        )
    );
    assert_eq!(
        words_class("q3 report", "Report Q3.pdf", false),
        (
            WordsClass::ExactWords,
            coverage(8.0, 13.0) + ADJACENCY_BONUS
        )
    );
    assert_eq!(
        words_class("report q3", "Report x Q3.pdf", false),
        (WordsClass::ExactWords, coverage(8.0, 15.0) + ORDER_BONUS)
    );
    assert_eq!(
        words_class("re report", "report.txt", false),
        (WordsClass::WordPrefix, coverage(8.0, 10.0)),
        "overlapping words are neither in order nor adjacent"
    );
    assert_eq!(
        words_class("repotr q3", "Report Q3.pdf", false),
        (WordsClass::Fuzzy, coverage(8.0, 13.0) - EDIT_PENALTY)
    );
    let fuzzy = |distance| {
        let (matcher, _) = NameMatcher::compile(&crate::SearchRequest {
            query: Some("ab cd".into()),
            multi_word: true,
            ..Default::default()
        })
        .unwrap();
        classify_words(
            "ab cd",
            matcher.words().unwrap(),
            distance,
            true,
            None,
            &mut WordsScratch::default(),
        )
        .unwrap()
    };
    assert_eq!(fuzzy(3), (WordsClass::Fuzzy, 48 - 120));
    assert_eq!(fuzzy(4), (WordsClass::Fuzzy, 48 - MAX_EDIT_PENALTY));
    assert_eq!(fuzzy(5), (WordsClass::Fuzzy, 48 - MAX_EDIT_PENALTY));
    assert_eq!(
        fuzzy(usize::MAX),
        (WordsClass::Fuzzy, 48 - MAX_EDIT_PENALTY)
    );
}

#[test]
fn coverage_can_outweigh_an_edit_because_the_signals_add_up() {
    let short = words_class("contrl panle", "Contol Pane", false);
    let long = words_class(
        "contrl panle",
        "my control panle settings archive.txt",
        false,
    );
    assert_eq!(short, (WordsClass::Fuzzy, 60 - 2 * EDIT_PENALTY));
    assert_eq!(long, (WordsClass::Fuzzy, 18 - EDIT_PENALTY));
    assert!(short.1 > long.1, "two edits above one by coverage");
}

#[test]
fn a_word_found_only_inside_a_folded_character_has_no_position() {
    assert_eq!(
        words_class("\u{307} report", "\u{130} report.txt", false),
        (
            WordsClass::Substring,
            (60.0_f64 * 7.0 / 12.0).round() as i32
        )
    );
    assert_eq!(
        words_class("\u{3c3}\u{3bf} report", "\u{3a3}\u{39f} Report.txt", false).0,
        WordsClass::Phrase
    );
}

#[test]
fn coverage_counts_the_words_as_typed_whatever_the_case_sensitivity() {
    let folded = words_class("\u{130} rap", "\u{130} rap.txt", false);
    assert_eq!(folded, words_class("\u{130} rap", "\u{130} rap.txt", true));
    let coverage = (60.0_f64 * 4.0 / 9.0).round() as i32;
    assert_eq!(
        folded,
        (
            WordsClass::Phrase,
            coverage + ORDER_BONUS + ADJACENCY_BONUS + EXACT_NAME_BONUS
        )
    );
}

#[test]
fn case_counts_in_word_classes_when_the_search_is_case_sensitive() {
    let name = "REPORT q3 report x q3";
    assert_eq!(
        words_class("report q3", name, true).0,
        WordsClass::ExactWords
    );
    assert_eq!(words_class("report q3", name, false).0, WordsClass::Phrase);
}

#[test]
fn a_file_made_of_the_words_alone_gets_the_exact_name_bonus() {
    let placed = |typed: f64, length: f64| {
        (60.0 * typed / length).round() as i32 + ORDER_BONUS + ADJACENCY_BONUS
    };
    let whole = |typed, length| (WordsClass::Phrase, placed(typed, length) + EXACT_NAME_BONUS);
    let query = "control panel";
    assert_eq!(
        words_class(query, "Control Panel.lnk", false),
        whole(12.0, 17.0)
    );
    assert_eq!(
        words_class(query, "ControlPanel.admx", false),
        whole(12.0, 17.0)
    );
    assert_eq!(
        words_class(query, "_control_panel_.txt", false),
        whole(12.0, 19.0)
    );
    assert_eq!(
        words_class("q3 report pdf", "Q3 report.pdf", false),
        whole(11.0, 13.0)
    );
    assert_eq!(
        words_class(query, "FirewallControlPanel.dll", false),
        (WordsClass::Phrase, placed(12.0, 24.0))
    );
    assert_eq!(
        words_class(query, "Control Panel Settings.lnk", false),
        (WordsClass::Phrase, placed(12.0, 26.0))
    );
    let (matcher, _) = NameMatcher::compile(&crate::SearchRequest {
        query: Some(query.into()),
        multi_word: true,
        ..Default::default()
    })
    .unwrap();
    let words = matcher.words().unwrap();
    let classify = |file: bool, needed: Option<i32>| {
        classify_words(
            "Control Panel.lnk",
            words,
            0,
            file,
            needed,
            &mut WordsScratch::default(),
        )
    };
    assert_eq!(
        classify(false, None),
        Some((WordsClass::Phrase, placed(12.0, 17.0))),
        "a folder gets no exact-name bonus"
    );
    let needed = WordsClass::Phrase.weight() + placed(12.0, 17.0) + 1;
    assert_eq!(
        classify(true, Some(needed)),
        Some(whole(12.0, 17.0)),
        "the bonus is counted before giving up"
    );
    assert_eq!(classify(false, Some(needed)), None);
}

#[test]
fn the_exact_name_bonus_gives_way_to_six_more_levels() {
    let (matcher, _) = NameMatcher::compile(&crate::SearchRequest {
        query: Some("control panel".into()),
        multi_word: true,
        rank: true,
        fuzzy: true,
        ..Default::default()
    })
    .unwrap();
    let best = |deeper: usize| {
        let mut ranking = Ranking::new(&matcher, None, 0);
        let candidates = [
            ("control panel.txt", vec!["folder"; 1 + deeper]),
            ("my control panel.txt", vec!["folder"]),
        ];
        for (slot, (name, ancestors)) in candidates.iter().enumerate() {
            ranking.offer(
                Match {
                    slot: slot as u32,
                    name,
                    is_dir: false,
                    attributes: 0,
                    modified: None,
                    distance: 0,
                    parent: slot as u32,
                },
                || ancestors.iter().copied(),
            );
        }
        ranking.best.into_sorted_vec()[0].0.slot
    };
    assert_eq!(best(0), 0);
    assert_eq!(best(5), 0);
    assert_eq!(best(6), 1);
}

#[test]
fn a_literal_class_always_ends_above_the_best_typo() {
    let worst_literal = WordsClass::Substring.weight()
        - MAX_DEPTH_PENALTY
        - HIDDEN_OR_SYSTEM_PENALTY
        - NOISY_PENALTY;
    assert!(worst_literal > best_score_words(WordsClass::Fuzzy, true));
    assert!(best_score_words(WordsClass::Fuzzy, true) < WordsClass::Substring.weight());
}

#[test]
fn a_full_ranking_keeps_the_same_best_matches_as_an_unbounded_one() {
    let matcher = NameMatcher::Substring {
        query: "ab".into(),
        case_sensitive: false,
    };
    let names: Vec<String> = (0..300)
        .map(|i| match i % 6 {
            0 => format!("ab{i}"),
            1 => format!("x ab{i}"),
            2 => format!("xab{i}"),
            3 => "ab".to_owned(),
            4 => format!("ab{i}.exe"),
            _ => format!("xx-ab.{i}"),
        })
        .collect();
    let ancestors: Vec<Vec<&str>> = (0..300)
        .map(|i| match i % 7 {
            0 => vec!["Programs", "Start Menu", "C:"],
            1 => vec!["x", "node_modules", "C:"],
            2 => vec!["a", "b", "c", "d", "C:"],
            _ => vec!["C:"; 1 + i % 4],
        })
        .collect();
    let kept = |limit: Option<usize>| {
        let mut ranking = Ranking::new(&matcher, limit, 0);
        for (slot, name) in names.iter().enumerate() {
            ranking.offer(
                Match {
                    slot: slot as u32,
                    name,
                    is_dir: false,
                    attributes: 0,
                    modified: None,
                    distance: 0,
                    parent: slot as u32,
                },
                || ancestors[slot].iter().copied(),
            );
        }
        ranking.best.into_sorted_vec()
    };
    let all = kept(None);
    for limit in [1, 10, 37, 300] {
        let bounded = kept(Some(limit));
        assert_eq!(bounded.len(), limit);
        assert_eq!(bounded[..], all[..limit], "limit {limit}");
    }
}

#[test]
fn rankings_of_parts_absorbed_equal_one_ranking_of_everything() {
    let matcher = NameMatcher::Substring {
        query: "ab".into(),
        case_sensitive: false,
    };
    // One score for every name: the length, the depth and the slot decide.
    let names: Vec<String> = (0..240)
        .map(|slot| match slot {
            0..60 => format!("xxab{}", "y".repeat(3 + slot % 4)),
            _ => format!("xxab{}", "y".repeat((240 - slot) % 9)),
        })
        .collect();
    let offer = |ranking: &mut Ranking<'_>, slots: std::ops::Range<usize>| {
        for slot in slots {
            ranking.offer(
                Match {
                    slot: slot as u32,
                    name: &names[slot],
                    is_dir: false,
                    attributes: 0,
                    modified: None,
                    distance: 0,
                    parent: slot as u32,
                },
                || std::iter::repeat_n("C:", 1 + slot % 3),
            );
        }
    };
    let limits = [0, 1, 7, 50, 100, 1000].map(Some);
    for limit in limits.into_iter().chain([None]) {
        let mut whole = Ranking::new(&matcher, limit, 0);
        offer(&mut whole, 0..240);
        let whole = whole.best.into_sorted_vec();
        for [first, second, third] in [[1, 2, 240], [40, 200, 240], [100, 101, 200]] {
            let mut ranking = Ranking::new(&matcher, limit, 0);
            offer(&mut ranking, 0..first);
            let mut helpers = [ranking.helper(), ranking.helper()];
            offer(&mut helpers[0], first..second);
            offer(&mut helpers[1], second..third);
            offer(&mut ranking, third..240);
            for helper in helpers {
                ranking.absorb(helper);
            }
            assert_eq!(
                ranking.best.into_sorted_vec(),
                whole,
                "limit {limit:?}, parts at {first}, {second}, {third}"
            );
        }
    }
}

#[test]
fn recency_falls_with_age_and_stops_after_a_year() {
    let now = 1_800_000_000;
    assert_eq!(recency_bonus(Some(now), now), RECENCY_BONUS);
    assert_eq!(recency_bonus(Some(now + 86_400), now), RECENCY_BONUS);
    let day = recency_bonus(Some(now - 86_400), now);
    let month = recency_bonus(Some(now - 30 * 86_400), now);
    assert!(RECENCY_BONUS > day && day > month && month > 0);
    assert_eq!(recency_bonus(Some(now - 400 * 86_400), now), 0);
    assert_eq!(recency_bonus(None, now), 0);
}

#[test]
fn ancestors_give_the_depth_the_start_menu_and_the_noise() {
    let walk = |path: &str| {
        let mut names: Vec<&str> = path.split(['/', '\\']).collect();
        names.pop();
        names.reverse();
        let (_, start_menu, noisy) = path_terms(names.into_iter());
        assert_eq!((start_menu, noisy), path_terms_from_text(path), "{path}");
        (start_menu, noisy)
    };
    let menu =
        "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\Discord Inc\\Discord.lnk";
    assert_eq!(walk(menu), (true, false));
    assert_eq!(
        walk("C:\\Users\\a\\Start Menu\\Programs.lnk"),
        (false, false)
    );
    assert_eq!(
        walk("C:\\Windows\\WinSxS\\amd64_x\\notepad.exe"),
        (false, true)
    );
    assert_eq!(walk("C:\\WINDOWS\\Temp\\x.log"), (false, true));
    let copies = [
        "C:\\Users\\Default\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs\\x.lnk",
        "C:\\Windows\\ServiceProfiles\\LocalService\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs\\x.lnk",
    ];
    for copy in copies {
        assert_eq!(walk(copy), (true, true));
    }
    assert_eq!(
        walk("C:\\Windows\\SoftwareDistribution\\Download\\x\\Taskmgr.exe"),
        (false, true)
    );
    let copies = [
        "C:\\Windows\\SysWOW64\\WindowsPowerShell\\v1.0\\powershell.exe",
        "C:\\Windows\\System32\\config\\systemprofile\\AppData\\Roaming\\x.lnk",
        "C:\\Users\\a\\AppData\\Roaming\\Microsoft\\Windows\\Recent\\settings.lnk",
        "C:\\Users\\a\\AppData\\Local\\Microsoft\\Windows\\WinX\\Group3\\01a - Windows PowerShell.lnk",
    ];
    for copy in copies {
        assert_eq!(walk(copy), (false, true), "{copy}");
    }
    assert_eq!(
        walk("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"),
        (false, false)
    );
    assert_eq!(walk("C:\\Users\\a\\Recent\\x.lnk"), (false, false));
    assert_eq!(walk("C:\\x\\config\\systemprofile\\x.lnk"), (false, false));
    assert_eq!(walk("C:\\Users\\a\\Default\\x.txt"), (false, false));
    assert_eq!(walk("C:\\Users\\Default User\\x.txt"), (false, false));
    assert_eq!(walk("C:\\Windows\\x\\Temp\\x.log"), (false, false));
    assert_eq!(
        walk("C:\\Users\\a\\AppData\\Local\\Temp\\x.lnk"),
        (false, true)
    );
    assert_eq!(walk("C:\\Users\\a\\AppData\\Temp\\x.lnk"), (false, false));
    assert_eq!(walk("C:\\Users\\a\\Local\\Temp\\x.lnk"), (false, false));
    assert_eq!(
        walk("/home/a/project/node_modules/x/index.js"),
        (false, true)
    );
    assert_eq!(walk("C:\\work\\node_modules"), (false, false));
    assert_eq!(walk("C:\\work\\targets\\a.txt"), (false, false));
    assert_eq!(walk("relative"), (false, false));
    assert_eq!(walk("C:\\x\\.GIT\\config"), (false, true));
    assert_eq!(
        path_terms(["WinSxS", "\\\\?\\C:\\Windows"].into_iter()),
        (3, false, true)
    );
    assert_eq!(path_terms(std::iter::empty()), (1, false, false));
}

#[test]
fn initials_rank_below_apps_starting_with_the_text_and_above_other_files() {
    const MENU: &str = "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs";
    let request = |query: &str| crate::SearchRequest {
        query: Some(query.into()),
        kind: "any".into(),
        rank: true,
        fuzzy: true,
        multi_word: true,
        ..Default::default()
    };
    let scorer = Scorer::new(&request("vsc")).unwrap();
    let menu = |name: &str| format!("{MENU}\\{name}");
    let initials = |name: &str| scorer.score_initials(&menu(name), name);
    let score = |path: &str, modified: Option<i64>| {
        let name = path.rsplit('\\').next().unwrap();
        scorer.score(path, name, false, 0, modified).unwrap()
    };

    let found = initials("Visual Studio Code.lnk").unwrap();
    assert!(score("C:\\a\\b\\c\\vsc.txt", None) > found);
    assert!(score(&menu("Vsc Tool.lnk"), None) > found);
    assert!(score("C:\\vsc-tool.exe", Some(unix_now())) < found);
    assert!(score("C:\\vsc-notes.txt", Some(unix_now())) < found);
    assert!(score(&menu("My Vsc Tools.lnk"), None) < found);

    assert_eq!(initials("Vl.lnk"), None);
    assert_eq!(initials("Vsc Studio Code.lnk"), None);
    let scorer_of = |request: &crate::SearchRequest| Scorer::new(request).unwrap();
    let matched = |request: &crate::SearchRequest, name: &str| {
        scorer_of(request).score_initials(&menu(name), name)
    };
    assert_eq!(matched(&request("vl"), "Visual.lnk"), None);
    assert!(matched(&request("vs"), "Visual Studio Code.lnk").is_some());
    for request in [
        crate::SearchRequest {
            exact: true,
            fuzzy: false,
            ..request("vsc")
        },
        crate::SearchRequest {
            fuzzy: false,
            ..request("v*sc")
        },
        request("v sc"),
    ] {
        assert_eq!(matched(&request, "Visual Studio Code.lnk"), None);
    }
}

#[test]
fn a_continued_word_ranks_between_an_exact_app_and_exact_files() {
    const MENU: &str = "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs";
    let scorer = Scorer::new(&crate::SearchRequest {
        query: Some("vscode".into()),
        kind: "any".into(),
        rank: true,
        fuzzy: true,
        ..Default::default()
    })
    .unwrap();
    let menu = |name: &str| format!("{MENU}\\{name}");
    let score = |path: &str, modified: Option<i64>| {
        let name = path.rsplit('\\').next().unwrap();
        scorer.score(path, name, false, 0, modified).unwrap()
    };
    let name = "Visual Studio Code.lnk";
    let found = scorer.score_initials(&menu(name), name).unwrap();
    assert!(score(&menu("VSCode.lnk"), None) > found);
    assert!(score("C:\\vscode.exe", Some(unix_now())) < found);
    assert!(score("C:\\vscode", Some(unix_now())) < found);
    assert!(score(&menu("VSCode Tools.lnk"), None) < found);
}
