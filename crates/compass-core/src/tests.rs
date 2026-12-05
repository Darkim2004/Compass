use super::*;
use std::time::Instant;

fn entry(path: &str, name: &str, size: Option<u64>, is_dir: bool, attributes: u32) -> Entry {
    Entry {
        path: path.to_owned(),
        name: name.to_owned(),
        size,
        created: Some(1_735_689_600),
        modified: Some(1_735_689_600),
        is_dir,
        attributes,
    }
}

#[test]
fn substring_trigram_and_case_sensitivity() {
    let index = SearchIndex::new(vec![
        entry("C:/docs/Readme.md", "Readme.md", Some(10), false, 0),
        entry("C:/docs/read-me.md", "read-me.md", Some(11), false, 0),
    ]);
    let mut request = SearchRequest {
        query: Some("read".into()),
        ..Default::default()
    };
    assert_eq!(index.search(&request).unwrap().len(), 2);
    request.case_sensitive = true;
    assert_eq!(index.search(&request).unwrap().len(), 1);
    request.exact = true;
    assert!(index.search(&request).unwrap().is_empty());
}

#[test]
fn wildcard_under_and_extension_filters_compose() {
    let index = SearchIndex::new(vec![
        entry("C:/work/project/a.rs", "a.rs", Some(5), false, 0),
        entry("C:/work/project2/b.rs", "b.rs", Some(5), false, 0),
        entry("C:/work/project/c.txt", "c.txt", Some(5), false, 0),
    ]);
    let request = SearchRequest {
        query: Some("*.rs".into()),
        under: Some("C:\\work\\project".into()),
        extensions: vec!["rs".into()],
        ..Default::default()
    };
    let results = index.search(&request).unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].path, "C:/work/project/a.rs");
}

#[test]
fn plain_path_filter_is_a_substring_and_unicode_trigrams_are_complete() {
    let index = SearchIndex::new(vec![
        entry(
            "C:/Users/Ana/Ångström.txt",
            "Ångström.txt",
            Some(2),
            false,
            0,
        ),
        entry("C:/Users/Bob/other.txt", "other.txt", Some(2), false, 0),
    ]);
    let request = SearchRequest {
        query: Some("NGS".into()),
        path: Some("users/ana".into()),
        ..Default::default()
    };
    let results = index.search(&request).unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].name, "Ångström.txt");
}

#[test]
fn fuzzy_options_are_validated_before_scanning_even_an_empty_index() {
    let index = SearchIndex::new(Vec::new());
    let request = SearchRequest {
        fuzzy: true,
        ..Default::default()
    };
    assert!(index.search(&request).is_err());

    let request = SearchRequest {
        query: Some("readme".into()),
        fuzzy: true,
        exact: true,
        ..Default::default()
    };
    assert!(index.search(&request).is_err());

    let request = SearchRequest {
        query: Some("read*".into()),
        fuzzy: true,
        ..Default::default()
    };
    assert!(index.search(&request).is_err());
}

#[test]
fn size_date_kind_attributes_and_unknown_metadata() {
    let index = SearchIndex::new(vec![
        entry("/tmp/.secret.txt", ".secret.txt", Some(2_000), false, 0),
        entry("/tmp/folder", "folder", None, true, attribute::DIRECTORY),
    ]);
    let request = SearchRequest {
        size: Some(">=1KiB".into()),
        created: Some(">=2024-12-01".into()),
        kind: "file".into(),
        attributes: vec!["hidden".into()],
        ..Default::default()
    };
    let results = index.search(&request).unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].name, ".secret.txt");

    let unknown_size = SearchIndex::new(vec![entry("/x", "x", None, false, 0)]);
    let request = SearchRequest {
        size: Some(">0".into()),
        ..Default::default()
    };
    assert!(unknown_size.search(&request).unwrap().is_empty());
}

#[test]
fn iso_date_filter_matches_the_local_calendar_day() {
    let date = NaiveDate::from_ymd_opt(2025, 1, 1).unwrap();
    let created = local_midnight(date, "test").unwrap().timestamp() + 4_321;
    let index = SearchIndex::new(vec![Entry {
        created: Some(created),
        ..entry("/x/a", "a", Some(1), false, 0)
    }]);
    let request = SearchRequest {
        created: Some("2025-01-01".into()),
        ..Default::default()
    };
    assert_eq!(index.search(&request).unwrap().len(), 1);
}

#[test]
fn fuzzy_matches_stem_and_ranks_closest_first() {
    let index = SearchIndex::new(vec![
        entry("/x/foobaz.txt", "foobaz.txt", Some(1), false, 0),
        entry("/x/foo.txt", "foo.txt", Some(1), false, 0),
        entry("/x/fob.txt", "fob.txt", Some(1), false, 0),
    ]);
    let request = SearchRequest {
        query: Some("foo".into()),
        fuzzy: true,
        ..Default::default()
    };
    let results = index.search(&request).unwrap();
    assert_eq!(results[0].name, "foo.txt");
    assert!(results.iter().any(|entry| entry.name == "fob.txt"));
    assert!(!results.iter().any(|entry| entry.name == "foobaz.txt"));
}

#[test]
fn fuzzy_length_filter_uses_case_folded_unicode_scalar_counts() {
    let index = SearchIndex::new(vec![
        entry("/x/İ.txt", "İ.txt", Some(1), false, 0),
        entry("/x/猫猫猫.txt", "猫猫猫.txt", Some(1), false, 0),
    ]);
    let request = SearchRequest {
        query: Some("i\u{307}".into()),
        fuzzy: true,
        max_edits: Some(0),
        ..Default::default()
    };
    assert_eq!(
        index
            .search(&request)
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect::<Vec<_>>(),
        vec!["İ.txt"]
    );

    let too_short = entry("/x/猫.txt", "猫.txt", Some(1), false, 0);
    assert_eq!(
        matcher::FuzzyMatcher::new("猫猫猫", 1, true).distance(&too_short.name),
        None
    );
}

fn named(names: &[&str]) -> SearchIndex {
    names
        .iter()
        .enumerate()
        // Its own directory each: names differing only in case would
        // otherwise be one record.
        .map(|(number, name)| {
            entry(
                &format!("C:\\files\\{number}\\{name}"),
                name,
                Some(1),
                false,
                0,
            )
        })
        .collect()
}

fn found(index: &SearchIndex, request: &SearchRequest) -> Vec<String> {
    index
        .search(request)
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect()
}

/// What a search finds when every record is checked by the matcher
/// alone, with no trigram candidates.
fn found_by_matcher_alone(index: &SearchIndex, request: &SearchRequest) -> Vec<String> {
    let (matcher, _) = matcher::NameMatcher::compile(request).unwrap();
    let extensions = normalize_extensions(&request.extensions, request.case_sensitive);
    let mut scratch = String::new();
    index
        .active_entries()
        .filter(|entry| {
            extensions.is_empty()
                || extensions
                    .iter()
                    .any(|allowed| fold_eq(allowed, matcher::extension_of(&entry.name)))
        })
        .filter(|entry| matcher.distance(&entry.name, &mut scratch).is_some())
        .map(|entry| entry.name)
        .collect()
}

