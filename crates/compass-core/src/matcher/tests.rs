use super::*;

fn fuzzy(query: &str, max_edits: usize, case_sensitive: bool) -> FuzzyMatcher {
    FuzzyMatcher::new(query, max_edits, case_sensitive)
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn text(&mut self, alphabet: &[char], longest: usize) -> String {
        let length = (self.next() % (longest as u64 + 1)) as usize;
        (0..length)
            .map(|_| alphabet[(self.next() % alphabet.len() as u64) as usize])
            .collect()
    }
}

#[test]
fn the_bit_parallel_distance_equals_the_table_distance() {
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let alphabets: [&[char]; 3] = [
        &['a', 'b'],
        &['a', 'b', 'c', 'd', '.'],
        &['a', 'b', '\u{e9}', '\u{732b}', 'z'],
    ];
    for round in 0..30_000 {
        let alphabet = alphabets[round % alphabets.len()];
        let longest = if round % 10 == 0 { 64 } else { 12 };
        let mut pattern = random.text(alphabet, longest);
        if pattern.is_empty() {
            pattern.push('a');
        }
        let target = random.text(alphabet, longest + 6);
        let matcher = fuzzy(&pattern, usize::MAX / 2, true);
        let masks = target.chars().map(|character| matcher.mask(character));
        assert_eq!(
            matcher.word_distance(masks),
            strsim::osa_distance(&pattern, &target),
            "{pattern:?} against {target:?}"
        );
    }
}

#[test]
fn fuzzy_distances_cover_each_kind_of_edit_and_the_budget() {
    let matcher = fuzzy("notepad", 2, false);
    assert_eq!(matcher.distance("notepad.exe"), Some(0));
    assert_eq!(matcher.distance("NOTEPAD.EXE"), Some(0));
    assert_eq!(matcher.distance("notpad.exe"), Some(1));
    assert_eq!(matcher.distance("notepadd.exe"), Some(1));
    assert_eq!(matcher.distance("notepid.exe"), Some(1));
    assert_eq!(matcher.distance("ntoepad.exe"), Some(1));
    assert_eq!(matcher.distance("ntoepda"), Some(2));
    assert_eq!(matcher.distance("ntoepdaa"), None);
    assert_eq!(matcher.distance("note"), None);
    assert_eq!(matcher.distance("notepad-plus-plus.exe"), None);
    assert_eq!(matcher.distance("notepad.tar.gz"), None);
    assert_eq!(
        fuzzy("notepad.exe", 1, false).distance("notepad.exe"),
        Some(0)
    );
    assert_eq!(
        fuzzy("notepad.exe", 1, false).distance("notepad.ex"),
        Some(1)
    );
    assert_eq!(fuzzy("Notepad", 0, true).distance("notepad.exe"), None);
    assert_eq!(fuzzy("Notepad", 1, true).distance("notepad.exe"), Some(1));
}

#[test]
fn fuzzy_folds_other_scripts_and_handles_patterns_longer_than_a_word() {
    let matcher = fuzzy("\u{c5}ngstr\u{f6}m", 1, false);
    assert_eq!(matcher.distance("\u{e5}ngstr\u{d6}m.txt"), Some(0));
    assert_eq!(matcher.distance("angstr\u{f6}m.txt"), Some(1));
    assert_eq!(matcher.distance("angstrom.txt"), None);
    assert_eq!(
        fuzzy("\u{39f}\u{394}\u{39f}\u{3a3}", 0, false).distance("\u{3bf}\u{3b4}\u{3bf}\u{3c2}"),
        Some(0)
    );

    let long = "abcdefghij".repeat(7);
    let matcher = fuzzy(&long, 2, false);
    assert_eq!(matcher.distance(&long.to_uppercase()), Some(0));
    let mut changed = long.clone();
    changed.replace_range(30..31, "X");
    changed.push('y');
    assert_eq!(matcher.distance(&changed), Some(2));
    changed.push('y');
    assert_eq!(matcher.distance(&changed), None);
    let word = "abcdefgh".repeat(8);
    let matcher = fuzzy(&word, 1, true);
    assert_eq!(matcher.distance(&word), Some(0));
    assert_eq!(matcher.distance(&word[1..]), Some(1));
}

