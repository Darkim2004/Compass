use super::*;

#[test]
fn severities_are_ordered_and_round_trip() {
    assert!(Severity::Info < Severity::Warning);
    assert!(Severity::Warning < Severity::Error);
    assert!(Severity::Error < Severity::Fatal);
    for severity in [
        Severity::Info,
        Severity::Warning,
        Severity::Error,
        Severity::Fatal,
    ] {
        let json = serde_json::to_string(&severity).unwrap();
        assert_eq!(serde_json::from_str::<Severity>(&json).unwrap(), severity);
    }
    assert_eq!(
        serde_json::to_string(&Severity::Warning).unwrap(),
        "\"warning\""
    );
}

#[test]
fn an_unknown_severity_from_a_newer_peer_reads_as_a_warning() {
    let condition: Condition = serde_json::from_str(
        r#"{"severity":"catastrophic","code":"future.thing","message":"m","count":2}"#,
    )
    .unwrap();
    assert_eq!(condition.severity, Severity::Warning);
    assert_eq!(condition.code, "future.thing");
    assert_eq!(condition.count, 2);
}

#[test]
fn path_and_count_are_optional_on_the_wire() {
    let condition: Condition = serde_json::from_str(
        r#"{"severity":"info","code":"scan.journal_unavailable","message":"m"}"#,
    )
    .unwrap();
    assert_eq!(
        condition,
        Condition::info(code::SCAN_JOURNAL_UNAVAILABLE, "m")
    );
    let json = serde_json::to_string(&condition).unwrap();
    assert!(!json.contains("path"), "{json}");

    let with_path = Condition::warning(code::SCAN_ACCESS_DENIED, "m").with_path("C:\\x");
    let json = serde_json::to_string(&with_path).unwrap();
    assert_eq!(serde_json::from_str::<Condition>(&json).unwrap(), with_path);
}

#[test]
fn text_only_warnings_become_legacy_conditions() {
    let legacy = conditions_or_legacy(&[], &["denied".to_owned()]);
    assert_eq!(legacy, vec![Condition::legacy("denied")]);
    assert_eq!(legacy[0].severity, Severity::Warning);
    let typed = vec![Condition::info(code::SCAN_JOURNAL_UNAVAILABLE, "skipped")];
    assert_eq!(conditions_or_legacy(&typed, &["skipped".to_owned()]), typed);
}

#[test]
fn a_reply_from_before_conditions_still_reads_and_new_replies_keep_warnings() {
    let old: crate::Response =
        serde_json::from_str(r#"{"entries":[],"complete":false,"warnings":["denied"]}"#).unwrap();
    assert!(old.conditions.is_empty() && !old.indexing);
    assert_eq!(old.conditions(), vec![Condition::legacy("denied")]);

    let new = crate::Response {
        warnings: vec!["denied".into()],
        conditions: vec![Condition::warning(code::SCAN_ACCESS_DENIED, "denied")],
        ..crate::Response::default()
    };
    let json = serde_json::to_value(&new).unwrap();
    assert_eq!(json["warnings"][0], "denied");
    assert_eq!(json["conditions"][0]["code"], "scan.access_denied");
    assert_eq!(json["conditions"][0]["severity"], "warning");
    let back: crate::Response = serde_json::from_value(json).unwrap();
    assert_eq!(back, new);
}

#[test]
fn every_code_is_in_the_table_of_the_architecture_document() {
    let document = include_str!("../../../../docs/ARCHITECTURE.md");
    let section = document
        .split("### 5.1 Conditions")
        .nth(1)
        .expect("ARCHITECTURE.md has a section 5.1 Conditions");
    for code in code::ALL {
        assert!(
            section.contains(&format!("| `{code}` |")),
            "{code} is missing from the table of ARCHITECTURE.md §5.1"
        );
    }
}

#[test]
fn codes_are_lowercase_dotted_and_unique() {
    let mut seen = std::collections::BTreeSet::new();
    for code in code::ALL {
        assert!(seen.insert(*code), "{code} is listed twice");
        assert!(
            code.chars()
                .all(|c| c.is_ascii_lowercase() || c == '.' || c == '_'),
            "{code}"
        );
        assert!(*code == code::LEGACY || code.contains('.'), "{code}");
    }
}
