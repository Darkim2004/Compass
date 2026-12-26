use crate::index::crew::Crew;
use crate::index::tests::record;
use crate::index::{SearchIndex, NONE};
use crate::tests::{exact, folded};
use crate::{fold, Entry, Found, SearchRequest};
use std::sync::atomic::AtomicUsize;

#[test]
fn under_follows_the_tree_and_case_sensitive_under_compares_text() {
    let index = folded(vec![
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
fn under_names_one_folder_whatever_the_case_sensitivity_under_the_exact_rule() {
    let index = exact(&["/r/Case/a.txt", "/r/case/b.txt", "/r/a\\b/c.txt"]);
    let under = |root: &str, case_sensitive| {
        names(
            &index,
            &SearchRequest {
                under: Some(root.into()),
                case_sensitive,
                ..Default::default()
            },
        )
    };
    for case_sensitive in [false, true] {
        assert_eq!(under("/r/Case", case_sensitive), ["a.txt"]);
        assert_eq!(under("/r/case/", case_sensitive), ["b.txt"]);
        assert_eq!(under("/r/a\\b", case_sensitive), ["c.txt"]);
        assert!(under("/r/CASE", case_sensitive).is_empty());
        assert!(under("/r/a", case_sensitive).is_empty());
        assert!(under("\\r\\Case", case_sensitive).is_empty());
        assert_eq!(under("/", case_sensitive).len(), 3);
    }
}

#[test]
fn names_are_matched_in_any_case_under_the_exact_rule() {
    let index = exact(&["/r/README.txt", "/r/Readme.txt", "/r/other.txt"]);
    for query in ["readme", "README*", "raedme"] {
        let request = SearchRequest {
            query: Some(query.into()),
            fuzzy: query == "raedme",
            ..Default::default()
        };
        assert_eq!(names(&index, &request).len(), 2, "{query}");
    }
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
    let index = folded(vec![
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
    let index = folded(vec![
        record(recent),
        Entry {
            is_dir: true,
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
    let index = folded(vec![record(wow), record(native)]);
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
    let menu = "C:\\ProgramData\\Microsoft\\Windows\\Start Menu\\Programs\\setup.exe";
    let mut records: Vec<Entry> = (0..300)
        .map(|i| record(&format!("C:\\d{i}\\x\\setup.exe")))
        .collect();
    records.push(record(menu));
    let index = folded(records);
    assert_eq!(ranked(&index, "setup", false, Some(1)), vec![menu]);
}

#[test]
fn a_flood_of_noisy_matches_does_not_hide_the_best_plain_one() {
    let plain = "C:\\work\\site\\pages\\docs\\index.html";
    let mut records: Vec<Entry> = (0..1000)
        .map(|i| record(&format!("C:\\p\\node_modules\\m{i}\\index.js")))
        .collect();
    records.push(record(plain));
    let index = folded(records);
    assert_eq!(ranked(&index, "index", false, Some(5))[0], plain);
}

#[test]
fn ties_go_to_the_shallower_path_then_the_index_order_not_the_path_text() {
    let deep = |levels: usize, top: &str| format!("C:\\{top}{}\\notes.txt", "\\d".repeat(levels));
    let index = folded(vec![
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
    assert_eq!(
        ranked(&index, "di", true, None),
        vec!["C:\\x\\dig.txt", "C:\\x\\disc.iso"]
    );
    assert_eq!(ranked(&index, "dsc", true, None), vec!["C:\\x\\disc.iso"]);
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

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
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
                modified: match flags / 5 % 3 {
                    0 => None,
                    1 => Some(0),
                    _ => Some(i64::MAX / 2),
                },
                is_dir: (flags / 15).is_multiple_of(4),
                ..record(&path)
            });
        }
        let index = folded(records);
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
                            .score(
                                &entry.path,
                                &entry.name,
                                entry.is_dir,
                                entry.attributes,
                                entry.modified,
                            )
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

const NOW: i64 = 1_800_000_000;

fn every_match(index: &SearchIndex, request: &SearchRequest) -> Vec<String> {
    let (matcher, _) = crate::matcher::NameMatcher::compile(request).unwrap();
    let kind = crate::parse_kind(&request.kind).unwrap();
    let hidden: Vec<u32> = index
        .hidden
        .iter()
        .filter_map(|path| index.find_node(path))
        .collect();
    let mut ranking = crate::rank::Ranking::new(&matcher, None, NOW);
    let mut listed = Vec::new();
    let mut scratch = String::new();
    for (id, slot) in index.slots.iter().enumerate() {
        if slot.node == NONE || hidden.iter().any(|&root| index.is_within(slot.node, root)) {
            continue;
        }
        let id = id as u32;
        let is_dir = index.nodes[slot.node as usize].flags & crate::index::DIRECTORY != 0;
        if kind.is_some_and(|kind| (kind == crate::EntryKind::Directory) != is_dir) {
            continue;
        }
        let name = index.entry_name(id);
        let extension = crate::matcher::extension_of(name);
        if !request.extensions.is_empty()
            && !request.extensions.iter().any(|allowed| {
                if request.case_sensitive {
                    allowed == extension
                } else {
                    crate::fold_eq(allowed, extension)
                }
            })
        {
            continue;
        }
        let Some(distance) = matcher.distance_with(name, None, true, &mut scratch) else {
            continue;
        };
        listed.push(id);
        ranking.offer(
            crate::rank::Match {
                slot: id,
                name,
                is_dir,
                attributes: slot.attributes,
                modified: index.decode(id, slot.modified, |wide| wide.modified),
                distance,
                parent: index.nodes[slot.node as usize].parent,
            },
            || index.ancestor_names(slot.node),
        );
    }
    let mut found: Vec<String> = if request.rank {
        ranking
            .finish(|id| index.entry(id, &mut Vec::new()))
            .into_iter()
            .map(|entry| entry.path)
            .collect()
    } else {
        listed
            .into_iter()
            .map(|id| index.entry(id, &mut Vec::new()).path)
            .collect()
    };
    if let Some(limit) = request.limit {
        found.truncate(limit);
    }
    found
}

struct Probe {
    paths: std::collections::HashSet<String>,
    also: Vec<String>,
}

impl Probe {
    fn new(index: &SearchIndex) -> Self {
        let paths: Vec<String> = index
            .active_entries()
            .map(|entry| entry.path)
            .step_by(7)
            .collect();
        let mut also: Vec<String> = paths
            .iter()
            .step_by(3)
            .map(|path| path.to_lowercase())
            .collect();
        also.extend(paths.iter().cloned());
        also.push("C:\\nowhere\\file.txt".into());
        Self {
            paths: paths.into_iter().collect(),
            also,
        }
    }

    fn expected(&self, all: &[String]) -> std::collections::BTreeSet<String> {
        all.iter()
            .filter(|path| self.paths.contains(*path))
            .cloned()
            .collect()
    }
}

fn admitted(
    index: &SearchIndex,
    request: SearchRequest,
    probe: &Probe,
) -> std::collections::BTreeSet<String> {
    let request = SearchRequest {
        limit: Some(1),
        also: probe.also.clone(),
        ..request
    };
    let found = index
        .find_at(&request, None, NOW, Crew::of_machine())
        .unwrap();
    assert!(found.entries.len() <= 1);
    let scorer = crate::Scorer::new(&request).unwrap();
    found
        .also
        .into_iter()
        .filter(|entry| {
            !request.rank
                || scorer
                    .score(
                        &entry.path,
                        &entry.name,
                        entry.is_dir,
                        entry.attributes,
                        None,
                    )
                    .is_some()
        })
        .map(|entry| entry.path)
        .collect()
}

#[test]
fn the_paths_to_report_too_meet_every_filter_and_skip_hidden_or_unknown_ones() {
    let mut index = folded(vec![
        Entry {
            size: Some(10),
            ..record("C:\\work\\report.txt")
        },
        Entry {
            size: Some(5_000),
            ..record("C:\\work\\big report.txt")
        },
        record("C:\\other\\report.txt"),
        record("C:\\work\\staged\\report.txt"),
        record("C:\\work\\notes.txt"),
    ]);
    index.hide("C:\\work\\staged");
    let also: Vec<String> = [
        "C:\\work\\report.txt",
        "c:\\WORK\\REPORT.TXT",
        "C:\\work\\big report.txt",
        "C:\\other\\report.txt",
        "C:\\work\\staged\\report.txt",
        "C:\\work\\notes.txt",
        "C:\\work\\gone.txt",
    ]
    .map(String::from)
    .into();
    let request = SearchRequest {
        query: Some("report".into()),
        under: Some("C:\\work".into()),
        size: Some("<1k".into()),
        rank: true,
        limit: Some(1),
        also,
        ..Default::default()
    };
    let found = index.find(&request).unwrap();
    let paths = |entries: &[Entry]| -> Vec<String> {
        entries.iter().map(|entry| entry.path.clone()).collect()
    };
    assert_eq!(paths(&found.entries), ["C:\\work\\report.txt"]);
    assert_eq!(paths(&found.also), ["C:\\work\\report.txt"]);

    let missing_root = SearchRequest {
        under: Some("C:\\nowhere".into()),
        ..request.clone()
    };
    assert_eq!(index.find(&missing_root).unwrap(), Found::default());

    let too_many = SearchRequest {
        also: vec![String::new(); crate::query::MAX_ALSO + 1],
        ..request
    };
    assert!(index.find(&too_many).is_err());
}

#[test]
fn the_text_of_a_request_has_a_limit() {
    let index = folded(vec![record("C:\\work\\report.txt")]);
    let long = "a".repeat(crate::query::MAX_TEXT);
    let of = |change: &dyn Fn(&mut SearchRequest)| {
        let mut request = SearchRequest::default();
        change(&mut request);
        index.find(&request).is_ok()
    };
    for (length, is_found) in [(long.len(), true), (long.len() + 1, false)] {
        let text = &"a".repeat(length);
        assert_eq!(of(&|r| r.query = Some(text.clone())), is_found, "{length}");
        assert_eq!(of(&|r| r.path = Some(text.clone())), is_found, "{length}");
        assert_eq!(of(&|r| r.under = Some(text.clone())), is_found, "{length}");
    }
    assert!(!of(
        &|r| (r.query, r.path) = (Some(long.clone()), Some("a".into()))
    ));
    let half = crate::query::MAX_TEXT / 2;
    assert!(of(&|r| r.extensions = vec!["a".into(); half]));
    assert!(!of(&|r| r.extensions = vec!["a".into(); half + 1]));
    assert!(!of(&|r| r.extensions = vec![String::new(); 2 * half + 1]));
    assert!(!of(&|r| r.attributes = vec!["h".into(); half + 1]));
    assert!(
        of(&|r| r.also = vec![long.clone(); 3]),
        "each is looked up once"
    );
}

#[test]
fn a_unc_path_scores_its_empty_prefix_components_as_the_index_ranks_them() {
    let index = folded(vec![
        record("\\\\host\\share\\note.txt"),
        record("C:\\a\\b\\note.txt"),
    ]);
    let request = SearchRequest {
        query: Some("note".into()),
        rank: true,
        ..Default::default()
    };
    let found = searched(&index, &request);
    assert_eq!(found, ["C:\\a\\b\\note.txt", "\\\\host\\share\\note.txt"]);
    let scorer = crate::Scorer::new(&request).unwrap();
    let score = |path: &str| scorer.score(path, "note.txt", false, 0, None).unwrap();
    assert_eq!(
        score("C:\\a\\b\\note.txt") - score("\\\\host\\share\\note.txt"),
        crate::rank::DEPTH_PENALTY
    );
}

fn searched(index: &SearchIndex, request: &SearchRequest) -> Vec<String> {
    index
        .search_at(request, NOW)
        .unwrap()
        .into_iter()
        .map(|entry| entry.path)
        .collect()
}

#[test]
fn a_match_in_two_tiers_is_offered_once() {
    let mut records = vec![
        record("C:\\a.exe"),
        record("C:\\a.txt"),
        record("C:\\x\\ba.txt"),
    ];
    records.extend((0..9).map(|i| record(&format!("C:\\x\\zz{i}.txt"))));
    let index = SearchIndex::new(records);
    let request = SearchRequest {
        query: Some("a".into()),
        rank: true,
        limit: Some(2),
        ..Default::default()
    };
    assert_eq!(searched(&index, &request), ["C:\\a.exe", "C:\\a.txt"]);
}

fn several_words(query: &str, limit: Option<usize>) -> SearchRequest {
    SearchRequest {
        query: Some(query.into()),
        fuzzy: true,
        rank: true,
        multi_word: true,
        limit,
        ..Default::default()
    }
}

fn names(index: &SearchIndex, request: &SearchRequest) -> Vec<String> {
    index
        .search_at(request, NOW)
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect()
}

fn with_filler(paths: &[&str], filler: usize) -> SearchIndex {
    let mut records: Vec<Entry> = paths.iter().map(|path| record(path)).collect();
    records.extend((0..filler).map(|i| record(&format!("C:\\f\\zz{i}.txt"))));
    folded(records)
}

#[test]
fn several_words_rank_by_class_with_and_without_a_tier() {
    let paths = [
        "C:\\a\\Control Panel.lnk",
        "C:\\a\\xcontrl xpanel.txt",
        "C:\\a\\contrl-panelling.txt",
        "C:\\a\\panel contrl notes.txt",
        "C:\\a\\contrl panel.txt",
        "C:\\a\\contrl.txt",
    ];
    let expected = [
        "contrl panel.txt",
        "panel contrl notes.txt",
        "contrl-panelling.txt",
        "xcontrl xpanel.txt",
        "Control Panel.lnk",
    ];
    for filler in [0, 40] {
        let index = with_filler(&paths, filler);
        for limit in 1..=7 {
            assert_eq!(
                names(&index, &several_words("contrl panel", Some(limit))),
                expected[..limit.min(expected.len())],
                "filler {filler}, limit {limit}"
            );
        }
        let typed = SearchRequest {
            extensions: vec!["txt".into()],
            ..several_words("contrl panel", None)
        };
        assert_eq!(names(&index, &typed), expected[..4], "filler {filler}");
    }
}

#[test]
fn short_words_and_typos_in_every_word_rank_by_class_then_bonus() {
    let index = with_filler(
        &[
            "C:\\a\\aq3v2.txt",
            "C:\\a\\Q3 notes v2.pdf",
            "C:\\a\\v2 q3.txt",
            "C:\\a\\q3-v2.txt",
            "C:\\a\\q3.txt",
        ],
        20,
    );
    assert_eq!(
        names(&index, &several_words("q3 v2", None)),
        ["q3-v2.txt", "v2 q3.txt", "Q3 notes v2.pdf", "aq3v2.txt"]
    );
    assert_eq!(
        names(&index, &several_words("q3 v2", Some(1))),
        ["q3-v2.txt"]
    );
    let index = with_filler(
        &[
            "C:\\a\\Control Panel.txt",
            "C:\\a\\control panle.txt",
            "C:\\a\\panle contrl.txt",
            "C:\\a\\Contrl.txt",
        ],
        40,
    );
    for limit in [None, Some(1), Some(2)] {
        let expected = ["panle contrl.txt", "control panle.txt", "Control Panel.txt"];
        assert_eq!(
            names(&index, &several_words("contrl panle", limit)),
            expected[..limit.unwrap_or(3)],
            "limit {limit:?}"
        );
    }
}

#[test]
fn unranked_several_words_keep_the_order_of_their_mode() {
    let index = SearchIndex::new(vec![record("C:\\z-q3-v2.txt"), record("C:\\a-q3-v2.txt")]);
    let unranked = |fuzzy| SearchRequest {
        rank: false,
        fuzzy,
        ..several_words("q3 v2", Some(1))
    };
    assert_eq!(names(&index, &unranked(true)), ["a-q3-v2.txt"]);
    assert_eq!(names(&index, &unranked(false)), ["z-q3-v2.txt"]);
}

#[test]
fn an_invalid_filter_is_an_error_even_under_a_missing_folder() {
    let index = SearchIndex::new(vec![record("C:\\Work\\a.rs")]);
    let request = |size: &str| SearchRequest {
        under: Some("C:\\missing".into()),
        size: Some(size.into()),
        ..Default::default()
    };
    assert!(index.search(&request(">10XB")).is_err());
    assert!(index.search(&request(">10KB")).unwrap().is_empty());
}

fn random_index(seed: u64) -> SearchIndex {
    const FOLDERS: [&str; 12] = [
        "Windows",
        "WinSxS",
        "Start Menu",
        "Programs",
        "AppData",
        "node_modules",
        "Docs",
        "x",
        "Ab",
        "İnfo",
        "ς",
        "Temp",
    ];
    const NAMES: [&str; 40] = [
        "Q3 report final.pdf",
        "ControlPanel.exe",
        "control_panel.lnk",
        "Annual Report Q3.docx",
        "q3-v2.txt",
        "beta alpha.txt",
        "a.exe",
        "A.txt",
        "Alpha.lnk",
        "alpha",
        "beta",
        "ab.c",
        "Ab.H",
        "x\u{130}",
        "\u{130}x",
        "fooBar.txt",
        "Foo E.exe",
        "e",
        "E.lnk",
        "report.pdf",
        "Report Q3.docx",
        "x.p",
        "notes.",
        "\u{3c2}.txt",
        "qz",
        "1.log",
        "setup.exe",
        "Setup.lnk",
        "reprot.txt",
        "alpah.exe",
        "beat.lnk",
        "data",
        "zeta.p",
        "x]",
        "a,b",
        "b}",
        "Notes.txt",
        "my app.appref-ms",
        "dir.exe",
        "Q",
    ];
    let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    let mut seen = std::collections::HashSet::new();
    let mut records = vec![Entry {
        is_dir: true,
        ..record("C:\\")
    }];
    records[0].name = "C:\\".into();
    seen.insert(fold("C:\\"));
    while records.len() < 900 {
        let mut path = String::from("C:");
        for _ in 0..random.next() % 6 {
            path.push('\\');
            path.push_str(random.pick(&FOLDERS));
        }
        path.push('\\');
        path.push_str(random.pick(&NAMES));
        if random.next().is_multiple_of(2) {
            path.push_str(&format!("{}", random.next() % 9));
        }
        if !seen.insert(fold(&path)) {
            continue;
        }
        let flags = random.next();
        records.push(Entry {
            attributes: if flags.is_multiple_of(7) {
                crate::attribute::HIDDEN
            } else {
                0
            },
            modified: match flags / 7 % 4 {
                0 => None,
                1 => Some(NOW - 3 * 86_400),
                2 => Some(NOW - 400 * 86_400),
                _ => Some(NOW + 1_000),
            },
            is_dir: (flags / 28).is_multiple_of(5),
            ..record(&path)
        });
    }
    let mut index = folded(records.clone());
    let doomed: Vec<String> = records
        .iter()
        .skip(1)
        .filter(|_| random.next().is_multiple_of(3))
        .map(|entry| entry.path.clone())
        .collect();
    index.apply_changes(Vec::new(), &doomed);
    let mut respelled = Vec::new();
    for entry in records.iter().skip(1) {
        let choice = random.next();
        if !choice.is_multiple_of(4) {
            continue;
        }
        let path = if (choice / 4).is_multiple_of(2) {
            entry.path.to_uppercase()
        } else {
            entry.path.to_lowercase()
        };
        respelled.push(Entry {
            name: path.rsplit('\\').next().unwrap().to_owned(),
            path,
            ..entry.clone()
        });
    }
    index.apply_changes(respelled, &[]);
    if seed.is_multiple_of(2) {
        index.hide("C:\\x");
    }
    index
}

fn searched_by(index: &SearchIndex, request: &SearchRequest, crew: &Crew<'_>) -> Vec<String> {
    let found = index.find_at(request, None, NOW, crew).unwrap();
    found.entries.into_iter().map(|entry| entry.path).collect()
}

#[test]
fn a_search_goes_on_alone_when_every_helper_is_busy() {
    let index = random_index(1);
    let busy = AtomicUsize::new(0);
    let crew = Crew::eager(&busy, 3);
    let request = SearchRequest {
        fuzzy: true,
        rank: true,
        ..several_words("repotr q3", Some(10))
    };
    let expected = searched_by(&index, &request, &crew);
    assert!(!expected.is_empty());
    let hired = crew.hire();
    assert_eq!(hired.count, 3);
    assert_eq!(searched_by(&index, &request, &crew), expected);
}

#[test]
fn a_search_that_takes_too_long_fails_and_gives_no_part_of_its_results() {
    let index = random_index(1);
    let busy = AtomicUsize::new(0);
    let plain = SearchRequest {
        query: Some("r".into()),
        ..Default::default()
    };
    let ranked = SearchRequest {
        rank: true,
        ..plain.clone()
    };
    let nothing_but_also = SearchRequest {
        query: Some("no such name".into()),
        also: vec![index.active_entries().next().unwrap().path],
        ..Default::default()
    };
    for request in [plain, ranked, nothing_but_also] {
        for helpers in [0, 3] {
            let mut crew = Crew::eager(&busy, helpers);
            index.find_at(&request, None, NOW, &crew).unwrap();
            crew.give_up = std::time::Duration::ZERO;
            let error = index.find_at(&request, None, NOW, &crew).unwrap_err();
            assert!(error.to_string().contains("took longer"), "{error}");
        }
    }
}

#[test]
fn results_equal_an_exhaustive_walk_of_every_record() {
    std::thread::scope(|scope| {
        for (seed, helpers) in [(1, 3), (2, 1), (3, 3), (4, 2)] {
            scope.spawn(move || equal_an_exhaustive_walk(seed, helpers));
        }
    });
}

fn equal_an_exhaustive_walk(seed: u64, helpers: usize) {
    let busy = AtomicUsize::new(0);
    let crew = Crew::eager(&busy, helpers);
    let literals = [
        "a",
        "e",
        "x",
        "q",
        "1",
        "\u{130}",
        "ab",
        "qz",
        "AB",
        "",
        "alpha",
        "alpah",
        "report",
        "repotr",
        "notes",
        "beta",
        "setup",
        "fooBar",
        "foo e",
        "e foo",
        "report q3",
        "q3 report",
        "rep q",
        "repotr q3",
        "Report Q3",
        "alpha beta",
        "beta alpah",
        "a b",
        "q3 v2",
        "x \u{130}",
        "alpah exe",
        "contrl panle",
        "panel control",
    ];
    let globs = [
        "*",
        "*.p",
        "*.",
        "a*",
        "*[ab]",
        "*.{c,h}",
        "**/",
        "*:/",
        "*\u{130}",
        "x*",
        "*.exe",
        "*e",
        "*]",
        "a,b*",
        "C*",
        "*.{exe,lnk}",
        "?",
    ];
    let index = random_index(seed);
    let probe = Probe::new(&index);
    let mut checked = 0;
    for (query, glob) in literals
        .iter()
        .map(|query| (*query, false))
        .chain(globs.iter().map(|query| (*query, true)))
    {
        let several = query.split_whitespace().count() > 1;
        for (case_sensitive, multi_word) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            for (fuzzy, rank) in [(false, true), (true, true), (false, false)] {
                if fuzzy && (glob || query.is_empty()) {
                    continue;
                }
                for kind in ["any", "file", "dir"] {
                    for extensions in [vec![], vec!["exe".to_owned()]] {
                        let mut request = SearchRequest {
                            query: Some(query.into()),
                            case_sensitive,
                            fuzzy,
                            rank,
                            kind: kind.into(),
                            extensions,
                            limit: None,
                            multi_word,
                            ..Default::default()
                        };
                        if multi_word && !several {
                            let alone = SearchRequest {
                                multi_word: false,
                                ..request.clone()
                            };
                            assert_eq!(
                                searched(&index, &request),
                                searched(&index, &alone),
                                "seed {seed}, {request:?}"
                            );
                            continue;
                        }
                        let all = every_match(&index, &request);
                        for limit in [Some(0), Some(1), Some(2), Some(3), Some(10), Some(50), None]
                        {
                            request.limit = limit;
                            let expected = &all[..limit.unwrap_or(all.len()).min(all.len())];
                            assert_eq!(
                                searched(&index, &request),
                                expected,
                                "seed {seed}, {request:?}"
                            );
                            if rank {
                                assert_eq!(
                                    searched_by(&index, &request, &crew),
                                    expected,
                                    "split, seed {seed}, {request:?}"
                                );
                            }
                            checked += 1;
                        }
                        assert_eq!(
                            admitted(&index, request.clone(), &probe),
                            probe.expected(&all),
                            "seed {seed}, {request:?}"
                        );
                    }
                }
            }
        }
    }
    assert!(checked > 1000);
}
