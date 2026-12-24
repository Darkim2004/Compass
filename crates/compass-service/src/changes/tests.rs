use super::*;

fn readable(path: &str) -> Cleared {
    Cleared::Readable {
        code: code::SCAN_ACCESS_DENIED.into(),
        path: path.into(),
    }
}

fn denied(path: &str) -> Condition {
    Condition::warning(
        code::SCAN_ACCESS_DENIED,
        format!("cannot scan {path}: Access is denied"),
    )
    .with_path(path)
}

fn summary(path: &str, first: &str, count: u32) -> Condition {
    let message = match count {
        1 => first.to_owned(),
        count => format!("{first} (and {} more)", count - 1),
    };
    Condition::warning(code::SCAN_ACCESS_DENIED, message)
        .with_path(path)
        .with_count(count)
}

fn on(unit: &str, conditions: &[Condition]) -> Vec<Tracked> {
    conditions
        .iter()
        .map(|condition| Tracked::of_unit(unit, condition.clone()))
        .collect()
}

fn evidence_from<'a>(read: &'a [Tracked]) -> Evidence<'a> {
    Evidence {
        vouched: &|owner| owner.is_some(),
        read,
        observed: &|_, _| true,
    }
}

#[test]
fn a_summary_that_only_grows_keeps_its_first_warning_as_its_reason() {
    let first = "cannot read D:\\root\\1\\A: Access is denied";
    let one = summary("D:\\root", first, 1);
    let two = summary("D:\\root", first, 2);
    assert!(alike(&one, &two));
    let other = summary(
        "D:\\root",
        "cannot read D:\\root\\1\\B: Access is denied",
        3,
    );
    assert!(!alike(&two, &other));
}

#[test]
fn a_counted_message_is_alike_whatever_its_count() {
    let counted = |format: &Counted, code: &str, count: usize| {
        Condition::warning(code, format.message(count, "E:\\"))
            .with_path("E:\\")
            .with_count(count as u32)
    };
    for (format, code) in [
        (&UNPLACEABLE, code::JOURNAL_UNPLACEABLE),
        (&JOURNAL_NON_UNICODE, code::SCAN_NON_UNICODE),
        (&SCAN_NON_UNICODE, code::SCAN_NON_UNICODE),
        (&METADATA_UNAVAILABLE, code::SCAN_FAILED),
    ] {
        let three = counted(format, code, 3);
        let five = counted(format, code, 5);
        assert!(alike(&three, &five), "{}", three.message);
        let elsewhere = Condition {
            message: format.message(5, "F:\\"),
            ..five.clone()
        };
        assert!(!alike(&three, &elsewhere), "{}", elsewhere.message);
    }
}

#[test]
fn a_plain_message_is_compared_as_it_is_whatever_digits_it_holds() {
    let plain = |message: &str, count: u32| {
        Condition::warning(code::SCAN_FAILED, message)
            .with_path("E:\\2")
            .with_count(count)
    };
    assert!(!alike(
        &plain("cannot read E:\\2\\x", 2),
        &plain("cannot read E:\\3\\x", 3)
    ));
    assert!(alike(
        &plain("cannot read E:\\2\\x", 2),
        &plain("cannot read E:\\2\\x", 2)
    ));
}

#[test]
fn only_conditions_beyond_the_ones_before_appear() {
    let same = Condition::info(code::SCAN_NON_UNICODE, "skipped a name").with_path("E:\\x");
    let before = on("e:/", &[same.clone(), same.clone()]);
    let after = on("e:/", &[same.clone(), same.clone(), same.clone()]);
    let changed = diff(before.clone(), &after);
    assert_eq!(changed.appeared, std::slice::from_ref(&same));
    assert!(changed.gone.is_empty());

    let changed = diff(before, &on("e:/", std::slice::from_ref(&same)));
    assert!(changed.appeared.is_empty());
    assert!(changed.gone.is_empty());
}

#[test]
fn a_key_is_gone_only_when_nothing_of_it_is_left() {
    let before = on("e:/", &[denied("E:\\a"), denied("E:\\b")]);
    let changed = diff(before, &on("e:/", &[denied("E:\\a")]));
    assert!(changed.appeared.is_empty());
    let gone: Vec<&Condition> = changed.gone.iter().map(|gone| &gone.condition).collect();
    assert_eq!(gone, [&denied("E:\\b")]);
}