#[test]
fn stems_and_extensions_follow_the_standard_library() {
    use std::path::Path;
    for name in [
        "a.txt",
        "a",
        ".gitignore",
        ".a.b",
        "a.",
        "a.b.c",
        "..",
        "...",
        "a..b",
        ".",
        "",
    ] {
        let path = Path::new(name);
        let stem = path.file_stem().and_then(|stem| stem.to_str());
        assert_eq!(stem_of(name), stem.unwrap_or(name), "stem of {name:?}");
        let extension = path.extension().and_then(|extension| extension.to_str());
        assert_eq!(
            extension_of(name),
            extension.unwrap_or_default(),
            "extension of {name:?}"
        );
    }
}

#[test]
fn folded_substrings_match_without_regard_to_case() {
    let mut scratch = String::new();
    assert!(contains_folded("ReadMe.TXT", "me.t", &mut scratch));
    assert!(contains_folded("ReadMe.TXT", "", &mut scratch));
    assert!(!contains_folded("ReadMe.TXT", "readme.txt2", &mut scratch));
    assert!(!contains_folded("ReadMe.TXT", "\u{e9}", &mut scratch));
    assert!(contains_folded(
        "\u{c5}ngstr\u{d6}m",
        "str\u{f6}",
        &mut scratch
    ));
    assert!(contains_folded(
        "\u{39f}\u{394}\u{39f}\u{3a3}",
        "\u{3b4}\u{3bf}\u{3c3}",
        &mut scratch
    ));
}

fn grams(text: &str) -> Vec<u64> {
    trigram_keys(&fold(text))
}

fn literal(text: &str) -> Required {
    Required::literal(text)
}

#[test]
fn wildcard_patterns_require_their_literal_runs() {
    assert_eq!(glob_requirements("*.dll").grams, grams(".dll"));
    assert_eq!(glob_requirements("*.DLL").grams, grams(".dll"));
    let mut both = grams("foo");
    both.extend(grams("bar.rs"));
    both.sort_unstable();
    assert_eq!(glob_requirements("foo*bar.rs").grams, both);
    assert_eq!(glob_requirements("foo?[ab]c*x[!]]yz.rs").grams, {
        let mut expected = grams("foo");
        expected.extend(grams("yz.rs"));
        expected.sort_unstable();
        expected
    });
    assert!(glob_requirements("a*b?c[d]ef").grams.is_empty());
    assert!(glob_requirements("*").is_unconstrained());
    assert!(glob_requirements("**").is_unconstrained());
}

#[test]
fn alternatives_require_one_branch_each() {
    let required = glob_requirements("report*.{pdf,docx}");
    assert_eq!(required.grams, grams("report"));
    assert_eq!(required.any_of, vec![vec![literal("pdf"), literal("docx")]]);
    assert!(glob_requirements("*.{c,cpp}").is_unconstrained());
    assert!(glob_requirements("{abc,}").is_unconstrained());
    let nested = glob_requirements("{abc{def,ghi},jkl}");
    assert_eq!(nested.any_of.len(), 1);
    assert_eq!(nested.any_of[0].len(), 2);
    assert_eq!(nested.any_of[0][0].grams, grams("abc"));
    assert_eq!(
        nested.any_of[0][0].any_of,
        vec![vec![literal("def"), literal("ghi")]]
    );
    assert_eq!(nested.any_of[0][1], literal("jkl"));
    assert_eq!(glob_requirements("a,bc*").grams, grams("a,bc"));
}

#[test]
fn patterns_this_cannot_read_require_nothing() {
    assert!(glob_requirements("abc\\*def").is_unconstrained());
    assert!(glob_requirements("abc[def").is_unconstrained());
    assert!(glob_requirements("abc{def").is_unconstrained());
    assert!(glob_requirements("abc}def").grams == grams("abc}def"));
}