#[test]
fn wildcard_and_extension_candidates_lose_no_match() {
    let mut names: Vec<String> = Vec::new();
    for stem in [
        "report",
        "Report-2024",
        "annual report",
        "rep",
        "re",
        "kernel32",
        "KERNEL32",
        "api-ms-win-core-file",
        "api-ms-win-crt-heap",
        "x",
        "notes.final",
        ".hidden",
        "\u{c5}ngstr\u{f6}m",
        "\u{39f}\u{394}\u{39f}\u{3a3}",
        "\u{3bf}\u{3b4}\u{3bf}\u{3c2}",
    ] {
        for extension in ["dll", "DLL", "pdf", "docx", "c", "rs", "tar.gz", ""] {
            names.push(if extension.is_empty() {
                stem.to_owned()
            } else {
                format!("{stem}.{extension}")
            });
        }
    }
    // Enough records that trigram intersection does not stop early.
    for filler in 0..200 {
        names.push(format!("filler-{filler:03}.dll"));
        names.push(format!("filler-{filler:03}.report.pdf"));
    }
    let index = named(&names.iter().map(String::as_str).collect::<Vec<_>>());
    let globs = [
        "*.dll",
        "*.DLL",
        "*.pdf",
        "report*",
        "*report*",
        "*REPORT*.{pdf,docx}",
        "api-ms-*core*.dll",
        "*.{c,rs}",
        "*.tar.gz",
        "re?ort.*",
        "[rR]eport*.pdf",
        "kernel32.d[il]l",
        "*",
        "*.*",
        "filler-0?[0-5].dll",
        "{report,kernel32}.{dll,pdf}",
        "*\u{3bf}\u{3b4}\u{3bf}\u{3c3}*",
        "*\u{39f}\u{394}\u{39f}\u{3a3}.dll",
        "\u{e5}ngs*",
    ];
    for case_sensitive in [false, true] {
        for glob in globs {
            let request = SearchRequest {
                query: Some(glob.into()),
                case_sensitive,
                kind: "any".into(),
                ..Default::default()
            };
            let expected = found_by_matcher_alone(&index, &request);
            assert_eq!(
                found(&index, &request),
                expected,
                "{glob} (case-sensitive: {case_sensitive})"
            );
        }
    }
    // The patterns above are not vacuous.
    let dll = SearchRequest {
        query: Some("*.dll".into()),
        ..Default::default()
    };
    assert_eq!(found(&index, &dll).len(), 15 * 2 + 200);
    let either = SearchRequest {
        query: Some("*REPORT*.{pdf,docx}".into()),
        ..Default::default()
    };
    assert_eq!(found(&index, &either).len(), 3 * 2 + 200);

    for extensions in [
        vec!["dll"],
        vec!["DLL", "pdf"],
        vec!["c"],
        vec!["c", "dll"],
        vec!["gz"],
        vec![".rs"],
    ] {
        for query in [None, Some("re"), Some("report"), Some("*port*")] {
            let request = SearchRequest {
                query: query.map(str::to_owned),
                extensions: extensions.iter().map(|value| value.to_string()).collect(),
                kind: "any".into(),
                ..Default::default()
            };
            assert_eq!(
                found(&index, &request),
                found_by_matcher_alone(&index, &request),
                "{query:?} with extensions {extensions:?}"
            );
        }
    }
    let by_extension = SearchRequest {
        extensions: vec!["dll".into()],
        limit: Some(20),
        ..Default::default()
    };
    assert_eq!(found(&index, &by_extension).len(), 20);
}

#[test]
fn every_kind_of_query_folds_case_the_way_the_trigram_index_does() {
    // Capital sigma lowercases to a final sigma at the end of a word
    // and to a plain one elsewhere; all three are one letter here.
    let index = named(&[
        "\u{39f}\u{394}\u{39f}\u{3a3}",
        "\u{3bf}\u{3b4}\u{3bf}\u{3c2}.txt",
    ]);
    let plain = "\u{3bf}\u{3b4}\u{3bf}\u{3c3}";
    let search = |request: SearchRequest| found(&index, &request).len();
    assert_eq!(
        search(SearchRequest {
            query: Some(plain.into()),
            ..Default::default()
        }),
        2
    );
    assert_eq!(
        search(SearchRequest {
            query: Some(plain.into()),
            exact: true,
            ..Default::default()
        }),
        1
    );
    assert_eq!(
        search(SearchRequest {
            query: Some(format!("{plain}*")),
            ..Default::default()
        }),
        2
    );
    assert_eq!(
        search(SearchRequest {
            query: Some(plain.into()),
            fuzzy: true,
            max_edits: Some(0),
            ..Default::default()
        }),
        2
    );
    assert_eq!(
        search(SearchRequest {
            path: Some(format!("/{plain}")),
            ..Default::default()
        }),
        2
    );
    // Case-sensitive searches still tell the spellings apart.
    assert_eq!(
        search(SearchRequest {
            query: Some(plain.into()),
            case_sensitive: true,
            ..Default::default()
        }),
        0
    );
}

#[test]
fn fuzzy_search_finds_exactly_the_names_within_the_edit_budget() {
    let mut names: Vec<String> = Vec::new();
    let stems = [
        "notepad",
        "notpad",
        "ntoepad",
        "notepadd",
        "nodepad",
        "notebook",
        "note",
        "pad",
        "wordpad",
        "NOTEPAD",
        "notepad++",
        "n0tep4d",
        "keypad",
        "notepads",
        "onenote",
        "microsoft-windows-shell",
        "microsoft-windows-shel",
        "microsoft-window-shell",
        "micros0ft-windows-shell",
        "microsoft-windows-kernel",
        "mcirosoft-windows-shell",
    ];
    for stem in stems {
        names.push(format!("{stem}.exe"));
        names.push(stem.to_owned());
    }
    let index = named(&names.iter().map(String::as_str).collect::<Vec<_>>());
    for query in [
        "notepad",
        "notpad",
        "pad",
        "microsoft-windows-shell",
        "wordpad.exe",
    ] {
        for max_edits in 0..=2 {
            let request = SearchRequest {
                query: Some(query.into()),
                fuzzy: true,
                max_edits: Some(max_edits),
                ..Default::default()
            };
            let mut expected: Vec<String> = names
                .iter()
                .filter(|name| {
                    let target = if query.contains('.') {
                        name.as_str()
                    } else {
                        FsPath::new(name).file_stem().unwrap().to_str().unwrap()
                    };
                    strsim::osa_distance(query, &target.to_lowercase()) <= max_edits
                })
                .cloned()
                .collect();
            let mut actual = found(&index, &request);
            expected.sort();
            actual.sort();
            assert_eq!(actual, expected, "{query} within {max_edits}");
        }
    }
}

#[test]
fn fuzzy_trigram_candidates_preserve_all_matches_within_threshold() {
    let entries = vec![
        entry(
            "/x/abcdefghijklmn.txt",
            "abcdefghijklmn.txt",
            Some(1),
            false,
            0,
        ),
        entry(
            "/x/abcedfghijklmn.txt",
            "abcedfghijklmn.txt",
            Some(1),
            false,
            0,
        ),
        entry(
            "/x/abcdxfghijklmn.txt",
            "abcdxfghijklmn.txt",
            Some(1),
            false,
            0,
        ),
        entry(
            "/x/zzzzzzzzzzzzzz.txt",
            "zzzzzzzzzzzzzz.txt",
            Some(1),
            false,
            0,
        ),
    ];
    let query = "abcdefghijklmn";
    let expected: Vec<_> = entries
        .iter()
        .filter(|entry| {
            strsim::osa_distance(
                query,
                FsPath::new(&entry.name)
                    .file_stem()
                    .unwrap()
                    .to_str()
                    .unwrap(),
            ) <= 2
        })
        .map(|entry| entry.name.clone())
        .collect();
    let index = SearchIndex::new(entries);
    let request = SearchRequest {
        query: Some(query.into()),
        fuzzy: true,
        max_edits: Some(2),
        ..Default::default()
    };
    let actual: Vec<_> = index
        .search(&request)
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    assert_eq!(actual.len(), expected.len());
    for name in expected {
        assert!(
            actual.contains(&name),
            "fuzzy candidate filter omitted {name}"
        );
    }
}

#[test]
fn stored_stem_signatures_never_hide_a_fuzzy_match() {
    // Random short names over few characters, so that near misses,
    // swaps and repeats are common, plus the cases the signature has
    // to get right: stems longer than it can count, characters outside
    // ASCII, a character that folds to two, dots, and no stem at all.
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let alphabet = ['a', 'b', 'c', 'A', '1', '-', '\u{e9}', '\u{c9}', '\u{130}'];
    let mut names: Vec<String> = (0..1_500)
        .map(|_| {
            let length = next() % 9;
            let stem: String = (0..length)
                .map(|_| alphabet[(next() % alphabet.len() as u64) as usize])
                .collect();
            match next() % 3 {
                0 => stem,
                1 => format!("{stem}.txt"),
                _ => format!("{stem}.a.b"),
            }
        })
        .collect();
    let long = "abc".repeat(30);
    names.extend([
        long.clone(),
        format!("{long}x.txt"),
        format!("{}.txt", &long[..62]),
        format!("{}.txt", &long[..63]),
        format!("{}.txt", &long[..64]),
        ".hidden".into(),
        "..".into(),
    ]);
    let mut index = named(&names.iter().map(String::as_str).collect::<Vec<_>>());
    let check = |index: &SearchIndex, names: &[String]| {
        for query in [
            "a",
            "ab",
            "abc",
            "ba1",
            "a-b",
            "\u{e9}a",
            "i\u{307}b",
            "abcab",
            &long[..63],
            &long,
            ".hidden",
        ] {
            for max_edits in 0..=2 {
                let request = SearchRequest {
                    query: Some(query.into()),
                    fuzzy: true,
                    max_edits: Some(max_edits),
                    kind: "any".into(),
                    ..Default::default()
                };
                let folded_query = fold(query);
                let mut expected: Vec<&String> = names
                    .iter()
                    .filter(|name| {
                        let target = if query.contains('.') {
                            name.as_str()
                        } else {
                            matcher::stem_of(name)
                        };
                        strsim::osa_distance(&folded_query, &fold(target)) <= max_edits
                    })
                    .collect();
                let mut actual = found(index, &request);
                expected.sort();
                actual.sort();
                assert_eq!(
                    actual.iter().collect::<Vec<_>>(),
                    expected,
                    "{query:?} within {max_edits}"
                );
            }
        }
    };
    check(&index, &names);

    // Signatures follow their records through removals and compaction.
    let removed: Vec<String> = (0..names.len())
        .filter(|number| number % 3 != 0)
        .map(|number| format!("C:\\files\\{number}"))
        .collect();
    index.apply_changes(Vec::new(), &removed);
    let kept: Vec<String> = names.iter().step_by(3).cloned().collect();
    assert_eq!(index.len(), kept.len());
    assert_eq!(index.memory_report().slots, kept.len(), "compacted");
    check(&index, &kept);
}

