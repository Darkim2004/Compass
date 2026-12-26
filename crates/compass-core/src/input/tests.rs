use super::*;

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[test]
fn kinds_take_aliases_and_categories_in_any_case() {
    let plain = |kind| Kind {
        kind,
        category: None,
    };
    assert_eq!(parse_kind("file").unwrap(), plain("file"));
    assert_eq!(parse_kind("dir").unwrap(), plain("dir"));
    assert_eq!(parse_kind("Folder").unwrap(), plain("dir"));
    assert_eq!(parse_kind(" ANY ").unwrap(), plain("any"));
    for category in Category::ALL {
        let kind = parse_kind(&category.name().to_uppercase()).unwrap();
        assert_eq!(kind.kind, "file", "a category means files only");
        assert_eq!(kind.category, Some(category));
    }
    let error = parse_kind("pdf").unwrap_err().to_string();
    assert!(
        error.contains("'pdf'") && error.contains("image"),
        "{error}"
    );
    assert!(parse_kind("").is_err());
}

#[test]
fn categories_are_lowercase_bare_and_distinct() {
    let mut seen = std::collections::HashMap::new();
    for category in Category::ALL {
        for extension in category.extensions() {
            assert_eq!(*extension, extension.to_lowercase());
            assert!(!extension.starts_with('.') && !extension.is_empty());
            if let Some(other) = seen.insert(*extension, category) {
                panic!("{extension} is in both {other:?} and {category:?}");
            }
        }
    }
    assert_eq!(Category::App.extensions(), rank::APPLICATIONS);
    assert!(Category::Code.contains("ts") && !Category::Video.contains("ts"));
}

#[test]
fn a_category_intersects_the_explicit_extensions() {
    let image = Some(Category::Image);
    let Extensions::Filter {
        extensions: all,
        excluded,
    } = extensions(image, &[])
    else {
        panic!("a category alone is never disjoint");
    };
    assert_eq!(all, Category::Image.extensions());
    assert!(excluded.is_empty());
    let explicit = strings(&[".PNG", "pdf", "jpg"]);
    let result = extensions(image, &explicit);
    assert_eq!(
        result,
        Extensions::Filter {
            extensions: strings(&[".PNG", "jpg"]),
            excluded: strings(&["pdf"]),
        }
    );
    let note = result.condition(image, &explicit).unwrap();
    assert_eq!(note.code, code::QUERY_EXTENSIONS_EXCLUDED);
    assert_eq!(note.severity, crate::Severity::Info);
    assert_eq!(
        note.message,
        "The type pdf is not in the image category and is left out."
    );
    let explicit = strings(&["pdf", ".md"]);
    assert_eq!(extensions(image, &explicit), Extensions::Disjoint);
    assert_eq!(
        Extensions::Disjoint
            .condition(image, &explicit)
            .unwrap()
            .message,
        "None of the types pdf, md is in the image category, so nothing can match."
    );
    assert_eq!(
        Extensions::Disjoint
            .condition(image, &strings(&["pdf"]))
            .unwrap()
            .message,
        "The type pdf is not in the image category, so nothing can match."
    );
    let result = extensions(None, &explicit);
    assert_eq!(
        result,
        Extensions::Filter {
            extensions: explicit.clone(),
            excluded: Vec::new(),
        }
    );
    assert_eq!(result.condition(None, &explicit), None);
    assert_eq!(
        extensions(image, &strings(&["png"])).condition(image, &[]),
        None
    );
}

#[test]
fn relative_dates_become_local_calendar_days() {
    let today = NaiveDate::from_ymd_opt(2026, 3, 31).unwrap();
    let resolve = |value| resolve_date(value, today).unwrap();
    assert_eq!(resolve("today"), "=2026-03-31");
    assert_eq!(resolve("Yesterday"), "=2026-03-30");
    assert_eq!(resolve("1d"), ">=2026-03-31");
    assert_eq!(resolve("7d"), ">=2026-03-25");
    assert_eq!(resolve("31d"), ">=2026-03-01");
    assert_eq!(resolve("2w"), ">=2026-03-18");
    assert_eq!(resolve("1m"), ">=2026-02-28");
    assert_eq!(resolve("3M"), ">=2025-12-31");
    let leap = NaiveDate::from_ymd_opt(2024, 2, 29).unwrap();
    assert_eq!(resolve_date("12m", leap).unwrap(), ">=2023-02-28");
    for value in [
        "2026-01-15",
        ">=2026-01-15",
        "<7d",
        "d",
        "7x",
        "7 d",
        "-1d",
        "",
    ] {
        assert_eq!(resolve(value), value, "{value:?}");
    }
    assert!(resolve_date("0d", today).is_err());
    assert!(resolve_date("99999999999d", today).is_err());
    assert!(resolve_date("4000000m", today).is_err());
}

