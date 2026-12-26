use std::path::Path as FsPath;

use super::*;

pub(crate) fn folded(entries: Vec<Entry>) -> SearchIndex {
    let mut index = SearchIndex::with_rule(PathRule::Folded);
    index.extend(entries);
    index.shrink_to_fit();
    index
}

pub(crate) fn exact(paths: &[&str]) -> SearchIndex {
    let mut index = SearchIndex::with_rule(PathRule::Exact);
    index.extend(paths.iter().map(|path| slashed(path)));
    index
}

pub(crate) fn slashed(path: &str) -> Entry {
    let name = path.rsplit('/').next().unwrap();
    entry(path, name, Some(1), false, 0)
}

pub(crate) fn entry(
    path: &str,
    name: &str,
    size: Option<u64>,
    is_dir: bool,
    attributes: u32,
) -> Entry {
    Entry {
        path: path.to_owned(),
        name: name.to_owned(),
        size,
        created: Some(1_735_689_600),
        modified: Some(1_735_689_600),
        is_dir,
        attributes,
        access: Default::default(),
        inode: 0,
        linked: false,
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
    let index = folded(vec![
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
    folded(
        names
            .iter()
            .enumerate()
            .map(|(number, name)| {
                entry(
                    &format!("C:\\files\\{number}\\{name}"),
                    name,
                    Some(1),
                    false,
                    0,
                )
            })
            .collect(),
    )
}

fn found(index: &SearchIndex, request: &SearchRequest) -> Vec<String> {
    index
        .search(request)
        .unwrap()
        .into_iter()
        .map(|entry| entry.name)
        .collect()
}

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
    let mut index = folded(vec![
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
    let mut index = folded(vec![root, descendant, sibling.clone()]);

    index.delete_subtree("c:\\work\\");

    assert_eq!(index.active_entries().count(), 1);
    assert_eq!(index.active_entries().next(), Some(sibling));
}

#[test]
fn index_len_counts_live_records_only() {
    let mut index = folded(vec![
        entry("/a/x", "x", Some(1), false, 0),
        entry("/a/y", "y", Some(1), false, 0),
    ]);
    index.apply_changes(vec![entry("/A/X", "X", Some(2), false, 0)], &[]);
    assert_eq!(index.len(), 2);
    index.delete_subtree("/a");
    assert!(index.is_empty());
}