#[test]
fn an_insertion_into_a_trimmed_index_does_not_double_its_memory() {
    let mut index: SearchIndex = (0..50_000)
        .map(|i| {
            entry(
                &format!("C:\\data\\dir{}\\file-{i:06}.bin", i % 100),
                &format!("file-{i:06}.bin"),
                Some(1),
                false,
                0,
            )
        })
        .collect();
    let trimmed = index.memory_report();
    index.apply_changes(
        vec![entry(
            "C:\\data\\dir0\\one-more.bin",
            "one-more.bin",
            Some(1),
            false,
            0,
        )],
        &[],
    );
    let grown = index.memory_report();
    for (label, before, after) in [
        ("slots", trimmed.slot_structs, grown.slot_structs),
        ("nodes", trimmed.node_structs, grown.node_structs),
        ("names", trimmed.names, grown.names),
    ] {
        assert!(
            after > before && after <= before + before / 7,
            "{label}: {before} bytes grew to {after}"
        );
    }
}

#[test]
fn incremental_index_updates_remove_subtrees_and_replace_paths() {
    let mut index = SearchIndex::new(vec![
        entry("/work/project/a.rs", "old-a.rs", Some(1), false, 0),
        entry("/work/project/sub/b.rs", "old-b.rs", Some(1), false, 0),
        entry("/work/project2/c.rs", "other.rs", Some(1), false, 0),
    ]);
    index.apply_changes(
        vec![entry("/work/project/new.rs", "new.rs", Some(2), false, 0)],
        &["\\work\\project".into()],
    );
    let request = SearchRequest {
        query: Some("old".into()),
        ..Default::default()
    };
    assert!(index.search(&request).unwrap().is_empty());
    assert_eq!(index.active_entries().count(), 2);

    let replacement = entry("/work/project2/c.rs", "updated.rs", Some(3), false, 0);
    index.apply_changes(vec![replacement.clone()], &[]);
    let exact = SearchRequest {
        query: Some("updated.rs".into()),
        exact: true,
        ..Default::default()
    };
    assert_eq!(index.search(&exact).unwrap(), vec![replacement]);
    let stale = SearchRequest {
        query: Some("other.rs".into()),
        ..Default::default()
    };
    assert!(index.search(&stale).unwrap().is_empty());

    index.delete_subtree("/work");
    assert_eq!(index.active_entries().count(), 0);
    assert!(index.search(&SearchRequest::default()).unwrap().is_empty());
}

#[test]
fn deleting_subtree_scans_descendants_past_lexically_interleaved_sibling() {
    let root = entry("C:/work", "work", Some(0), true, attribute::DIRECTORY);
    let descendant = entry("C:/work/a/file.rs", "file.rs", Some(1), false, 0);
    let sibling = entry("C:/work-old/file.rs", "sibling.rs", Some(1), false, 0);
    let mut index = SearchIndex::new(vec![root, descendant, sibling.clone()]);

    index.delete_subtree("c:\\work\\");

    assert_eq!(index.active_entries().count(), 1);
    assert_eq!(index.active_entries().next(), Some(sibling));
}

#[test]
fn sqlite_round_trip_and_schema_version() {
    let mut store = Store::in_memory().unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    let entries = vec![entry("/x/a", "a", Some(0), false, attribute::HIDDEN)];
    store.save_entries(&entries).unwrap();
    assert_eq!(store.load_entries().unwrap(), entries);
    store
        .upsert_entries(&[entry("/x/a", "renamed", Some(1), false, 0)])
        .unwrap();
    assert_eq!(store.load_entries().unwrap()[0].name, "renamed");
    store.clear().unwrap();
    assert!(store.load_entries().unwrap().is_empty());
}

fn file_name(parent: u64, name: &str) -> FileName {
    FileName {
        parent,
        name: name.into(),
        unicode: true,
    }
}

fn saved_names(store: &Store, volume: &str) -> Vec<(u64, FileName)> {
    let mut names = Vec::new();
    assert!(store
        .for_each_name(volume, |id, name| {
            names.push((id, name));
            true
        })
        .unwrap());
    names
}

#[test]
fn volume_state_is_saved_with_the_entries_and_moves_with_each_batch() {
    let mut store = Store::in_memory().unwrap();
    // A file ID with its top bit set must survive SQLite's signed integers.
    let high = 0xFFFE_0000_0000_0010u64;
    let checkpoint = Checkpoint {
        volume: "c:".into(),
        root_id: 5,
        journal_id: u64::MAX - 7,
        next_usn: 1_000,
        // In increasing order of ID taken as unsigned, as replay keeps
        // them: read back in that order, not SQLite's.
        renames: vec![
            (11, file_name(10, "a-before.txt")),
            (
                high,
                FileName {
                    parent: 10,
                    name: "\u{fffd}-before.bin".into(),
                    unicode: false,
                },
            ),
        ],
    };
    let image = |visit: &mut NameVisitor<'_>| {
        visit(10, 5, "docs", true);
        visit(11, 10, "a.txt", true);
        visit(11, 5, "a-link.txt", true);
        visit(high, 10, "\u{fffd}.bin", false);
    };
    store
        .save_snapshot(
            &[entry("C:\\docs\\a.txt", "a.txt", Some(1), false, 0)],
            &[VolumeImage {
                checkpoint: checkpoint.clone(),
                names: &image,
            }],
            &[("resumable", "1"), ("scope", "c:")],
        )
        .unwrap();
    assert_eq!(store.checkpoints().unwrap(), vec![checkpoint.clone()]);
    assert_eq!(
        saved_names(&store, "c:"),
        // Stored as a signed integer, the high ID sorts first.
        vec![
            (
                high,
                FileName {
                    parent: 10,
                    name: "\u{fffd}.bin".into(),
                    unicode: false
                }
            ),
            (10, file_name(5, "docs")),
            (11, file_name(10, "a.txt")),
            (11, file_name(5, "a-link.txt")),
        ]
    );
    assert!(saved_names(&store, "d:").is_empty());
    assert_eq!(store.meta("resumable").unwrap().as_deref(), Some("1"));
    assert_eq!(store.meta("missing").unwrap(), None);

    // A batch: one file loses a name, one is gone, one is new; the
    // checkpoint moves; one note changes and the other stays.
    // The renames under way are replaced: one ended, one began.
    let moved = Checkpoint {
        next_usn: 2_000,
        renames: vec![(12, file_name(10, "b-before.txt"))],
        ..checkpoint
    };
    store
        .apply_checkpointed(
            &[entry("C:\\docs\\b.txt", "b.txt", Some(2), false, 0)],
            &["C:\\docs\\a.txt".into()],
            &[VolumeChange {
                checkpoint: moved.clone(),
                files: vec![
                    (11, vec![file_name(5, "a-link.txt")]),
                    (high, Vec::new()),
                    (12, vec![file_name(10, "b.txt")]),
                ],
            }],
            &[("resumable", "0")],
        )
        .unwrap();
    assert_eq!(store.checkpoints().unwrap(), vec![moved.clone()]);
    assert_eq!(
        saved_names(&store, "c:"),
        vec![
            (10, file_name(5, "docs")),
            (11, file_name(5, "a-link.txt")),
            (12, file_name(10, "b.txt")),
        ]
    );
    assert_eq!(store.meta("resumable").unwrap().as_deref(), Some("0"));
    assert_eq!(store.meta("scope").unwrap().as_deref(), Some("c:"));
    assert_eq!(store.load_entries().unwrap().len(), 1);

    // A batch that ends the last rename under way leaves none.
    let settled = Checkpoint {
        next_usn: 3_000,
        renames: Vec::new(),
        ..moved
    };
    store
        .apply_checkpointed(
            &[],
            &[],
            &[VolumeChange {
                checkpoint: settled.clone(),
                files: Vec::new(),
            }],
            &[],
        )
        .unwrap();
    assert_eq!(store.checkpoints().unwrap(), vec![settled]);
    assert_eq!(stored_renames(&store), 0);

    // A stopped visit reports that it did not finish.
    let mut seen = 0;
    assert!(!store
        .for_each_name("c:", |_, _| {
            seen += 1;
            false
        })
        .unwrap());
    assert_eq!(seen, 1);

    // Replacing the entries alone leaves nothing to resume from.
    store
        .save_entries(&[entry("C:\\other", "other", Some(1), false, 0)])
        .unwrap();
    assert!(store.checkpoints().unwrap().is_empty());
    assert!(saved_names(&store, "c:").is_empty());
    assert_eq!(store.meta("resumable").unwrap(), None);
}