#[test]
fn every_resolved_date_passes_the_core_validation() {
    let today = NaiveDate::from_ymd_opt(2026, 11, 19).unwrap();
    let index = crate::SearchIndex::new(Vec::new());
    for value in ["today", "yesterday", "1d", "7d", "2w", "3m", "12m"] {
        let request = SearchRequest {
            modified: Some(resolve_date(value, today).unwrap()),
            ..SearchRequest::default()
        };
        index
            .search(&request)
            .unwrap_or_else(|error| panic!("{value}: {error:#}"));
    }
}

#[test]
fn a_leading_tilde_is_the_home_folder() {
    assert_eq!(expand_home("~", Some("/")).unwrap(), "/");
    assert_eq!(expand_home("~", Some("/home/a")).unwrap(), "/home/a");
    assert_eq!(expand_home("~/x", Some("/home/a")).unwrap(), "/home/a/x");
    assert_eq!(expand_home("~/x", Some("/home/a/")).unwrap(), "/home/a/x");
    for path in ["~x", "C:\\a\\~", ".\\~", "/a/~", "", "D:\\Work"] {
        assert_eq!(expand_home(path, Some("/home/a")).unwrap(), path);
        assert_eq!(expand_home(path, None).unwrap(), path);
    }
    assert!(expand_home("~/x", None).is_err());
    assert!(expand_home("~", Some("")).is_err());
}

#[cfg(windows)]
#[test]
fn a_backslash_ends_the_tilde_and_the_profile_folder() {
    let expand = |path, home| expand_home(path, Some(home)).unwrap();
    assert_eq!(
        expand("~\\Documents", "C:\\Users\\A"),
        "C:\\Users\\A\\Documents"
    );
    assert_eq!(
        expand("~/Documents", "C:\\Users\\A"),
        "C:\\Users\\A/Documents"
    );
    assert_eq!(expand("~\\x", "C:\\Users\\A\\"), "C:\\Users\\A\\x");
    assert!(expand_home("~\\x", None).is_err());
}

#[cfg(not(windows))]
#[test]
fn a_backslash_is_part_of_a_name() {
    assert_eq!(expand_home("~\\x", Some("/home/a")).unwrap(), "~\\x");
    assert_eq!(
        expand_home("~/x", Some("/home/a\\")).unwrap(),
        "/home/a\\/x"
    );
}

#[test]
fn default_fuzzy_needs_ranked_plain_text() {
    let ranked = |query: Option<&str>| SearchRequest {
        query: query.map(str::to_owned),
        rank: true,
        ..SearchRequest::default()
    };
    assert!(fuzzy_by_default(&ranked(Some("report"))));
    assert!(fuzzy_by_default(&ranked(Some("ab"))));
    for query in [None, Some(""), Some("*.pdf"), Some("rep?rt"), Some("[ab]")] {
        assert!(!fuzzy_by_default(&ranked(query)), "{query:?}");
    }
    let exact = SearchRequest {
        exact: true,
        ..ranked(Some("report"))
    };
    assert!(!fuzzy_by_default(&exact));
    let unranked = SearchRequest {
        rank: false,
        ..ranked(Some("report"))
    };
    assert!(!fuzzy_by_default(&unranked));
    let index = crate::SearchIndex::new(Vec::new());
    for query in ["report", "ab", "a b", "caf\u{e9}", ":)"] {
        let mut request = ranked(Some(query));
        request.fuzzy = fuzzy_by_default(&request);
        assert!(request.fuzzy);
        index.search(&request).unwrap();
    }
}