#[test]
fn a_pattern_anchors_only_the_literal_characters_it_starts_or_ends_with() {
    let anchors = |pattern: &str| glob_requirements(pattern).anchors;
    assert_eq!(anchors("*.p"), vec![last_key('p')]);
    assert_eq!(anchors("*."), vec![last_key('.')]);
    assert_eq!(anchors("r*"), vec![first_key('r')]);
    assert_eq!(anchors("Rep*.PDF"), vec![first_key('r'), last_key('f')]);
    assert_eq!(anchors("a"), vec![first_key('a'), last_key('a')]);
    for pattern in [
        "*", "**", "?a?", "*[ab]", "[ab]*", "*.{c,h}", "{a,b}*", "**/", "*:/", "/*", "*]", "}*",
        "*,", "a\\*",
    ] {
        assert!(anchors(pattern).is_empty(), "{pattern}");
    }
    assert_eq!(
        anchors("*\u{130}"),
        vec![last_key('\u{307}')],
        "the last scalar of the folded character"
    );
    assert_eq!(anchors("\u{130}*"), vec![first_key('i')]);
    assert_eq!(anchors("x{a,b}y"), vec![first_key('x'), last_key('y')]);
    assert!(glob_requirements("{abc,cde}x").any_of[0]
        .iter()
        .all(|branch| branch.anchors.is_empty()));
}

#[test]
fn extensions_require_their_dotted_text_when_long_enough() {
    let required = Required::extensions(&["dll".into(), "exe".into()]);
    assert_eq!(
        required.any_of,
        vec![vec![literal(".dll"), literal(".exe")]]
    );
    assert!(Required::extensions(&["dll".into(), "c".into()]).is_unconstrained());
    assert!(Required::extensions(&[]).is_unconstrained());
    assert_eq!(
        Required::extensions(&["rs".into()]).any_of,
        vec![vec![literal(".rs")]]
    );
}

fn several(query: &str) -> SearchRequest {
    SearchRequest {
        query: Some(query.into()),
        multi_word: true,
        fuzzy: true,
        rank: true,
        ..Default::default()
    }
}

fn words_of(request: &SearchRequest) -> NameMatcher {
    let (matcher, _) = NameMatcher::compile(request).unwrap();
    assert!(matcher.words().is_some(), "{request:?}");
    matcher
}

fn words_distance(request: &SearchRequest, name: &str) -> Option<usize> {
    words_of(request).distance(name, &mut String::new())
}

#[test]
fn several_words_apply_only_to_plain_text_with_two_words_or_more() {
    let compiled = |request: SearchRequest| NameMatcher::compile(&request).unwrap().0;
    assert!(compiled(several("report q3")).words().is_some());
    assert!(compiled(several("  report\tq3 ")).words().is_some());
    assert!(matches!(
        compiled(several("report")),
        NameMatcher::Tolerant { .. }
    ));
    assert!(matches!(
        compiled(several("report ")),
        NameMatcher::Tolerant { ref query, .. } if query == "report "
    ));
    assert!(matches!(
        compiled(SearchRequest {
            exact: true,
            fuzzy: false,
            ..several("report q3")
        }),
        NameMatcher::Exact { .. }
    ));
    assert!(matches!(
        compiled(several("report *.pdf")),
        NameMatcher::Glob { .. }
    ));
    assert!(matches!(
        compiled(SearchRequest {
            multi_word: false,
            ..several("report q3")
        }),
        NameMatcher::Tolerant { .. }
    ));
    let (_, required) = NameMatcher::compile(&several("Report q3 rep")).unwrap();
    let mut expected = grams("report");
    expected.extend(grams("rep"));
    expected.sort_unstable();
    expected.dedup();
    assert_eq!(required.grams, expected);
}

#[test]
fn each_word_matches_on_its_own_in_any_order() {
    let request = several("q3 report");
    assert_eq!(words_distance(&request, "Annual Report Q3.pdf"), Some(0));
    assert_eq!(words_distance(&request, "q3report.txt"), Some(0));
    assert_eq!(words_distance(&request, "Report Q4.pdf"), None);
    assert_eq!(
        words_distance(&several("pdf report"), "report.pdf"),
        Some(0)
    );
    assert_eq!(
        words_distance(&several("contrl panel"), "Control Panel.lnk"),
        Some(1)
    );
    assert_eq!(
        words_distance(&several("xontrol panel"), "Control Panel.lnk"),
        Some(1)
    );
    assert_eq!(
        words_distance(&several("blocco ntoe"), "Blocco note.lnk"),
        Some(1)
    );
    assert_eq!(
        words_distance(&several("panelx control"), "Control Panel.lnk"),
        Some(1)
    );
    assert_eq!(
        words_distance(&several("ontrl panel"), "Control Panel.lnk"),
        None,
        "a typo is tolerated only from a word start"
    );
    assert_eq!(
        words_distance(&several("contrl panle"), "controlPanel.exe"),
        Some(2)
    );
    assert_eq!(
        words_distance(&several("rx q3"), "Report Q3.pdf"),
        None,
        "words under three characters match only literally"
    );
    assert_eq!(words_distance(&several("pfd report"), "report.pdf"), None);
    assert_eq!(
        words_distance(&several("repotr.pdf q3"), "Q3 report.pdf"),
        Some(1)
    );
}