#[test]
fn sqlite_apply_changes_deletes_only_separator_bounded_subtrees() {
    let mut store = Store::in_memory().unwrap();
    store
        .save_entries(&[
            entry("C:/work/project/a.rs", "a.rs", Some(5), false, 0),
            entry("C:/work/project/sub/b.rs", "b.rs", Some(6), false, 0),
            entry("C:/work/project2/c.rs", "c.rs", Some(7), false, 0),
        ])
        .unwrap();
    store
        .apply_changes(
            &[entry("C:/work/project/new.rs", "new.rs", Some(8), false, 0)],
            &["C:\\work\\project".into()],
        )
        .unwrap();
    let paths: Vec<String> = store
        .load_entries()
        .unwrap()
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    assert_eq!(
        paths,
        vec![
            "C:/work/project/new.rs".to_owned(),
            "C:/work/project2/c.rs".to_owned(),
        ]
    );
}

#[test]
fn sqlite_uses_index_identity_for_upserts_and_subtree_deletes() {
    let mut store = Store::in_memory().unwrap();
    store
        .save_entries(&[
            entry("C:\\Été", "Été", None, true, attribute::DIRECTORY),
            entry("C:\\Été\\a.txt", "a.txt", Some(1), false, 0),
            entry("C:\\Été-old\\b.txt", "b.txt", Some(1), false, 0),
        ])
        .unwrap();
    // Same identity (slashes and Unicode case differ): replaces, not duplicates.
    store
        .upsert_entries(&[entry("c:/été/A.TXT", "A.TXT", Some(2), false, 0)])
        .unwrap();
    let loaded = store.load_entries().unwrap();
    assert_eq!(loaded.len(), 3);
    assert!(loaded.iter().any(|entry| entry.path == "c:/été/A.TXT"));

    store.delete_subtree("c:/ÉTÉ/").unwrap();
    let paths: Vec<_> = store
        .load_entries()
        .unwrap()
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    assert_eq!(paths, vec!["C:\\Été-old\\b.txt".to_owned()]);
}

#[test]
fn sqlite_subtree_delete_is_an_indexed_range_not_a_table_scan() {
    let store = Store::in_memory().unwrap();
    for sql in [
        "DELETE FROM entries WHERE key = 'c:/x'",
        "DELETE FROM entries WHERE key >= 'c:/x/' AND key < 'c:/x0'",
    ] {
        let plan: Vec<String> = store
            .connection
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map([], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(
            plan.iter().any(|step| step.contains("PRIMARY KEY")),
            "{sql} does not use the primary key: {plan:?}"
        );
    }
}

struct TempFile(std::path::PathBuf);

impl TempFile {
    fn new(label: &str) -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        Self(std::env::temp_dir().join(format!(
            "compass-core-{label}-{}-{nonce}.db",
            std::process::id()
        )))
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let mut name = self.0.clone().into_os_string();
            name.push(suffix);
            let _ = std::fs::remove_file(name);
        }
    }
}

/// A volume exported to a file of its own and imported again comes back
/// whole, and only it: the other volumes are neither exported nor
/// touched by the import.
#[test]
fn an_exported_volume_stands_alone_and_comes_back_whole() {
    let main = TempFile::new("export-main");
    let parked = TempFile::new("export-parked");
    let index = SearchIndex::new(vec![
        entry("C:/a.txt", "a.txt", Some(1), false, 0),
        entry("D:/w", "w", None, true, 0),
        entry("D:/w/b.txt", "b.txt", Some(2), false, 0),
    ]);
    let names = names_of(&[(10, 5, "w"), (11, 10, "b.txt")]);
    let denied =
        Condition::warning(condition::code::SCAN_ACCESS_DENIED, "denied").with_path("D:/w/locked");
    let mut store = Store::open(&main.0).unwrap();
    store
        .save_index_with_recovery(
            &index,
            &[
                VolumeImage {
                    checkpoint: checkpoint("c:", 1),
                    names: &names,
                },
                VolumeImage {
                    checkpoint: checkpoint("d:", 7),
                    names: &names,
                },
            ],
            &[],
            std::slice::from_ref(&denied),
        )
        .unwrap();

    store
        .export_volume("d:", &["D:\\".to_owned()], &[("left", "42")], &parked.0)
        .unwrap();
    // It stands alone: no write-ahead log, its own notes, one volume.
    for suffix in ["-wal", "-shm"] {
        let mut log = parked.0.clone().into_os_string();
        log.push(suffix);
        assert!(!std::path::Path::new(&log).exists());
    }
    let exported = Store::exported_volume(&parked.0).unwrap();
    assert_eq!(exported.checkpoint, checkpoint("d:", 7));
    assert_eq!(exported.meta, [("left".to_owned(), "42".to_owned())]);
    {
        let alone = Store::open(&parked.0).unwrap();
        let paths: Vec<String> = alone
            .load_entries()
            .unwrap()
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        assert_eq!(paths, ["D:/w", "D:/w/b.txt"]);
        assert_eq!(alone.recovery().unwrap(), std::slice::from_ref(&denied));
        assert_eq!(saved_names(&alone, "d:").len(), 2);
    }
    // Exporting again over it is refused.
    assert!(store
        .export_volume("d:", &["D:\\".to_owned()], &[], &parked.0)
        .is_err());

    // Overlapping roots copy each row once.
    let overlapping = TempFile::new("export-overlap");
    store
        .export_volume(
            "d:",
            &["D:\\".to_owned(), "D:\\w".to_owned()],
            &[],
            &overlapping.0,
        )
        .unwrap();

    // Another volume took the letter meanwhile: what it left under the
    // paths goes with the import, so the two never mix.
    store
        .forget_volume("d:", &["D:\\".to_owned()], &[])
        .unwrap();
    assert_eq!(stored_renames(&store), 1);
    store
        .upsert_entries(&[entry("D:/other.txt", "other.txt", Some(3), false, 0)])
        .unwrap();
    assert!(store.recovery().unwrap().is_empty());
    store
        .import_volume(&parked.0, &["D:\\".to_owned()], &[("units", "back")])
        .unwrap();
    assert_eq!(store.meta("units").unwrap().as_deref(), Some("back"));
    let mut under = Vec::new();
    assert!(store
        .for_each_entry_under(&["D:\\".to_owned()], |entry| {
            under.push(entry.path);
            true
        })
        .unwrap());
    assert_eq!(under, ["D:/w", "D:/w/b.txt"]);
    assert_eq!(store.load_entries().unwrap().len(), 3);
    assert_eq!(
        store.checkpoints().unwrap(),
        [checkpoint("c:", 1), checkpoint("d:", 7)]
    );
    assert_eq!(saved_names(&store, "d:").len(), 2);
    assert_eq!(store.recovery().unwrap(), [denied]);
    // A volume of which nothing is saved cannot be exported.
    let other = TempFile::new("export-none");
    assert!(store
        .export_volume("e:", &["E:\\".to_owned()], &[], &other.0)
        .is_err());

    // A row of the wrong type is refused before anything moves.
    {
        let tampered = Connection::open(&overlapping.0).unwrap();
        tampered
            .execute(
                "UPDATE entries SET size = 'big' WHERE path = 'D:/w/b.txt'",
                [],
            )
            .unwrap();
    }
    let before = store.load_entries().unwrap();
    let error = store
        .import_volume(&overlapping.0, &["D:\\".to_owned()], &[])
        .unwrap_err();
    assert!(format!("{error:#}").contains("wrong types"), "{error:#}");
    assert_eq!(store.load_entries().unwrap(), before);
}

