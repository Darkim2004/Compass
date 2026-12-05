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
    // A lowercase name has no humps.
    assert_eq!(class("betterdiscord.zip", "disc"), MatchClass::Substring);
    // Folding is `fold`'s: final sigma is sigma.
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
    // Only applications, and only the end of the stem at a word start.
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
    // Case can count.
    let sensitive = |query| {
        super::classify("Google Chrome.lnk", query, true, true, None, 0, None)
            .unwrap()
            .0
    };
    assert_eq!(sensitive("Chrome"), MatchClass::Exact);
    assert_ne!(sensitive("chrome"), MatchClass::Exact);
    // Given up on like any exact match.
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
    // Contained in the middle of a word, but also one edit away.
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
    assert_eq!(
        classify("disc", "disc", false, false, None, 0, Some(5_040)),
        Some((MatchClass::Exact, true))
    );
    assert_eq!(
        classify("disc.iso", "disc", false, false, None, 0, Some(5_001)),
        None
    );
}

#[test]
fn a_full_ranking_keeps_the_same_best_matches_as_an_unbounded_one() {
    // Pruning must not change which matches are kept.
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
    // Ancestors, nearest first: some deep, some noisy, some applications
    // in a Start Menu (whose bonus is known only after the walk).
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
                    // Each match its own parent: nothing to reuse.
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
    // From the path text, as ranking used to read it, and from the
    // ancestor names, nearest first.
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
    // Copies of real shortcuts and programs.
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
    // 32-bit copies, the LocalSystem profile, recent-item and Win+X
    // shortcuts.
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
    // Only ancestors count: a folder named like the noise is not noise.
    assert_eq!(walk("C:\\work\\node_modules"), (false, false));
    assert_eq!(walk("C:\\work\\targets\\a.txt"), (false, false));
    assert_eq!(walk("relative"), (false, false));
    // Folding is `fold`'s.
    assert_eq!(walk("C:\\x\\.GIT\\config"), (false, true));
    // A name may hold separators, as a root may.
    assert_eq!(
        path_terms(["WinSxS", "\\\\?\\C:\\Windows"].into_iter()),
        (3, false, true)
    );
    assert_eq!(path_terms(std::iter::empty()), (1, false, false));
}
