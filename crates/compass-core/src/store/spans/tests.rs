use super::{Bound, Span};
use crate::store::{Kept, KeptKeys};
use crate::PathRule;

fn spans(roots: &[&str], inside: &[&str]) -> Vec<Span> {
    let roots: Vec<String> = roots.iter().map(|root| root.to_string()).collect();
    let inside: Vec<String> = inside.iter().map(|root| root.to_string()).collect();
    KeptKeys::of(
        PathRule::Folded,
        &Kept {
            roots: &roots,
            inside: &inside,
            ..Kept::default()
        },
    )
    .unkept_spans()
}

fn admits(spans: &[Span], key: &str) -> bool {
    spans.iter().any(|span| {
        let low = match &span.low {
            Bound::Open => true,
            Bound::Inclusive(bound) => key >= bound.as_str(),
            Bound::Exclusive(bound) => key > bound.as_str(),
        };
        let high = match &span.high {
            Bound::Open => true,
            Bound::Inclusive(bound) => key <= bound.as_str(),
            Bound::Exclusive(bound) => key < bound.as_str(),
        };
        low && high
    })
}

#[test]
fn nothing_kept_is_one_open_span() {
    assert_eq!(
        spans(&[], &[]),
        vec![Span {
            low: Bound::Open,
            high: Bound::Open
        }]
    );
}

#[test]
fn the_spans_admit_exactly_what_is_not_kept() {
    let spans = spans(&["C:\\work", "D:\\"], &["C:\\work\\mounted"]);
    for key in [
        "c:/work",
        "c:/work/a.txt",
        "c:/work/sub/b.txt",
        "d:",
        "d:/x",
        "d:/x/y",
    ] {
        assert!(!admits(&spans, key), "{key} is kept");
    }
    for key in [
        "a:/",
        "c:/",
        "c:/wor",
        "c:/work-old",
        "c:/work.txt",
        "c:/work0",
        "c:/workz",
        "c:/work/mounted",
        "c:/work/mounted/file",
        "c:/zzz",
        "d",
        "d0",
        "e:",
    ] {
        assert!(admits(&spans, key), "{key} is not kept");
    }
}

#[test]
fn the_unix_root_keeps_everything_under_it() {
    let spans = spans(&["/"], &[]);
    assert!(!admits(&spans, "/"));
    assert!(!admits(&spans, "/home/a"));
    assert!(admits(&spans, "c:/x"));
}

#[test]
fn nested_kept_roots_merge() {
    let spans = spans(&["C:\\a", "C:\\a\\b"], &[]);
    assert_eq!(spans.len(), 3);
    assert!(!admits(&spans, "c:/a/b/c"));
    assert!(admits(&spans, "c:/a-b"));
}