/// A volume exported from one drive letter and imported on another
/// (issue #39) comes back under the new letter, whole: its paths, keys
/// and root's name, its denied paths, checkpoint and names, in place of
/// whatever the new letter held, names included. Another volume stays
/// as it was.
#[test]
fn an_exported_volume_comes_back_on_another_letter() {
    let main = TempFile::new("reletter-main");
    let parked = TempFile::new("reletter-parked");
    let index = SearchIndex::new(vec![
        entry("C:/a.txt", "a.txt", Some(1), false, 0),
        entry("D:/", "D:", None, true, 0),
        entry("D:/w", "w", None, true, 0),
        entry("D:/w/b.txt", "b.txt", Some(2), false, 0),
    ]);
    let names = names_of(&[(10, 5, "w"), (11, 10, "b.txt")]);
    let denied =
        Condition::warning(condition::code::SCAN_ACCESS_DENIED, "denied").with_path("D:/w/locked");
    let mut store = Store::open(&main.0).unwrap();
    let image = |volume: &str, journal| VolumeImage {
        checkpoint: checkpoint(volume, journal),
        names: &names,
    };
    store
        .save_index_with_recovery(
            &index,
            &[image("c:", 1), image("d:", 7)],
            &[],
            std::slice::from_ref(&denied),
        )
        .unwrap();
    store
        .export_volume("d:", &["D:\\".to_owned()], &[], &parked.0)
        .unwrap();
    // Meanwhile F: held another volume, with names of its own.
    let others = names_of(&[(20, 5, "old")]);
    store
        .save_index(
            &SearchIndex::new(vec![
                entry("C:/a.txt", "a.txt", Some(1), false, 0),
                entry("F:/old.txt", "old.txt", Some(3), false, 0),
            ]),
            &[
                image("c:", 1),
                VolumeImage {
                    checkpoint: checkpoint("f:", 9),
                    names: &others,
                },
            ],
            &[],
        )
        .unwrap();
    // D:'s rename under way went with its checkpoint.
    assert_eq!(stored_renames(&store), 2);

    store
        .import_volume_as(&parked.0, &["F:\\".to_owned()], &[("units", "moved")], 'F')
        .unwrap();
    assert_eq!(stored_renames(&store), 2);
    let entries = store.load_entries().unwrap();
    let paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
    assert_eq!(paths, ["C:/a.txt", "F:/", "F:/w", "F:/w/b.txt"]);
    assert_eq!(entries[1].name, "F:");
    assert_eq!(entries[3].name, "b.txt");
    let mut under = 0;
    assert!(store
        .for_each_entry_under(&["f:".to_owned()], |_| {
            under += 1;
            true
        })
        .unwrap());
    assert_eq!(under, 3);
    assert_eq!(
        store.checkpoints().unwrap(),
        [checkpoint("c:", 1), checkpoint("f:", 7)]
    );
    assert_eq!(saved_names(&store, "f:"), saved_names(&store, "c:"));
    assert_eq!(saved_names(&store, "f:").len(), 2);
    assert!(saved_names(&store, "d:").is_empty());
    assert_eq!(
        store.recovery().unwrap(),
        [
            Condition::warning(condition::code::SCAN_ACCESS_DENIED, "denied")
                .with_path("F:/w/locked")
        ]
    );
    assert_eq!(store.meta("units").unwrap().as_deref(), Some("moved"));
    assert!(store
        .import_volume_as(&parked.0, &["F:\\".to_owned()], &[], '1')
        .is_err());
}

#[test]
fn a_file_store_uses_the_write_ahead_log_and_survives_reopening() {
    let file = TempFile::new("wal");
    let entries = vec![entry("/x/a", "a", Some(1), false, 0)];
    {
        let mut store = Store::open(&file.0).unwrap();
        let mode: String = store
            .connection
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        let synchronous: i64 = store
            .connection
            .pragma_query_value(None, "synchronous", |row| row.get(0))
            .unwrap();
        assert_eq!(synchronous, 1, "NORMAL");
        store.save_entries(&entries).unwrap();
    }
    let store = Store::open(&file.0).unwrap();
    assert_eq!(store.load_entries().unwrap(), entries);
    assert_eq!(store.load_index().unwrap().len(), 1);
}

#[test]
fn a_corrupt_database_is_reported_as_a_store_fault() {
    // Not a database at all.
    let garbage = TempFile::new("garbage");
    std::fs::write(&garbage.0, vec![0x5a; 8192]).unwrap();
    let error = Store::open(&garbage.0)
        .err()
        .expect("garbage must not open");
    assert_eq!(store_fault(&error), Some(StoreFault::Corrupt), "{error:#}");

    // A real database whose pages were overwritten: the header still
    // opens, and reading the rows finds the damage.
    let damaged = TempFile::new("damaged");
    {
        let mut store = Store::open(&damaged.0).unwrap();
        let entries: Vec<Entry> = (0..2_000)
            .map(|i| {
                entry(
                    &format!("/x/file-{i:05}.txt"),
                    "file.txt",
                    Some(i),
                    false,
                    0,
                )
            })
            .collect();
        store.save_entries(&entries).unwrap();
        store
            .connection
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
    }
    let mut bytes = std::fs::read(&damaged.0).unwrap();
    assert!(bytes.len() > 16_384, "{} bytes", bytes.len());
    for byte in &mut bytes[4096..] {
        *byte = 0xa5;
    }
    std::fs::write(&damaged.0, bytes).unwrap();
    let error = Store::open(&damaged.0)
        .and_then(|store| store.load_index())
        .err()
        .expect("damaged pages must not load");
    assert_eq!(store_fault(&error), Some(StoreFault::Corrupt), "{error:#}");
}

#[test]
fn a_database_from_a_newer_version_is_reported_as_a_store_fault() {
    let file = TempFile::new("newer");
    {
        let connection = Connection::open(&file.0).unwrap();
        connection
            .execute_batch(&format!("PRAGMA user_version = {};", SCHEMA_VERSION + 1))
            .unwrap();
    }
    let error = Store::open(&file.0)
        .err()
        .expect("newer schema must not open");
    assert_eq!(
        store_fault(&error),
        Some(StoreFault::NewerSchema {
            found: SCHEMA_VERSION + 1
        })
    );
    assert!(format!("{error:#}").contains("newer than supported"));
}

#[test]
fn an_environment_failure_is_not_a_store_fault() {
    // A directory where the database file should be cannot be opened,
    // but nothing is wrong with a database.
    let directory = TempFile::new("directory");
    std::fs::create_dir(&directory.0).unwrap();
    let error = Store::open(&directory.0)
        .err()
        .expect("a directory must not open");
    assert_eq!(store_fault(&error), None, "{error:#}");
    std::fs::remove_dir(&directory.0).unwrap();
    assert_eq!(store_fault(&anyhow!("disk full")), None);
}

#[test]
fn a_cancelled_load_stops_early_and_returns_nothing() {
    let mut store = Store::in_memory().unwrap();
    let entries: Vec<Entry> = (0..LOAD_CHECK_INTERVAL * 3)
        .map(|i| entry(&format!("/x/{i}"), "f", Some(1), false, 0))
        .collect();
    store.save_entries(&entries).unwrap();
    let mut checks = 0;
    let loaded = store
        .load_index_while(|| {
            checks += 1;
            checks < 2
        })
        .unwrap();
    assert!(loaded.is_none());
    assert_eq!(checks, 2);
    let loaded = store.load_index_while(|| true).unwrap().unwrap();
    assert_eq!(loaded.len(), entries.len());
}

/// Only what is under the roots, and admitted, is loaded (issue #39),
/// and the load stops when asked to.
#[test]
fn a_load_under_roots_reads_only_those_admitted_there() {
    let mut store = Store::in_memory().unwrap();
    let mut entries = vec![
        entry("C:/a", "a", Some(1), false, 0),
        entry("C:/mnt/vol/b", "b", Some(1), false, 0),
        entry("D:/c", "c", Some(1), false, 0),
        entry("E:/d", "d", Some(1), false, 0),
    ];
    entries.extend(
        (0..LOAD_CHECK_INTERVAL * 2).map(|i| entry(&format!("E:/x/{i}"), "f", None, false, 0)),
    );
    store.save_entries(&entries).unwrap();
    let roots = ["c:".to_owned(), "E:".to_owned()];
    let loaded = store
        .load_index_under_while(&roots, |entry| !entry.path.contains("/mnt/"), || true)
        .unwrap()
        .unwrap();
    let mut paths: Vec<String> = loaded
        .active_entries()
        .map(|entry| entry.path.clone())
        .filter(|path| !path.starts_with("E:/x/"))
        .collect();
    paths.sort();
    assert_eq!(paths, ["C:/a", "E:/d"]);
    assert_eq!(loaded.len(), 2 + LOAD_CHECK_INTERVAL * 2);
    assert!(store
        .load_index_under_while(&roots, |_| true, || false)
        .unwrap()
        .is_none());
}

#[test]
fn sqlite_discards_version_one_cache() {
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(
            "CREATE TABLE entries (path TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL,
                   size INTEGER, created INTEGER, modified INTEGER, is_dir INTEGER NOT NULL,
                   attributes INTEGER NOT NULL);
                 CREATE INDEX entries_name_idx ON entries(name);
                 INSERT INTO entries VALUES ('C:/old', 'old', 1, NULL, NULL, 0, 0);
                 PRAGMA user_version = 1;",
        )
        .unwrap();
    let mut store = Store::from_connection(connection).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION);
    assert!(store.load_entries().unwrap().is_empty());
    store
        .save_entries(&[entry("C:/new", "new", Some(1), false, 0)])
        .unwrap();
    assert_eq!(store.load_entries().unwrap().len(), 1);
}