#[test]
fn the_budget_is_per_word_and_bounded_by_the_word() {
    let with = |query: &str, max_edits: Option<usize>| SearchRequest {
        max_edits,
        ..several(query)
    };
    assert_eq!(
        words_distance(&with("contrl panle", Some(1)), "Control Panel.lnk"),
        Some(2)
    );
    assert_eq!(
        words_distance(&with("contrl panle", Some(0)), "Control Panel.lnk"),
        None
    );
    let (matcher, _) = NameMatcher::compile(&with("contrl panle", Some(0))).unwrap();
    assert!(!matcher.words().unwrap().any_fuzzy);
    let loose = words_of(&with("abc xyz", Some(usize::MAX)));
    assert_eq!(loose.distance("q.txt", &mut String::new()), Some(6));
    assert_eq!(loose.distance(".txt", &mut String::new()), Some(6));
    assert!(
        !words_of(&SearchRequest {
            fuzzy: false,
            ..several("contrl panle")
        })
        .words()
        .unwrap()
        .any_fuzzy
    );
}

#[test]
fn words_fold_like_the_rest_and_long_folded_words_match_literally() {
    assert_eq!(
        words_distance(&several("\u{307} report"), "\u{130} report.txt"),
        Some(0)
    );
    assert_eq!(
        words_distance(&several("\u{3c2} report"), "\u{3a3} Report.txt"),
        Some(0)
    );
    let long = "\u{130}".repeat(33);
    let matcher = words_of(&several(&format!("{long} report")));
    let words = matcher.words().unwrap();
    assert!(!words.words[0].is_fuzzy());
    assert!(words.words[1].is_fuzzy());
    assert_eq!(
        matcher.distance(&format!("{long} report.txt"), &mut String::new()),
        Some(0)
    );
    let case = SearchRequest {
        case_sensitive: true,
        ..several("Report Q3")
    };
    assert_eq!(words_distance(&case, "Report Q3.txt"), Some(0));
    assert_eq!(words_distance(&case, "report q3.txt"), None);
}

#[test]
fn a_long_query_matches_its_words_in_any_order() {
    let words: Vec<String> = (0..70).map(|i| format!("w{i}x")).collect();
    let name = words.join("_");
    let reversed: Vec<&str> = words.iter().rev().map(String::as_str).collect();
    let request = SearchRequest {
        fuzzy: false,
        ..several(&reversed.join(" "))
    };
    assert_eq!(words_distance(&request, &name), Some(0));
    assert_eq!(words_distance(&request, &name.replace("w42x", "w42")), None);
}

fn oracle_prefix_distance(pattern: &str, budget: usize, target: &str) -> Option<usize> {
    let pattern = fold(pattern);
    let mut best = None;
    for start in std::iter::once(0).chain(word_starts(target)) {
        let rest: Vec<char> = fold_chars(&target[start..]).collect();
        for end in 1..=rest.len() {
            let prefix: String = rest[..end].iter().collect();
            let distance = strsim::osa_distance(&pattern, &prefix);
            best = Some(best.map_or(distance, |best: usize| best.min(distance)));
        }
    }
    let best = best?;
    (best <= budget.min(pattern.chars().count())).then_some(best)
}

