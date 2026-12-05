use super::*;

fn record(path: &str) -> Entry {
    let name = path.rsplit(['/', '\\']).next().unwrap().to_owned();
    Entry {
        path: path.to_owned(),
        name,
        size: Some(1),
        created: None,
        modified: None,
        is_dir: false,
        attributes: 0,
    }
}

fn paths(index: &SearchIndex) -> Vec<String> {
    index.active_entries().map(|entry| entry.path).collect()
}

/// A hidden subtree (issue #39) is indexed and changed as any other but
/// never returned, by any kind of query, so the ranking of what is
/// returned is exact; revealed, it is returned at once.
#[test]
fn a_hidden_subtree_is_kept_but_never_returned_until_revealed() {
    let mut index = SearchIndex::new(vec![
        record("C:\\a\\report.txt"),
        record("E:\\report.txt"),
        record("E:\\docs\\report2.txt"),
    ]);
    index.hide("e:\\");
    // Added after it was hidden: hidden too.
    index.insert(record("E:\\docs\\new report.txt"));
    let found = |index: &SearchIndex, request: SearchRequest| -> Vec<String> {
        let mut paths: Vec<String> = index
            .search(&request)
            .unwrap()
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        paths.sort();
        paths
    };
    let plain = SearchRequest {
        query: Some("report".into()),
        ..Default::default()
    };
    let ranked = SearchRequest {
        rank: true,
        limit: Some(1),
        ..plain.clone()
    };
    let fuzzy = SearchRequest {
        query: Some("reprot".into()),
        fuzzy: true,
        ..Default::default()
    };
    let under = SearchRequest {
        under: Some("E:\\".into()),
        ..plain.clone()
    };
    let everything = SearchRequest::default();
    assert_eq!(found(&index, plain.clone()), ["C:\\a\\report.txt"]);
    assert_eq!(found(&index, ranked.clone()), ["C:\\a\\report.txt"]);
    assert_eq!(found(&index, fuzzy.clone()), ["C:\\a\\report.txt"]);
    assert!(found(&index, under.clone()).is_empty());
    assert_eq!(found(&index, everything.clone()), ["C:\\a\\report.txt"]);
    // Every other operation sees it.
    assert_eq!(index.len(), 4);
    assert!(index.contains_path("E:\\docs\\new report.txt"));
    assert_eq!(index.hidden(), ["e:"]);

    index.reveal("E:");
    assert!(index.hidden().is_empty());
    assert_eq!(found(&index, plain).len(), 4);
    assert_eq!(found(&index, under).len(), 3);
    assert_eq!(found(&index, everything).len(), 4);
}

#[test]
fn paths_are_rebuilt_exactly_with_their_separators_and_roots() {
    let mut root = record("C:\\");
    root.name = "C:\\".into();
    let unix_root = Entry {
        name: "/".into(),
        ..record("/")
    };
    let inputs = vec![
        root.clone(),
        record("C:\\Windows\\notepad.exe"),
        record("/tmp/x/y.txt"),
        unix_root.clone(),
        record("\\\\server\\share\\file.txt"),
        record("relative"),
    ];
    let index = SearchIndex::new(inputs.clone());
    assert_eq!(index.active_entries().collect::<Vec<_>>(), inputs);
    assert_eq!(index.len(), 6);
    // `/` is the ancestor of every absolute Unix path.
    let mut copy = SearchIndex::new(inputs);
    copy.delete_subtree("/");
    assert!(!paths(&copy).iter().any(|path| path.starts_with('/')));
    assert!(paths(&copy).contains(&"C:\\".to_owned()));
}

#[test]
fn identity_ignores_case_separators_and_trailing_separators() {
    let mut index = SearchIndex::new(vec![record("C:\\Dir\\File.txt")]);
    assert!(index.contains_path("c:/dir/FILE.TXT"));
    assert!(index.contains_path("C:\\DIR\\file.txt\\"));
    assert!(!index.contains_path("C:\\Dir"));
    index.insert(record("c:/DIR/file.TXT"));
    assert_eq!(index.len(), 1);
    // The record's own name takes the new spelling; its ancestors are
    // known only as ancestors, so they do too. Separators stay.
    assert_eq!(paths(&index), vec!["c:\\DIR\\file.TXT"]);
    // Greek final sigma folds like sigma, as in `path_identity_key`.
    index.insert(record("C:\\ΟΔΟΣ"));
    assert!(index.contains_path("c:\\οδοσ"));
    assert_eq!(
        crate::path_identity_key("ΟΔΟΣ"),
        crate::path_identity_key("οδοσ")
    );
}

#[test]
fn refreshing_metadata_reuses_the_slot_and_keeps_the_order() {
    let mut index = SearchIndex::new(vec![record("/a/one"), record("/a/two")]);
    let mut changed = record("/a/one");
    changed.size = Some(42);
    index.apply_changes(vec![changed], &[]);
    let report = index.memory_report();
    assert_eq!((report.slots, report.entries), (2, 2));
    let entries: Vec<_> = index.active_entries().collect();
    assert_eq!(entries[0].size, Some(42));
    assert_eq!(entries[1].path, "/a/two");
}