#[test]
fn index_len_counts_live_records_only() {
    let mut index = SearchIndex::new(vec![
        entry("/a/x", "x", Some(1), false, 0),
        entry("/a/y", "y", Some(1), false, 0),
    ]);
    index.apply_changes(vec![entry("/A/X", "X", Some(2), false, 0)], &[]);
    assert_eq!(index.len(), 2);
    index.delete_subtree("/a");
    assert!(index.is_empty());
}

/// Manual release-mode benchmark: `cargo test -p compass-core --release
/// benchmark_one_million_entries -- --ignored --nocapture`. Reports p95
/// latency for exact, substring, wildcard, and short fuzzy searches.
#[test]
#[ignore = "manual 1M-entry memory/performance benchmark"]
fn benchmark_one_million_entries() {
    let build_started = Instant::now();
    let entries: Vec<Entry> = (0..1_000_000)
        .map(|index| {
            let name = if index % 5_000 == 0 {
                format!("x{:02}.txt", (index / 5_000) % 100)
            } else {
                format!("document-{index:07}.txt")
            };
            let path = if index % 5_000 == 0 {
                format!("C:/benchmark/{index}/{name}")
            } else {
                format!("C:/benchmark/{name}")
            };
            Entry {
                path,
                name,
                size: Some((index % 1_000_000) as u64),
                created: None,
                modified: None,
                is_dir: false,
                attributes: 0,
            }
        })
        .collect();
    let index = SearchIndex::new(entries);
    let build_elapsed = build_started.elapsed();

    let mut samples: [Vec<std::time::Duration>; 4] =
        std::array::from_fn(|_| Vec::with_capacity(100));
    let mut total_hits = [0usize; 4];
    for iteration in 0..100 {
        let mut value = 900_001 + iteration;
        if value % 5_000 == 0 {
            value += 1;
        }
        let expected_name = format!("document-{value:07}.txt");
        let cases = [
            SearchRequest {
                query: Some(expected_name.clone()),
                exact: true,
                ..Default::default()
            },
            SearchRequest {
                query: Some(format!("{value:07}")),
                ..Default::default()
            },
            SearchRequest {
                query: Some(format!("document-{value:07}.*")),
                ..Default::default()
            },
            SearchRequest {
                query: Some("x0O".into()),
                fuzzy: true,
                max_edits: Some(1),
                ..Default::default()
            },
        ];

        for (case_index, request) in cases.iter().enumerate() {
            let started = Instant::now();
            let results = index.search(request).unwrap();
            samples[case_index].push(started.elapsed());
            total_hits[case_index] += results.len();
            if case_index < 3 {
                assert_eq!(results.len(), 1);
                assert_eq!(results[0].name, expected_name);
            } else {
                // There are two records for each x00 through x09 name.
                // Each is one edit from this short fuzzy query.
                assert_eq!(results.len(), 20);
            }
        }
    }

    let estimated_bytes = index.memory_report().total();
    let p95 = |values: &[std::time::Duration]| {
        let mut sorted = values.to_vec();
        sorted.sort_unstable();
        let rank = (sorted.len() * 95).div_ceil(100);
        sorted[rank - 1]
    };

    // Ranked fuzzy searches as a launcher sends them while one types:
    // the shortest queries match every record, and none stops early.
    for query in ["d", "doc", "docum", "document-0900"] {
        let request = SearchRequest {
            query: Some(query.into()),
            fuzzy: true,
            rank: true,
            limit: Some(50),
            ..Default::default()
        };
        let timings: Vec<_> = (0..20)
            .map(|_| {
                let started = Instant::now();
                let results = index.search(&request).unwrap();
                assert_eq!(results.len(), 50);
                started.elapsed()
            })
            .collect();
        eprintln!("ranked fuzzy {query:?}: p95={:.2?}", p95(&timings));
    }
    // For comparison, the cost of visiting every record: a query too
    // short for trigrams that matches none.
    for (query, rank) in [("q", false), ("q", true)] {
        let request = SearchRequest {
            query: Some(query.into()),
            rank,
            limit: Some(50),
            ..Default::default()
        };
        let timings: Vec<_> = (0..20)
            .map(|_| {
                let started = Instant::now();
                index.search(&request).unwrap();
                started.elapsed()
            })
            .collect();
        eprintln!("scan {query:?} rank={rank}: p95={:.2?}", p95(&timings));
    }
    // The CLI's defaults before issue #34 (unranked, not fuzzy) and
    // after it (ranked, fuzzy where fuzzy applies). Without a limit both
    // return every match; with one, only an unranked search stops early.
    for (query, extension, limit) in [
        (Some("document-0900"), None, None),
        // One typo away from one name: found only with fuzzy.
        (Some("documnet-0900123"), None, None),
        (Some("doc"), None, None),
        (Some("doc"), None, Some(20)),
        (None, Some("txt"), None),
    ] {
        for rank in [false, true] {
            let mut request = SearchRequest {
                query: query.map(str::to_owned),
                extensions: extension.into_iter().map(str::to_owned).collect(),
                limit,
                rank,
                ..Default::default()
            };
            request.fuzzy = input::fuzzy_by_default(&request);
            let mut hits = 0;
            let timings: Vec<_> = (0..10)
                .map(|_| {
                    let started = Instant::now();
                    hits = index.search(&request).unwrap().len();
                    started.elapsed()
                })
                .collect();
            eprintln!(
                "cli default {query:?} type={extension:?} limit={limit:?} rank={rank} fuzzy={}: hits={hits} p95={:.2?}",
                request.fuzzy,
                p95(&timings)
            );
        }
    }
    eprintln!(
        "1M entries: build={:.2?}; 100 searches each: exact hits={} p95={:.2?}, substring hits={} p95={:.2?}, wildcard hits={} p95={:.2?}, fuzzy-short hits={} p95={:.2?}; estimated retained index payload={:.1} MiB (array, arena and posting capacities plus hash table buckets; excludes allocator overhead)",
        build_elapsed,
        total_hits[0], p95(&samples[0]),
        total_hits[1], p95(&samples[1]),
        total_hits[2], p95(&samples[2]),
        total_hits[3], p95(&samples[3]),
        estimated_bytes as f64 / (1024.0 * 1024.0),
    );
    assert_eq!(total_hits, [100, 100, 100, 2_000]);
}

// Tests of the differential save, `Store::save_index`.

fn rows_changed(store: &Store) -> u64 {
    store.connection.total_changes()
}

fn by_path(mut entries: Vec<Entry>) -> Vec<Entry> {
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    entries
}

fn stored_entries(store: &Store) -> Vec<Entry> {
    by_path(store.load_entries().unwrap())
}

fn live_entries(index: &SearchIndex) -> Vec<Entry> {
    by_path(index.active_entries().collect())
}

fn file(number: usize, size: u64) -> Entry {
    let name = format!("file{number}.txt");
    entry(
        &format!("C:/dir{}/{name}", number % 7),
        &name,
        Some(size),
        false,
        0,
    )
}

/// A checkpoint with a rename under way whose name tells the position,
/// so that a checkpoint saved at another position compares unequal.
fn checkpoint(volume: &str, next_usn: i64) -> Checkpoint {
    Checkpoint {
        volume: volume.into(),
        root_id: 5,
        journal_id: 9,
        next_usn,
        renames: vec![(11, file_name(10, &format!("before-{next_usn}.txt")))],
    }
}

/// How many renames under way the store holds, of any volume.
fn stored_renames(store: &Store) -> i64 {
    store
        .connection
        .query_row("SELECT COUNT(*) FROM renames", [], |row| row.get(0))
        .unwrap()
}