#[test]
fn a_prefix_distance_equals_an_osa_matrix_over_every_start_and_prefix() {
    let mut random = Random(0x2545_F491_4F6C_DD1D);
    let alphabets: [&[char]; 3] = [
        &['a', 'b', 'c', ' ', 'A', 'B'],
        &['a', 'b', 'c', 'd', '_', 'D', '1'],
        &['a', 'b', '\u{e9}', '\u{c9}', '\u{130}', ' ', 'z'],
    ];
    let mut matched = 0;
    for round in 0..20_000 {
        let alphabet = alphabets[round % alphabets.len()];
        let mut pattern: String = random
            .text(alphabet, 7)
            .chars()
            .filter(|character| character.is_alphanumeric())
            .collect();
        while pattern.chars().count() < 3 {
            pattern.push('a');
        }
        let target = random.text(alphabet, 16);
        let budget = 1 + (random.next() % 3) as usize;
        let Some(matcher) = fuzzy(&pattern, budget, false).for_prefixes() else {
            continue;
        };
        let expected = oracle_prefix_distance(&pattern, budget, &target);
        assert_eq!(
            matcher.prefix_distance(&target),
            expected,
            "{pattern:?} ({budget}) against {target:?}"
        );
        matched += usize::from(expected.is_some());
    }
    assert!(matched > 2_000);
    let matcher = fuzzy("contrl", 2, false).for_prefixes().unwrap();
    assert_eq!(matcher.prefix_distance("control"), Some(1));
    assert_eq!(matcher.prefix_distance("my control"), Some(1));
    assert_eq!(matcher.prefix_distance("mycontrol"), None);
    assert_eq!(matcher.prefix_distance("myControl"), Some(1));
    assert_eq!(matcher.prefix_distance("cotnrol"), Some(2));
    assert_eq!(matcher.prefix_distance(""), None);
}

#[test]
fn the_prefix_screen_admits_every_prefix_match() {
    let mut random = Random(0x9E37_79B9_7F4A_7C15 ^ 0xABCD);
    let alphabet = ['a', 'b', 'c', 'd', 'e', ' ', '-', 'B', '\u{e9}', '.'];
    let mut admitted = 0;
    for _ in 0..20_000 {
        let mut pattern: String = random
            .text(&alphabet, 8)
            .chars()
            .filter(|character| character.is_alphanumeric())
            .collect();
        while pattern.chars().count() < 3 {
            pattern.push('e');
        }
        let budget = 1 + (random.next() % 2) as usize;
        let Some(matcher) = fuzzy(&pattern, budget, false).for_prefixes() else {
            continue;
        };
        let screen = matcher.prefix_filter().unwrap();
        let name = random.text(&alphabet, 20);
        if matcher.prefix_distance(&name).is_some() {
            admitted += 1;
            assert!(
                screen.admits(stem_signature(&fold(&name))),
                "{pattern:?} ({budget}) in {name:?}"
            );
        }
    }
    assert!(admitted > 1_000);
}

#[test]
fn initials_take_the_starts_of_two_or_more_words_in_order() {
    use Initials::{Alone, Continued};
    let turkish = crate::fold("İK");
    for (name, query, found) in [
        ("Visual Studio Code", "vsc", Some(Alone)),
        ("Visual Studio Code", "vc", Some(Alone)),
        ("VisualStudioCode", "vsc", Some(Alone)),
        ("Python 3.14", "p3", Some(Alone)),
        ("İstanbul Kart", turkish.as_str(), Some(Alone)),
        ("Visual Studio Code", "vscode", Some(Continued)),
        ("Visual Studio Code", "scode", Some(Continued)),
        ("Visual Studio Code", "vstudio", Some(Continued)),
        ("Google Chrome", "gchr", Some(Continued)),
        ("Éditeur Photo", "éph", Some(Continued)),
        // The longest first chunk leaves no word for the last letter.
        ("Ab Bc", "abc", Some(Continued)),
        // A split of single letters comes after a continued one and wins.
        ("Abacus Cat Atlas Bee Car", "abc", Some(Alone)),
        ("Visual Studio Code", "visu", None),
        ("Visual Studio Code", "code", None),
        ("Visual Studio Code", "csv", None),
        ("Visual Studio Code", "vsx", None),
        ("VisualStudio Code", "visualss", None),
        ("Visual Studio Code", "v-s", None),
        ("Visual Studio Code", "v s", None),
        ("Google Chrome", "g", None),
        ("Google Chrome", "", None),
        ("Ab", "abababab", None),
    ] {
        assert_eq!(
            matches_initials(name, query, false),
            found,
            "{name} {query}"
        );
    }
    assert_eq!(matches_initials("Google Chrome", "GC", true), Some(Alone));
    assert_eq!(matches_initials("Google Chrome", "gc", true), None);
}