#[test]
fn removals_prune_unused_directories_and_compaction_keeps_the_rest() {
    let mut index = SearchIndex::default();
    for directory in 0..40 {
        for file in 0..20 {
            index.insert(record(&format!("C:\\root\\d{directory}\\f{file}.txt")));
        }
    }
    let removed: Vec<String> = (0..30).map(|d| format!("C:\\root\\d{d}")).collect();
    let before = index.memory_report().nodes;
    index.apply_changes(Vec::new(), &removed);
    // 30 × 21 nodes went, so compaction ran and renumbered the rest.
    let report = index.memory_report();
    assert!(report.nodes < before, "{report:?}");
    assert_eq!((report.entries, report.slots), (200, 200));
    assert!(!index.contains_path("C:\\root\\d0\\f0.txt"));
    assert!(index.contains_path("C:\\root\\d35\\f19.txt"));
    let hits = index
        .search(&SearchRequest {
            query: Some("f19".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(hits.len(), 10);
    assert!(hits.iter().all(|hit| hit.path.starts_with("C:\\root\\d3")));
    // Removing a file and then its emptied directory in one batch.
    index.apply_changes(
        Vec::new(),
        &(0..20)
            .map(|f| format!("C:\\root\\d39\\f{f}.txt"))
            .chain(["C:\\root\\d39".to_owned()])
            .collect::<Vec<_>>(),
    );
    assert_eq!(index.len(), 180);
    assert!(index.find_node("C:\\root\\d39").is_none());
}

#[test]
fn a_directory_removed_and_recreated_in_one_batch_is_rebuilt() {
    let mut index = SearchIndex::new(vec![
        Entry {
            is_dir: true,
            ..record("C:\\w\\sub")
        },
        record("C:\\w\\sub\\a.txt"),
        record("C:\\w\\sub\\b.txt"),
    ]);
    index.apply_changes(
        vec![record("C:\\w\\SUB\\a.txt")],
        &["C:\\w\\sub".to_owned(), "C:\\w\\sub".to_owned()],
    );
    assert_eq!(paths(&index), vec!["C:\\w\\SUB\\a.txt"]);
    assert!(!index.contains_path("C:\\w\\sub"));
}

#[test]
fn under_follows_the_tree_and_case_sensitive_under_compares_text() {
    let index = SearchIndex::new(vec![
        record("C:\\Work\\a.rs"),
        record("C:\\Work-old\\b.rs"),
        record("C:\\Other\\c.rs"),
    ]);
    let mut request = SearchRequest {
        under: Some("c:\\work".into()),
        ..Default::default()
    };
    let found = |request: &SearchRequest| -> Vec<String> {
        index
            .search(request)
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect()
    };
    assert_eq!(found(&request), vec!["a.rs"]);
    request.case_sensitive = true;
    assert!(found(&request).is_empty());
    request.under = Some("C:\\Work".into());
    assert_eq!(found(&request), vec!["a.rs"]);
    request.under = Some("C:\\missing".into());
    request.case_sensitive = false;
    assert!(found(&request).is_empty());
}

#[test]
fn a_limit_stops_unranked_searches_early_with_the_same_results() {
    let index: SearchIndex = (0..50)
        .map(|i| record(&format!("/d/file{i}.txt")))
        .collect();
    let request = SearchRequest {
        query: Some("file".into()),
        limit: Some(3),
        ..Default::default()
    };
    let names: Vec<_> = index
        .search(&request)
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert_eq!(names, vec!["file0.txt", "file1.txt", "file2.txt"]);
}

// Ranked search.

fn ranked(index: &SearchIndex, query: &str, fuzzy: bool, limit: Option<usize>) -> Vec<String> {
    let request = SearchRequest {
        query: Some(query.into()),
        fuzzy,
        rank: true,
        limit,
        ..Default::default()
    };
    index
        .search(&request)
        .unwrap()
        .into_iter()
        .map(|entry| entry.path)
        .collect()
}

#[test]
fn ranking_puts_exact_names_before_prefixes_before_substrings() {
    let index = SearchIndex::new(vec![
        record("C:\\a\\undiscovered.txt"),
        record("C:\\a\\my-disc.txt"),
        record("C:\\a\\discount.txt"),
        record("C:\\a\\disc"),
        record("C:\\a\\disc.iso"),
    ]);
    assert_eq!(
        ranked(&index, "disc", false, None),
        vec![
            "C:\\a\\disc",
            "C:\\a\\disc.iso",
            "C:\\a\\discount.txt",
            "C:\\a\\my-disc.txt",
            "C:\\a\\undiscovered.txt",
        ]
    );
    // Without ranking, results stay in insertion order.
    let unranked = SearchRequest {
        query: Some("disc".into()),
        ..Default::default()
    };
    assert_eq!(
        index
            .search(&unranked)
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect::<Vec<_>>(),
        vec![
            "undiscovered.txt",
            "my-disc.txt",
            "discount.txt",
            "disc",
            "disc.iso"
        ]
    );
}

#[test]
fn a_start_menu_shortcut_beats_a_deep_cache_file_of_the_same_name() {
    let menu =
        "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\Discord Inc\\Discord.lnk";
    let index = SearchIndex::new(vec![
        record("C:\\Users\\a\\AppData\\Local\\Temp\\Discord.lnk"),
        record("C:\\Users\\a\\AppData\\Roaming\\discord\\Cache\\Discord.png"),
        Entry {
            is_dir: true,
            ..record("C:\\Users\\a\\AppData\\Local\\Discord")
        },
        record("C:\\Users\\a\\AppData\\Local\\Discord\\app-1.0.9\\Discord.exe"),
        record(menu),
    ]);
    let results = ranked(&index, "discord", false, Some(5));
    assert_eq!(results[0], menu);
    assert_eq!(
        results[1],
        "C:\\Users\\a\\AppData\\Local\\Discord\\app-1.0.9\\Discord.exe"
    );
    // The shortcut among temporary files comes after the plain folder.
    let temporary = results
        .iter()
        .position(|path| path.contains("Temp"))
        .unwrap();
    let folder = results
        .iter()
        .position(|path| path.ends_with("Local\\Discord"))
        .unwrap();
    assert!(folder < temporary, "{results:?}");
}

#[test]
fn a_start_menu_shortcut_and_the_application_beat_a_recent_folder_of_the_same_name() {
    let menu = "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\Google Chrome.lnk";
    let program = "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe";
    let folder = "C:\\Program Files\\Google\\Chrome";
    let recent = "C:\\Users\\a\\AppData\\Roaming\\Microsoft\\Windows\\Recent\\chrome.lnk";
    let index = SearchIndex::new(vec![
        record(recent),
        Entry {
            is_dir: true,
            // A folder's time changes with its contents: no recency.
            modified: Some(i64::MAX / 2),
            ..record(folder)
        },
        record(program),
        record(menu),
    ]);
    for fuzzy in [false, true] {
        assert_eq!(
            ranked(&index, "chrome", fuzzy, None),
            vec![menu, program, folder, recent]
        );
    }
}

#[test]
fn a_32_bit_copy_comes_after_the_64_bit_program() {
    let wow = "C:\\Windows\\SysWOW64\\WindowsPowerShell\\v1.0\\powershell.exe";
    let native = "C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe";
    let index = SearchIndex::new(vec![record(wow), record(native)]);
    assert_eq!(ranked(&index, "powershell", false, None), vec![native, wow]);
}

#[test]
fn hidden_and_system_records_rank_below_plain_ones() {
    let index = SearchIndex::new(vec![
        Entry {
            attributes: crate::attribute::HIDDEN,
            ..record("C:\\a\\notes.txt")
        },
        record("C:\\b\\notes.txt"),
    ]);
    assert_eq!(
        ranked(&index, "notes", false, None),
        vec!["C:\\b\\notes.txt", "C:\\a\\notes.txt"]
    );
}

#[test]
fn a_ranked_search_with_a_limit_returns_the_best_not_the_first() {
    // Many weak matches first, the best ones last.
    let mut records: Vec<Entry> = (0..500)
        .map(|i| record(&format!("C:\\deep\\x\\y\\z\\undiscord{i}.txt")))
        .collect();
    records.push(record("C:\\apps\\Discord.exe"));
    records.push(record("C:\\apps\\discord-notes.txt"));
    let index = SearchIndex::new(records);
    assert_eq!(
        ranked(&index, "discord", false, Some(2)),
        vec!["C:\\apps\\Discord.exe", "C:\\apps\\discord-notes.txt"]
    );
    let all = ranked(&index, "discord", false, None);
    assert_eq!(all.len(), 502);
    // Ties are broken by the shorter name, then the depth, then the
    // index order.
    assert_eq!(all[2], "C:\\deep\\x\\y\\z\\undiscord0.txt");
    assert_eq!(all[3], "C:\\deep\\x\\y\\z\\undiscord1.txt");
    assert_eq!(all[12], "C:\\deep\\x\\y\\z\\undiscord10.txt");
    assert!(ranked(&index, "discord", false, Some(0)).is_empty());
}

#[test]
fn ranked_fuzzy_keeps_prefixes_and_adds_typos() {
    let index = SearchIndex::new(vec![
        record("C:\\x\\dsicord.txt"),
        record("C:\\x\\Discord.exe"),
        record("C:\\x\\disk.sys"),
        record("C:\\x\\unrelated.txt"),
    ]);
    // `disc` is three edits from `Discord`: plain fuzzy loses it.
    let plain = SearchRequest {
        query: Some("disc".into()),
        fuzzy: true,
        ..Default::default()
    };
    assert!(!index
        .search(&plain)
        .unwrap()
        .iter()
        .any(|entry| entry.name == "Discord.exe"));
    assert_eq!(
        ranked(&index, "disc", true, None),
        vec!["C:\\x\\Discord.exe", "C:\\x\\disk.sys"]
    );
    // A typo still finds the application, after the exact match.
    assert_eq!(
        ranked(&index, "dsicord", true, None),
        vec!["C:\\x\\dsicord.txt", "C:\\x\\Discord.exe"]
    );
    assert_eq!(
        ranked(&index, "discrod", true, None),
        vec!["C:\\x\\Discord.exe", "C:\\x\\dsicord.txt"]
    );
}

#[test]
fn ranked_fuzzy_finds_typos_when_the_trigrams_narrow_the_candidates() {
    // Nine trigrams and two edits: both candidate lists are computed
    // (rather than every record checked), and only their union holds
    // both names.
    let mut records: Vec<Entry> = (0..200)
        .map(|i| record(&format!("C:\\x\\other{i}.txt")))
        .collect();
    records.push(record("C:\\x\\Screenshots folder.lnk"));
    records.push(record("C:\\x\\screnshots.png"));
    let index = SearchIndex::new(records);
    assert_eq!(
        ranked(&index, "screenshots", true, None),
        vec!["C:\\x\\Screenshots folder.lnk", "C:\\x\\screnshots.png"]
    );
}

#[test]
fn a_start_menu_application_outranks_a_flood_of_shallower_equal_ones() {
    // Before the walk the shallower copies score better; the Start Menu
    // bonus, known only from the ancestors, must still count.
    let menu = "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\setup.exe";
    let mut records: Vec<Entry> = (0..300)
        .map(|i| record(&format!("C:\\d{i}\\x\\setup.exe")))
        .collect();
    records.push(record(menu));
    let index = SearchIndex::new(records);
    assert_eq!(ranked(&index, "setup", false, Some(1)), vec![menu]);
}

#[test]
fn a_flood_of_noisy_matches_does_not_hide_the_best_plain_one() {
    let plain = "C:\\work\\site\\pages\\docs\\index.html";
    let mut records: Vec<Entry> = (0..1000)
        .map(|i| record(&format!("C:\\p\\node_modules\\m{i}\\index.js")))
        .collect();
    records.push(record(plain));
    let index = SearchIndex::new(records);
    assert_eq!(ranked(&index, "index", false, Some(5))[0], plain);
}

#[test]
fn ties_go_to_the_shallower_path_then_the_index_order_not_the_path_text() {
    // Beyond the depth penalty's cap, depth decides only ties.
    let deep = |levels: usize, top: &str| format!("C:\\{top}{}\\notes.txt", "\\d".repeat(levels));
    let index = SearchIndex::new(vec![
        record(&deep(30, "a")),
        record(&deep(25, "b")),
        record("C:\\z\\same.txt"),
        record("C:\\y\\same.txt"),
    ]);
    assert_eq!(
        ranked(&index, "notes", false, None),
        vec![deep(25, "b"), deep(30, "a")]
    );
    assert_eq!(
        ranked(&index, "same", false, Some(1)),
        vec!["C:\\z\\same.txt"]
    );
}

#[test]
fn ranked_fuzzy_starts_at_three_characters() {
    let index = SearchIndex::new(vec![
        record("C:\\x\\do.txt"),
        record("C:\\x\\dig.txt"),
        record("C:\\x\\disc.iso"),
    ]);
    // `do` is one edit from `di`, but two characters match as text.
    assert_eq!(
        ranked(&index, "di", true, None),
        vec!["C:\\x\\dig.txt", "C:\\x\\disc.iso"]
    );
    // Three characters are fuzzy: `dsc` is one edit from `disc`.
    assert_eq!(ranked(&index, "dsc", true, None), vec!["C:\\x\\disc.iso"]);
    // Plain fuzzy keeps its meaning for short queries.
    let plain = SearchRequest {
        query: Some("di".into()),
        fuzzy: true,
        ..Default::default()
    };
    assert!(index
        .search(&plain)
        .unwrap()
        .iter()
        .any(|entry| entry.name == "do.txt"));
}

/// A small deterministic generator for the differential test.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[(self.next() % from.len() as u64) as usize]
    }
}

#[test]
fn ranked_results_equal_a_full_score_and_sort_of_every_match() {
    const FOLDERS: [&str; 17] = [
        "Windows",
        "WinSxS",
        "SysWOW64",
        "Temp",
        "Installer",
        "Start Menu",
        "Programs",
        "AppData",
        "Local",
        "node_modules",
        ".git",
        "target",
        "$Recycle.Bin",
        "src",
        "Docs",
        "x",
        "y",
    ];
    const NAMES: [&str; 18] = [
        "My Index.exe",
        "Better Discord.lnk",
        "index.js",
        "index.html",
        "Index",
        "my-index.txt",
        "reindex.log",
        "indx.txt",
        "setup.exe",
        "Setup.lnk",
        "setup-notes.txt",
        "Discord.lnk",
        "discord",
        "dsicord.exe",
        "disc.iso",
        "BetterDiscord.zip",
        "undiscovered.txt",
        "notes.txt",
    ];
    for seed in 1..=8u64 {
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut seen = std::collections::HashSet::new();
        let mut records = Vec::new();
        while records.len() < 600 {
            let mut path = String::from("C:");
            for _ in 0..random.next() % 9 {
                path.push('\\');
                path.push_str(random.pick(&FOLDERS));
            }
            path.push('\\');
            path.push_str(random.pick(&NAMES));
            if random.next().is_multiple_of(3) {
                path.push_str(&format!("{}", random.next() % 4));
            }
            if !seen.insert(fold(&path)) {
                continue;
            }
            let flags = random.next();
            records.push(Entry {
                attributes: if flags.is_multiple_of(5) {
                    crate::attribute::HIDDEN
                } else {
                    0
                },
                // Never recent by a second's difference: recency is
                // either none or all (a future time counts as now).
                modified: match flags / 5 % 3 {
                    0 => None,
                    1 => Some(0),
                    _ => Some(i64::MAX / 2),
                },
                is_dir: (flags / 15).is_multiple_of(4),
                ..record(&path)
            });
        }
        let index = SearchIndex::new(records);
        // The ancestor walk reads the path as its text does.
        for (id, slot) in index.slots.iter().enumerate() {
            if slot.node == NONE {
                continue;
            }
            let path = index.entry(id as u32, &mut Vec::new()).path;
            let (_, start_menu, noisy) = crate::rank::path_terms(index.ancestor_names(slot.node));
            assert_eq!(
                (start_menu, noisy),
                crate::rank::path_terms_from_text(&path),
                "{path}"
            );
        }
        for query in [
            "index", "setup", "disc", "discord", "dsicord", "notes", "in", "x", "s",
        ] {
            for fuzzy in [false, true] {
                // A `Scorer` scores every result from its path as the
                // search ranked it: the launcher merges by these scores.
                let request = SearchRequest {
                    query: Some(query.into()),
                    fuzzy,
                    rank: true,
                    ..Default::default()
                };
                let scorer = crate::Scorer::new(&request).unwrap();
                let scores: Vec<i32> = index
                    .search(&request)
                    .unwrap()
                    .iter()
                    .map(|entry| {
                        scorer
                            .score(&entry.path, entry.is_dir, entry.attributes, entry.modified)
                            .unwrap_or_else(|| panic!("{} does not score", entry.path))
                    })
                    .collect();
                assert!(
                    scores.windows(2).all(|pair| pair[0] >= pair[1]),
                    "seed {seed}, {query:?}, fuzzy {fuzzy}: {scores:?}"
                );
                let all = ranked(&index, query, fuzzy, None);
                for limit in [1, 3, 10, 50] {
                    let expected = &all[..limit.min(all.len())];
                    assert_eq!(
                        ranked(&index, query, fuzzy, Some(limit)),
                        expected,
                        "seed {seed}, {query:?}, fuzzy {fuzzy}, limit {limit}"
                    );
                }
            }
        }
    }
}

// Files known by ID.

fn named(index: &SearchIndex, volume: VolumeId, file: u64) -> Vec<(u64, String)> {
    index
        .names_of(volume, file)
        .into_iter()
        .map(|name| (name.parent, name.name))
        .collect()
}

fn saved_names(index: &SearchIndex, volume: VolumeId) -> Vec<(u64, u64, String)> {
    let mut names = Vec::new();
    index.for_each_name(volume, &mut |file, parent, name, _| {
        names.push((file, parent, name.to_owned()));
    });
    names
}

/// `C:\` (5) holding `docs` (10) holding `a.txt` (11), each indexed.
fn small_volume() -> (SearchIndex, VolumeId) {
    let mut index = SearchIndex::default();
    let volume = index.add_volume("C:\\", 5);
    index.add_name(volume, 10, 5, "docs", true);
    index.add_name(volume, 11, 10, "a.txt", true);
    index.insert(Entry {
        is_dir: true,
        ..record("C:\\docs")
    });
    index.insert(record("C:\\docs\\a.txt"));
    (index, volume)
}

#[test]
fn files_are_found_by_id_at_the_nodes_their_records_use() {
    let (mut index, volume) = small_volume();
    assert_eq!(index.file_path(volume, 5).as_deref(), Ok("C:\\"));
    assert_eq!(index.file_path(volume, 10).as_deref(), Ok("C:\\docs"));
    assert_eq!(
        index.file_path(volume, 11).as_deref(),
        Ok("C:\\docs\\a.txt")
    );
    assert_eq!(index.file_path(volume, 99), Err(NoPath::Unknown(99)));
    assert_eq!(named(&index, volume, 11), vec![(10, "a.txt".to_owned())]);
    assert!(index.has_name(volume, 11, 10, "a.txt"));
    assert!(
        !index.has_name(volume, 11, 10, "A.TXT"),
        "the spelling counts"
    );
    assert!(!index.has_name(volume, 11, 5, "a.txt"));
    // The names and the records share their nodes: three components
    // (`C:`, `docs`, `a.txt`), not six.
    assert_eq!(index.memory_report().nodes, 3);
    assert_eq!(index.file_count(volume), 3);

    // A name already known is not news; a new spelling of it is.
    assert!(!index.add_name(volume, 11, 10, "a.txt", true));
    assert!(index.add_name(volume, 11, 10, "A.txt", true));
    assert_eq!(paths(&index), vec!["C:\\docs", "C:\\docs\\A.txt"]);
    assert_eq!(index.memory_report().nodes, 3);
}

#[test]
fn a_forgotten_volume_keeps_its_records_until_they_are_removed() {
    let (mut index, volume) = small_volume();
    // A file outside what is indexed, and a parent known only by ID.
    index.add_name(volume, 12, 10, "unindexed.txt", true);
    index.add_name(volume, 31, 30, "orphan.txt", true);
    let other = index.add_volume("D:\\", 5);
    index.add_name(other, 10, 5, "keep", true);
    index.insert(record("D:\\keep"));
    // Found by its root, however that is spelled, without registering.
    assert_eq!(index.volume_at("c:/"), Some(volume));
    assert_eq!(index.volume_at("D:"), Some(other));
    assert_eq!(index.volume_at("E:\\"), None);
    assert_eq!(index.volume_at("E:\\"), None);

    index.forget_volume(volume);
    assert_eq!(index.file_count(volume), 0);
    assert_eq!(index.file_path(volume, 11), Err(NoPath::Unknown(11)));
    assert!(saved_names(&index, volume).is_empty());
    assert_eq!(
        paths(&index),
        vec!["C:\\docs", "C:\\docs\\a.txt", "D:\\keep"]
    );

    index.delete_subtree("C:\\");
    assert_eq!(paths(&index), vec!["D:\\keep"]);
    assert_eq!(index.file_path(other, 10).as_deref(), Ok("D:\\keep"));
    assert_eq!(index.file_count(other), 2);
    // The volume can be followed again from scratch.
    assert_eq!(index.add_volume("C:\\", 5), volume);
    index.add_name(volume, 10, 5, "docs", true);
    assert_eq!(index.file_path(volume, 10).as_deref(), Ok("C:\\docs"));
}

#[test]
fn a_renamed_directory_takes_its_names_and_records_along() {
    let (mut index, volume) = small_volume();
    index.add_name(volume, 20, 5, "archive", true);
    assert!(
        !index.set_name(volume, 10, 5, "docs", true),
        "nothing changed"
    );
    assert!(index.set_name(volume, 10, 20, "papers", true));
    assert_eq!(
        index.file_path(volume, 11).as_deref(),
        Ok("C:\\archive\\papers\\a.txt")
    );
    assert_eq!(
        paths(&index),
        vec!["C:\\archive\\papers", "C:\\archive\\papers\\a.txt"]
    );
    assert!(!index.contains_path("C:\\docs\\a.txt"));
    let request = SearchRequest {
        query: Some("a.txt".into()),
        under: Some("C:\\archive".into()),
        ..Default::default()
    };
    assert_eq!(index.search(&request).unwrap().len(), 1);

    // The records below a moved directory can be dropped on their own,
    // to be indexed again from the disk; the names stay.
    index.clear_records_under(&[(volume, 10)]);
    assert!(index.is_empty());
    assert_eq!(
        index.file_path(volume, 11).as_deref(),
        Ok("C:\\archive\\papers\\a.txt")
    );
    index.insert(record("C:\\archive\\papers\\a.txt"));
    assert_eq!(index.memory_report().nodes, 4, "C:, archive, papers, a.txt");

    // A directory cannot be moved below itself: where it is then has to
    // be asked again.
    index.add_name(volume, 30, 10, "inner", true);
    assert!(index.set_name(volume, 10, 30, "papers", true));
    assert_eq!(index.file_path(volume, 10), Err(NoPath::Unknown(10)));
    assert_eq!(index.file_path(volume, 11), Err(NoPath::Unknown(10)));
    assert!(index.is_empty(), "records without a path are dropped");
}

#[test]
fn a_parent_named_before_it_is_known_is_placed_later() {
    let mut index = SearchIndex::default();
    let volume = index.add_volume("C:\\", 5);
    index.add_name(volume, 11, 10, "a.txt", true);
    index.add_name(volume, 12, 10, "b.txt", true);
    assert_eq!(index.file_path(volume, 11), Err(NoPath::Unknown(10)));
    assert!(!index.knows_file(volume, 10));
    assert_eq!(named(&index, volume, 11), vec![(10, "a.txt".to_owned())]);

    // Its own name arrives.
    index.add_name(volume, 10, 5, "docs", true);
    assert!(index.knows_file(volume, 10));
    assert_eq!(
        index.file_path(volume, 12).as_deref(),
        Ok("C:\\docs\\b.txt")
    );

    // Or the file system says where it is, with records already there.
    index.add_name(volume, 21, 20, "c.txt", true);
    index.insert(record("C:\\System\\hidden\\c.txt"));
    index.insert(record("C:\\System\\hidden\\d.txt"));
    index.place_file(volume, 20, "C:\\System\\hidden");
    assert_eq!(
        index.file_path(volume, 21).as_deref(),
        Ok("C:\\System\\hidden\\c.txt")
    );
    assert_eq!(index.len(), 2);
    assert!(index.contains_path("C:\\System\\hidden\\c.txt"));
    assert!(index.contains_path("C:\\System\\hidden\\d.txt"));
    // `System` is known by path only, so `hidden` has no name to save.
    assert!(named(&index, volume, 20).is_empty());
    assert!(saved_names(&index, volume)
        .iter()
        .all(|(file, _, _)| *file != 20));

    // The last file known under a parent that never got a place takes
    // the parent with it.
    index.add_name(volume, 41, 40, "lost.txt", true);
    let before = index.file_count(volume);
    index.remove_file(volume, 41);
    assert_eq!(index.file_count(volume), before - 2);
}

#[test]
fn a_file_keeps_every_name_until_each_is_removed() {
    let (mut index, volume) = small_volume();
    index.add_name(volume, 20, 5, "links", true);
    assert!(index.add_name(volume, 11, 20, "b.txt", true));
    assert!(index.add_name(volume, 11, 20, "c.txt", true));
    assert_eq!(index.name_count(volume, 11), 3);
    assert_eq!(
        named(&index, volume, 11),
        vec![
            (10, "a.txt".to_owned()),
            (20, "b.txt".to_owned()),
            (20, "c.txt".to_owned())
        ]
    );
    // Saved in ID order, a file's names together.
    assert_eq!(
        saved_names(&index, volume),
        vec![
            (10, 5, "docs".to_owned()),
            (11, 10, "a.txt".to_owned()),
            (11, 20, "b.txt".to_owned()),
            (11, 20, "c.txt".to_owned()),
            (20, 5, "links".to_owned()),
        ]
    );

    // The first name goes: the file is still found by the others, and
    // the record indexed under that name is untouched until removed.
    assert!(index.remove_name(volume, 11, 10, "a.txt"));
    assert!(!index.remove_name(volume, 11, 10, "a.txt"));
    assert_eq!(
        index.file_path(volume, 11).as_deref(),
        Ok("C:\\links\\b.txt")
    );
    assert!(index.contains_path("C:\\docs\\a.txt"));
    index.delete_subtree("C:\\docs\\a.txt");
    assert!(!index.contains_path("C:\\docs\\a.txt"));

    index.remove_file(volume, 11);
    assert_eq!(index.name_count(volume, 11), 0);
    assert_eq!(index.file_path(volume, 11), Err(NoPath::Unknown(11)));
    // Nodes that neither name a file nor hold a record are gone.
    assert!(index.find_node("C:\\links\\b.txt").is_none());
    assert!(index.find_node("C:\\links").is_some());
    assert_eq!(paths(&index), vec!["C:\\docs"]);
}

#[test]
fn a_record_inserted_with_its_file_id_names_the_file() {
    let mut index = SearchIndex::default();
    let volume = index.add_volume("C:\\", 5);
    let directory = Entry {
        is_dir: true,
        ..record("C:\\one")
    };
    assert!(!index.insert_identified(directory, volume, 10));
    assert!(!index.insert_identified(record("C:\\one\\a.txt"), volume, 11));
    assert!(
        index.insert_identified(record("C:\\one\\b.txt"), volume, 11),
        "a second name of a known file"
    );
    assert!(!index.insert_identified(record("C:\\one\\b.txt"), volume, 11));
    assert_eq!(
        named(&index, volume, 11),
        vec![(10, "a.txt".to_owned()), (10, "b.txt".to_owned())]
    );
    // What was placed under a file known only by its ID is found at the
    // path the file turns out to have.
    index.add_name(volume, 31, 30, "deep.txt", true);
    index.insert_identified(
        Entry {
            is_dir: true,
            ..record("C:\\two")
        },
        volume,
        30,
    );
    assert_eq!(
        index.file_path(volume, 31).as_deref(),
        Ok("C:\\two\\deep.txt")
    );
}

#[test]
fn names_differing_only_in_case_go_to_the_file_noted_last() {
    let (mut index, volume) = small_volume();
    assert!(index.add_name(volume, 12, 10, "A.TXT", true));
    assert_eq!(index.take_displaced(), vec![(volume, 11)]);
    assert_eq!(index.name_count(volume, 11), 0);
    assert_eq!(
        index.file_path(volume, 12).as_deref(),
        Ok("C:\\docs\\A.TXT")
    );
    assert!(index.take_displaced().is_empty());

    // A directory moved onto another's name takes over what is there.
    index.add_name(volume, 20, 5, "Docs2", true);
    index.add_name(volume, 21, 20, "A.txt", true);
    index.add_name(volume, 22, 20, "only-here.txt", true);
    index.insert(record("C:\\Docs2\\only-here.txt"));
    assert!(index.set_name(volume, 10, 5, "DOCS2", true));
    assert_eq!(
        index.file_path(volume, 22).as_deref(),
        Ok("C:\\DOCS2\\only-here.txt")
    );
    assert_eq!(
        index.file_path(volume, 12).as_deref(),
        Ok("C:\\DOCS2\\A.TXT")
    );
    let mut displaced: Vec<u64> = index
        .take_displaced()
        .into_iter()
        .map(|(_, file)| file)
        .collect();
    displaced.sort_unstable();
    assert_eq!(displaced, vec![20, 21]);
    assert!(index.contains_path("C:\\docs2\\only-here.txt"));
    assert!(index.contains_path("C:\\docs2\\a.txt"));
}

#[test]
fn removing_records_keeps_the_files_known_by_id() {
    let (mut index, volume) = small_volume();
    index.insert(record("C:\\docs\\by-path-only.txt"));
    index.insert(record("C:\\other\\x.txt"));
    index.delete_subtree("C:\\docs");
    assert_eq!(paths(&index), vec!["C:\\other\\x.txt"]);
    assert_eq!(
        index.file_path(volume, 11).as_deref(),
        Ok("C:\\docs\\a.txt")
    );
    // The node known by path only went with its record.
    assert!(index.find_node("C:\\docs\\by-path-only.txt").is_none());
    index.remove_file(volume, 11);
    index.remove_file(volume, 10);
    assert!(index.find_node("C:\\docs").is_none());
    assert_eq!(index.file_path(volume, 5).as_deref(), Ok("C:\\"));
}

#[test]
fn compaction_keeps_files_findable_by_id() {
    let mut index = SearchIndex::default();
    let volume = index.add_volume("C:\\", 5);
    index.add_name(volume, 10, 5, "keep", true);
    index.add_name(volume, 20, 5, "late-parent", true);
    for file in 0..2_000u64 {
        let path = format!("C:\\keep\\f{file}.txt");
        index.insert_identified(record(&path), volume, 1_000 + file);
    }
    index.add_name(volume, 1_000, 20, "second-name.txt", true);
    // A directory moved below one created after it: its number is lower
    // than its parent's from here on.
    index.add_name(volume, 30, 5, "z-new-parent", true);
    index.set_name(volume, 10, 30, "kept", true);
    let removed: Vec<String> = (10..2_000)
        .map(|file| format!("C:\\z-new-parent\\kept\\f{file}.txt"))
        .collect();
    for file in 10..2_000u64 {
        index.remove_file(volume, 1_000 + file);
    }
    index.apply_changes(Vec::new(), &removed);
    let report = index.memory_report();
    assert_eq!(report.entries, 10);
    assert_eq!(report.slots, 10, "compacted");
    assert_eq!(
        index.file_path(volume, 1_003).as_deref(),
        Ok("C:\\z-new-parent\\kept\\f3.txt")
    );
    assert_eq!(index.name_count(volume, 1_000), 2);
    assert_eq!(
        index.file_path(volume, 10).as_deref(),
        Ok("C:\\z-new-parent\\kept")
    );
    assert!(index.contains_path("C:\\z-new-parent\\kept\\f9.txt"));
    assert!(index.add_name(volume, 5_000, 10, "after.txt", true));
    assert_eq!(
        index.file_path(volume, 5_000).as_deref(),
        Ok("C:\\z-new-parent\\kept\\after.txt")
    );
}

#[test]
fn many_names_can_be_added_in_any_order() {
    let rows: Vec<(u64, u64, &str, bool)> = vec![
        (13, 12, "deep.txt", true),
        (12, 11, "c", true),
        (11, 10, "b", true),
        (10, 5, "a", true),
        (13, 10, "link.txt", true),
        (40, 99, "orphan.txt", true),
        (20, 21, "loop-a", true),
        (21, 20, "loop-b", true),
        (30, 5, "bad\u{FFFD}", false),
        (31, 30, "below.txt", true),
    ];
    let mut index = SearchIndex::default();
    let volume = index.add_volume("C:\\", 5);
    index.insert(record("C:\\a\\b\\c\\deep.txt"));
    let nodes_before = index.memory_report().nodes;
    index.add_names(volume, rows.len(), |row| rows[row]);
    assert_eq!(
        index.file_path(volume, 13).as_deref(),
        Ok("C:\\a\\b\\c\\deep.txt")
    );
    assert_eq!(index.name_count(volume, 13), 2);
    assert_eq!(index.file_path(volume, 40), Err(NoPath::Unknown(99)));
    assert!(index.file_path(volume, 20).is_err());
    assert!(index.file_path(volume, 21).is_err());
    assert_eq!(index.file_path(volume, 31), Err(NoPath::NonUnicode));
    // The names found the nodes of the record's path: only `link.txt`,
    // the orphan and its parent, the loop and the two odd names are new.
    assert_eq!(index.memory_report().nodes, nodes_before + 7);
    let mut saved = saved_names(&index, volume);
    saved.sort();
    let mut expected: Vec<(u64, u64, String)> = rows
        .iter()
        .map(|&(file, parent, name, _)| (file, parent, name.to_owned()))
        .collect();
    expected.sort();
    // One name of the loop cannot be placed, so it is not saved.
    saved.retain(|(file, _, _)| *file != 20 && *file != 21);
    expected.retain(|(file, _, _)| *file != 20 && *file != 21);
    assert_eq!(saved, expected);
}