/// Names as `(file, parent, name)`, handed over in the order given.
fn names_of(list: &[(u64, u64, &'static str)]) -> impl Fn(&mut NameVisitor<'_>) {
    let list = list.to_vec();
    move |visit| {
        for &(id, parent, name) in &list {
            visit(id, parent, name, true);
        }
    }
}

fn expected_names(list: &[(u64, u64, &'static str)]) -> Vec<(u64, FileName)> {
    list.iter()
        .map(|&(id, parent, name)| (id, file_name(parent, name)))
        .collect()
}

#[test]
fn save_index_into_an_empty_store_round_trips() {
    let index = SearchIndex::new((0..40).map(|n| file(n, n as u64)).collect());
    let mut store = Store::in_memory().unwrap();
    store.save_index(&index, &[], &[("scope", "x")]).unwrap();
    assert_eq!(stored_entries(&store), live_entries(&index));
    assert_eq!(store.load_index().unwrap().len(), 40);
    assert_eq!(store.meta("scope").unwrap().as_deref(), Some("x"));
    assert_eq!(store.meta(ENTRY_COUNT).unwrap().as_deref(), Some("40"));
    assert_eq!(
        store.meta(NAME_BYTES).unwrap(),
        Some(index.name_bytes().to_string())
    );
}

#[test]
fn save_index_writes_only_the_rows_that_changed() {
    let mut index = SearchIndex::new((0..200).map(|n| file(n, 10)).collect());
    let mut store = Store::in_memory().unwrap();
    store.save_index(&index, &[], &[]).unwrap();

    // A new record (a longer name than the one removed, so a note
    // changes too), a removal, a new size, and a change of letter case.
    index.insert(entry(
        "C:/dir1/a-much-longer-name.txt",
        "a-much-longer-name.txt",
        Some(1),
        false,
        0,
    ));
    index.delete_subtree("C:/dir2/file2.txt");
    index.insert(file(3, 99));
    index.insert(entry("C:/dir4/File4.TXT", "File4.TXT", Some(10), false, 0));
    let before = rows_changed(&store);
    store.save_index(&index, &[], &[]).unwrap();
    // Four entry rows and the name-bytes note; the count is unchanged.
    assert_eq!(rows_changed(&store) - before, 5);
    assert_eq!(stored_entries(&store), live_entries(&index));
    assert!(stored_entries(&store)
        .iter()
        .any(|stored| stored.path == "C:/dir4/File4.TXT"));
}

#[test]
fn saving_an_unchanged_index_again_writes_no_entries_or_names() {
    let index = SearchIndex::new((0..50).map(|n| file(n, 1)).collect());
    let names = names_of(&[(10, 5, "a"), (11, 10, "b"), (11, 5, "b2")]);
    let mut store = Store::in_memory().unwrap();
    let save = |store: &mut Store| {
        store
            .save_index(
                &index,
                &[VolumeImage {
                    checkpoint: checkpoint("c:", 7),
                    names: &names,
                }],
                &[("scope", "x")],
            )
            .unwrap();
    };
    save(&mut store);
    let before = rows_changed(&store);
    save(&mut store);
    // Only the checkpoint is upserted unconditionally, and its rename
    // under way written again (deleted and inserted).
    assert_eq!(rows_changed(&store) - before, 1 + 2);
}

#[test]
fn save_index_rewrites_only_files_whose_names_changed() {
    let mut store = Store::in_memory().unwrap();
    let index = SearchIndex::default();
    let first_c = names_of(&[(10, 5, "a"), (11, 10, "b"), (11, 5, "b2"), (12, 10, "c")]);
    let first_c = &first_c;
    let others = names_of(&[(13, 10, "d"), (20, 5, "x")]);
    let first_c_all = |visit: &mut NameVisitor<'_>| {
        first_c(visit);
        others(visit);
    };
    let d = names_of(&[(30, 5, "y")]);
    store
        .save_index(
            &index,
            &[
                VolumeImage {
                    checkpoint: checkpoint("c:", 1),
                    names: &first_c_all,
                },
                VolumeImage {
                    checkpoint: checkpoint("d:", 1),
                    names: &d,
                },
            ],
            &[],
        )
        .unwrap();
    assert_eq!(saved_names(&store, "d:"), expected_names(&[(30, 5, "y")]));

    // 11 loses a name, 12 gains one, 13 is gone, 14 is new; 10 and 20
    // stay. Volume d: is no longer given.
    let second = names_of(&[
        (10, 5, "a"),
        (11, 10, "b"),
        (12, 10, "c"),
        (12, 5, "c2"),
        (14, 10, "e"),
        (20, 5, "x"),
    ]);
    let before = rows_changed(&store);
    store
        .save_index(
            &index,
            &[VolumeImage {
                checkpoint: checkpoint("c:", 2),
                names: &second,
            }],
            &[],
        )
        .unwrap();
    // 11: delete 2, insert 1. 12: delete 1, insert 2. 13: delete 1.
    // 14: insert 1. Volume d: its name, its checkpoint and its rename
    // under way. The checkpoint of c: and its rename under way, deleted
    // and inserted.
    assert_eq!(rows_changed(&store) - before, 3 + 3 + 1 + 1 + 3 + 3);
    assert_eq!(
        saved_names(&store, "c:"),
        expected_names(&[
            (10, 5, "a"),
            (11, 10, "b"),
            (12, 10, "c"),
            (12, 5, "c2"),
            (14, 10, "e"),
            (20, 5, "x"),
        ])
    );
    assert!(saved_names(&store, "d:").is_empty());
    assert_eq!(store.checkpoints().unwrap(), vec![checkpoint("c:", 2)]);
}

#[test]
fn names_out_of_id_order_are_an_error_and_change_nothing() {
    let index = SearchIndex::default();
    let mut store = Store::in_memory().unwrap();
    let good = names_of(&[(10, 5, "a"), (11, 10, "b")]);
    let save = |store: &mut Store, names: &dyn Fn(&mut NameVisitor<'_>), usn| {
        store.save_index(
            &index,
            &[VolumeImage {
                checkpoint: checkpoint("c:", usn),
                names,
            }],
            &[],
        )
    };

    // With nothing stored for the volume yet.
    let backwards = names_of(&[(12, 5, "c"), (11, 5, "b")]);
    let error = save(&mut store, &backwards, 1).unwrap_err();
    assert!(format!("{error:#}").contains("increasing"), "{error:#}");
    assert!(store.checkpoints().unwrap().is_empty());
    assert!(saved_names(&store, "c:").is_empty());

    // With names stored.
    save(&mut store, &good, 2).unwrap();
    let split = names_of(&[(10, 5, "a"), (11, 10, "b"), (10, 5, "a")]);
    for bad in [&backwards, &split] {
        let error = save(&mut store, bad, 3).unwrap_err();
        assert!(format!("{error:#}").contains("increasing"), "{error:#}");
        assert_eq!(store.checkpoints().unwrap(), vec![checkpoint("c:", 2)]);
        assert_eq!(
            saved_names(&store, "c:"),
            expected_names(&[(10, 5, "a"), (11, 10, "b")])
        );
    }
}

#[test]
fn names_with_the_top_bit_set_are_ordered_as_signed_integers() {
    let index = SearchIndex::default();
    let high = 0xFFFE_0000_0000_0010u64;
    let image = |visit: &mut NameVisitor<'_>| {
        visit(high, 5, "h", true);
        visit(10, 5, "a", true);
    };
    let mut store = Store::in_memory().unwrap();
    for usn in [1, 2] {
        store
            .save_index(
                &index,
                &[VolumeImage {
                    checkpoint: checkpoint("c:", usn),
                    names: &image,
                }],
                &[],
            )
            .unwrap();
    }
    assert_eq!(saved_names(&store, "c:").len(), 2);
}

#[test]
fn a_forgotten_volume_leaves_nothing_but_the_other_volumes() {
    let index = SearchIndex::new(vec![
        entry("C:/a.txt", "a.txt", Some(1), false, 0),
        entry("D:/w", "w", None, true, 0),
        entry("D:/w/b.txt", "b.txt", Some(1), false, 0),
    ]);
    let names = names_of(&[(10, 5, "a")]);
    let mut store = Store::in_memory().unwrap();
    store
        .save_index_with_recovery(
            &index,
            &[
                VolumeImage {
                    checkpoint: checkpoint("c:", 1),
                    names: &names,
                },
                VolumeImage {
                    checkpoint: checkpoint("d:", 1),
                    names: &names,
                },
            ],
            &[("units", "both")],
            &[
                Condition::warning(condition::code::SCAN_ACCESS_DENIED, "denied")
                    .with_path("D:/w/locked"),
            ],
        )
        .unwrap();

    store
        .forget_volume("d:", &["D:\\".to_owned()], &[("units", "c only")])
        .unwrap();
    let paths: Vec<String> = store
        .load_entries()
        .unwrap()
        .into_iter()
        .map(|entry| entry.path)
        .collect();
    assert_eq!(paths, ["C:/a.txt"]);
    assert!(store.recovery().unwrap().is_empty());
    assert_eq!(store.checkpoints().unwrap(), vec![checkpoint("c:", 1)]);
    assert!(saved_names(&store, "d:").is_empty());
    assert_eq!(saved_names(&store, "c:").len(), 1);
    assert_eq!(store.meta("units").unwrap().as_deref(), Some("c only"));
}

/// A save of the whole index that keeps a volume (issue #39) leaves its
/// rows, recovery paths, checkpoint and names as stored, though the
/// index holds none of them, and writes nothing the index holds there,
/// but for what is under a subtree saved as usual. The rest is saved as
/// usual, whether rows are compared or rewritten (the overflow path).
#[test]
fn a_kept_volume_is_left_as_stored_by_a_whole_save() {
    let denied = |path: &str| {
        Condition::warning(condition::code::SCAN_ACCESS_DENIED, "denied").with_path(path)
    };
    let names = names_of(&[(10, 5, "a")]);
    let paths = |store: &Store| -> Vec<String> {
        let mut paths: Vec<String> = store
            .load_entries()
            .unwrap()
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        paths.sort();
        paths
    };
    for doomed_limit in [MAX_DOOMED_KEYS, 0] {
        let mut store = Store::in_memory().unwrap();
        store
            .save_index_with_recovery(
                &SearchIndex::new(vec![
                    entry("C:/a.txt", "a.txt", Some(1), false, 0),
                    entry("C:/gone.txt", "gone.txt", Some(1), false, 0),
                    entry("E:/old.txt", "old.txt", Some(1), false, 0),
                    entry("E:/mnt/stale.txt", "stale.txt", Some(1), false, 0),
                ]),
                &[
                    VolumeImage {
                        checkpoint: checkpoint("c:", 1),
                        names: &names,
                    },
                    VolumeImage {
                        checkpoint: checkpoint("e:", 7),
                        names: &names,
                    },
                ],
                &[],
                &[denied("C:/locked"), denied("E:/locked")],
            )
            .unwrap();

        let index = SearchIndex::new(vec![
            entry("C:/a.txt", "a.txt", Some(2), false, 0),
            entry("C:/b.txt", "b.txt", Some(1), false, 0),
            // Not written: E: is kept as stored.
            entry("E:/new.txt", "new.txt", Some(1), false, 0),
            // Saved as usual: another volume, mounted in a folder of E:.
            entry("E:/mnt/fresh.txt", "fresh.txt", Some(1), false, 0),
        ]);
        store
            .save_index_limited(
                &index,
                &[
                    VolumeImage {
                        checkpoint: checkpoint("c:", 2),
                        names: &names,
                    },
                    // Not written either.
                    VolumeImage {
                        checkpoint: checkpoint("e:", 8),
                        names: &names_of(&[]),
                    },
                ],
                &[],
                &[denied("C:/other"), denied("E:/other")],
                &Kept {
                    roots: &["E:\\".to_owned()],
                    inside: &["E:\\mnt".to_owned()],
                    volumes: &["e:".to_owned()],
                },
                doomed_limit,
            )
            .unwrap();

        assert_eq!(
            paths(&store),
            ["C:/a.txt", "C:/b.txt", "E:/mnt/fresh.txt", "E:/old.txt"],
            "limit {doomed_limit}"
        );
        let size = |path: &str| {
            store
                .load_entries()
                .unwrap()
                .into_iter()
                .find(|entry| entry.path == path)
                .and_then(|entry| entry.size)
        };
        assert_eq!(size("C:/a.txt"), Some(2));
        let recovery: Vec<String> = store
            .recovery()
            .unwrap()
            .into_iter()
            .map(|condition| condition.path.unwrap())
            .collect();
        assert_eq!(recovery, ["C:/other", "E:/locked"]);
        assert_eq!(
            store.checkpoints().unwrap(),
            vec![checkpoint("c:", 2), checkpoint("e:", 7)]
        );
        assert_eq!(saved_names(&store, "e:").len(), 1);
    }
}

#[test]
fn recovery_paths_are_saved_with_the_index_and_follow_its_changes() {
    let denied = |path: &str| {
        Condition::warning(
            condition::code::SCAN_ACCESS_DENIED,
            format!("cannot scan {path}: Access is denied"),
        )
        .with_path(path)
    };
    let mut store = Store::in_memory().unwrap();
    let index = SearchIndex::new(vec![entry("C:/w", "w", None, true, 0)]);
    store
        .save_index_with_recovery(
            &index,
            &[],
            &[],
            &[
                denied("C:/w/private"),
                denied("C:/w/b/locked"),
                denied("C:/w/c"),
                // Not recovery state: no path.
                Condition::warning(condition::code::SCAN_FAILED, "scan failed"),
            ],
        )
        .unwrap();
    let paths = |store: &Store| -> Vec<String> {
        store
            .recovery()
            .unwrap()
            .into_iter()
            .map(|condition| condition.path.unwrap())
            .collect()
    };
    assert_eq!(paths(&store), ["C:/w/b/locked", "C:/w/c", "C:/w/private"]);
    assert_eq!(store.recovery().unwrap()[2], denied("C:/w/private"));

    // A removal takes the recovery paths under it; new ones are added,
    // by path identity. A folder's own entry says nothing about what is
    // in it, so its recovery path stays.
    store
        .apply_checkpointed_with_recovery(
            &[entry("C:/W/Private", "Private", None, true, 0)],
            &["C:/w/b".to_owned()],
            &[],
            &[],
            &Recovery {
                add: &[denied("C:/w/d"), denied("C:/W/C"), denied("C:/w/e.txt")],
                rescanned: &[],
            },
        )
        .unwrap();
    assert_eq!(
        paths(&store),
        ["C:/W/C", "C:/w/d", "C:/w/e.txt", "C:/w/private"]
    );

    // A rescan settles everything under it, a file's entry its own.
    store
        .apply_checkpointed_with_recovery(
            &[entry("C:/w/E.txt", "E.txt", Some(1), false, 0)],
            &[],
            &[],
            &[],
            &Recovery {
                add: &[],
                rescanned: &["C:/W/private".to_owned(), "C:/w/c".to_owned()],
            },
        )
        .unwrap();
    assert_eq!(paths(&store), ["C:/w/d"]);

    // A plain save holds no recovery state.
    store.save_index(&index, &[], &[]).unwrap();
    assert!(store.recovery().unwrap().is_empty());
}

#[test]
fn save_index_removes_notes_that_are_no_longer_given() {
    let index = SearchIndex::default();
    let mut store = Store::in_memory().unwrap();
    store
        .save_index(&index, &[], &[("a", "1"), ("b", "2")])
        .unwrap();
    let before = rows_changed(&store);
    store
        .save_index(&index, &[], &[("a", "1"), ("c", "3")])
        .unwrap();
    // b deleted, c written; a and the store's own notes untouched.
    assert_eq!(rows_changed(&store) - before, 2);
    assert_eq!(store.meta("a").unwrap().as_deref(), Some("1"));
    assert_eq!(store.meta("b").unwrap(), None);
    assert_eq!(store.meta("c").unwrap().as_deref(), Some("3"));
}

struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// A few hundred records drawn from a pool of 600 paths; some get a
/// different size or letter case from one draw to the next.
fn random_index(rng: &mut XorShift) -> SearchIndex {
    let mut index = SearchIndex::default();
    for number in 0..600usize {
        if rng.next().is_multiple_of(2) {
            continue;
        }
        let mut record = file(number, rng.next() % 3);
        if rng.next().is_multiple_of(6) {
            record.path = record.path.to_uppercase();
            record.name = record.name.to_uppercase();
        }
        index.insert(record);
    }
    index
}

#[test]
fn save_index_equals_the_index_after_random_changes() {
    for seed in 1..=5u64 {
        let mut rng = XorShift(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut store = Store::in_memory().unwrap();
        for _ in 0..4 {
            let index = random_index(&mut rng);
            store.save_index(&index, &[], &[]).unwrap();
            assert_eq!(stored_entries(&store), live_entries(&index), "seed {seed}");
            assert_eq!(store.load_index().unwrap().len(), index.len());
        }
    }
}

#[test]
fn too_many_stale_keys_fall_back_to_rewriting_the_table() {
    let first = SearchIndex::new((0..20).map(|n| file(n, 1)).collect());
    let mut second = SearchIndex::new((0..20).map(|n| file(n, 1)).collect());
    for number in 0..3 {
        second.delete_subtree(&file(number, 1).path);
    }
    second.insert(file(5, 2));

    let mut store = Store::in_memory().unwrap();
    store.save_index(&first, &[], &[]).unwrap();
    let before = rows_changed(&store);
    store
        .save_index_limited(&second, &[], &[], &[], &Kept::default(), 2)
        .unwrap();
    // Everything was deleted and 17 records inserted again.
    assert!(rows_changed(&store) - before >= 20 + 17);
    assert_eq!(stored_entries(&store), live_entries(&second));

    // The same change within the limit writes the few rows that differ.
    let mut store = Store::in_memory().unwrap();
    store.save_index(&first, &[], &[]).unwrap();
    let before = rows_changed(&store);
    store
        .save_index_limited(&second, &[], &[], &[], &Kept::default(), 3)
        .unwrap();
    assert!(rows_changed(&store) - before <= 3 + 1 + 2);
    assert_eq!(stored_entries(&store), live_entries(&second));
}