#[test]
fn a_blocking_condition_covers_its_path_and_what_is_under_it_only() {
    let read = on("/mnt/e", &[denied("/mnt/e/a")]);
    let gone = on(
        "/mnt/e",
        &[
            denied("/mnt/e/ab"),
            denied("/mnt/e/a/b"),
            Condition::warning(code::SCAN_FAILED, "busy").with_path("/mnt/e/a"),
        ],
    );
    let cleared = settled(gone, &evidence_from(&read));
    assert_eq!(cleared, [readable("/mnt/e/ab")]);

    let root = on("/mnt/e", &[denied("/mnt/e")]);
    assert!(settled(on("/mnt/e", &[denied("/mnt/e/x")]), &evidence_from(&root)).is_empty());
}

#[test]
fn a_failure_without_a_path_covers_its_unit_and_no_other() {
    let failed = Condition::warning(code::SCAN_FAILED, "scan failed: gone");
    let read = on("e:/", &[failed]);
    let gone: Vec<Tracked> = on("e:/", &[denied("E:\\x")])
        .into_iter()
        .chain(on("f:/", &[denied("F:\\x")]))
        .collect();
    let cleared = settled(gone, &evidence_from(&read));
    assert_eq!(cleared, [readable("F:\\x")]);
}

#[test]
fn what_is_not_vouched_for_or_was_not_read_says_so_neutrally_or_not_at_all() {
    let journal =
        Condition::warning(code::SCAN_JOURNAL_UNAVAILABLE, "USN unavailable").with_path("E:\\");
    let gone: Vec<Tracked> = on("e:/", &[denied("E:\\x"), journal])
        .into_iter()
        .chain([Tracked::at("g:/y".into(), None, denied("G:\\y"))])
        .collect();
    let evidence = Evidence {
        vouched: &|owner| owner.is_some(),
        read: &[],
        observed: &|_, _| false,
    };
    assert_eq!(
        settled(gone, &evidence),
        [
            Cleared::Resolved {
                code: code::SCAN_ACCESS_DENIED.into(),
                subject: Some("E:\\x".into()),
            },
            Cleared::Resolved {
                code: code::SCAN_JOURNAL_UNAVAILABLE.into(),
                subject: Some("E:\\".into()),
            },
        ]
    );
}

#[test]
fn cleared_lines_are_grouped_by_kind_after_eight() {
    let mut cleared: Vec<Cleared> = (0..10).map(|at| readable(&format!("E:\\{at}"))).collect();
    cleared.push(Cleared::Resolved {
        code: code::SCAN_NO_ROOTS.into(),
        subject: None,
    });
    cleared.push(Cleared::Issue("journal:e:/".into()));
    let changes = Changes {
        appeared: Vec::new(),
        cleared,
    };
    let lines = changes.cleared_lines();
    assert_eq!(lines.len(), 11, "{lines:#?}");
    assert_eq!(lines[0], "E:\\0 can be read again");
    assert_eq!(lines[8], "resolved: scan.no_roots");
    assert_eq!(lines[9], "resolved: journal:e:/");
    assert_eq!(lines[10], "resolved: 2 more scan.access_denied");
}

#[test]
fn readable_and_neutral_resolutions_of_one_code_share_its_cap() {
    let cleared: Vec<Cleared> = (0..6)
        .flat_map(|at| {
            [
                readable(&format!("E:\\back{at}")),
                Cleared::Resolved {
                    code: code::SCAN_ACCESS_DENIED.into(),
                    subject: Some(format!("E:\\unseen{at}")),
                },
            ]
        })
        .collect();
    let changes = Changes {
        appeared: Vec::new(),
        cleared,
    };
    let lines = changes.cleared_lines();
    assert_eq!(lines.len(), 9, "{lines:#?}");
    assert_eq!(lines[8], "resolved: 4 more scan.access_denied");
}

#[test]
fn readable_paths_are_grouped_per_code() {
    let cleared: Vec<Cleared> = (0..6)
        .flat_map(|at| {
            [
                readable(&format!("E:\\denied{at}")),
                Cleared::Readable {
                    code: code::SCAN_FAILED.into(),
                    path: format!("E:\\failed{at}"),
                },
            ]
        })
        .collect();
    let changes = Changes {
        appeared: Vec::new(),
        cleared,
    };
    let lines = changes.cleared_lines();
    assert_eq!(lines.len(), 12, "{lines:#?}");
    assert!(lines
        .iter()
        .all(|line| line.ends_with(" can be read again")));
}
