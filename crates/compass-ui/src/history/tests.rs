use super::*;
use crate::frecency::HALF_LIFE_SECS;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

const NOW: i64 = 1_763_500_000;
const DAY: i64 = 24 * 3600;

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let directory = std::env::temp_dir().join(format!(
            "compass-ui-history-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&directory);
        Self(directory)
    }

    fn file(&self) -> PathBuf {
        self.0.join("Compass").join("ui-history.json")
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn use_of(key: &'static str, value: &str) -> (&'static str, String) {
    (key, value.to_owned())
}

fn record(history: &mut History, key: &'static str, value: &str, now: i64) {
    history.record(&[use_of(key, value)], now).unwrap();
}

#[test]
fn the_most_frecent_value_comes_first() {
    let mut history = History::empty();
    for _ in 0..3 {
        record(&mut history, "type", "pdf", NOW - DAY);
    }
    record(&mut history, "type", "rs", NOW - DAY);
    record(&mut history, "type", "txt", NOW);
    record(&mut history, "kind", "folder", NOW);
    assert_eq!(history.ranked("type", NOW), ["pdf", "txt", "rs"]);
    record(&mut history, "type", "md", NOW);
    assert_eq!(history.ranked("type", NOW), ["pdf", "md", "txt", "rs"]);
    assert_eq!(history.ranked("kind", NOW), ["folder"]);
    assert!(history.ranked("in", NOW).is_empty());
}

#[test]
fn an_old_frequent_value_loses_to_a_recent_one_after_enough_half_lives() {
    let mut history = History::empty();
    for _ in 0..8 {
        record(&mut history, "type", "pdf", NOW);
    }
    record(&mut history, "type", "rs", NOW + 6 * HALF_LIFE_SECS);
    assert_eq!(history.ranked("type", NOW), ["pdf", "rs"]);
    let later = NOW + 6 * HALF_LIFE_SECS;
    assert_eq!(history.ranked("type", later), ["rs", "pdf"]);
}

#[test]
fn type_and_kind_values_merge_whatever_their_case() {
    let mut history = History::empty();
    record(&mut history, "type", "PDF", NOW);
    record(&mut history, "type", "pdf", NOW + 1);
    record(&mut history, "type", "Pdf", NOW + 2);
    record(&mut history, "kind", "Folder", NOW);
    assert_eq!(history.ranked("type", NOW + 2), ["pdf"]);
    assert_eq!(history.ranked("kind", NOW + 2), ["folder"]);
    assert_eq!(history.values["type"][0].count, 3);
}

#[test]
fn folders_merge_by_path_identity_and_keep_the_latest_spelling() {
    let (first, again, other) = if cfg!(windows) {
        (r"C:\Users\A\Docs", "c:/users/a/docs/", r"D:\Work")
    } else {
        ("/home/a/docs", "/home/a/docs/", "/home/a/Docs")
    };
    let mut history = History::empty();
    record(&mut history, "in", first, NOW);
    record(&mut history, "in", again, NOW + 1);
    record(&mut history, "in", other, NOW + 1);
    assert_eq!(history.ranked("in", NOW + 1), [again, other]);
    assert_eq!(history.values["in"][0].count, 2);
}

#[test]
fn empty_values_are_ignored_and_write_nothing() {
    let temp = Temp::new();
    let (mut history, _) = History::load(temp.file());
    history
        .record(&[use_of("type", ""), use_of("in", "  ")], NOW)
        .unwrap();
    assert!(history.ranked("type", NOW).is_empty());
    assert!(history.ranked("in", NOW).is_empty());
    assert!(!temp.file().exists());
}

#[test]
fn a_flag_keeps_at_most_the_cap_and_the_least_frecent_go() {
    let mut history = History::empty();
    for number in 0..=CAP {
        record(
            &mut history,
            "type",
            &format!("t{number:03}"),
            NOW + number as i64,
        );
    }
    let kept = history.ranked("type", NOW + CAP as i64);
    assert_eq!(kept.len(), CAP);
    assert!(!kept.contains(&"t000".to_owned()));
    assert_eq!(kept[0], format!("t{CAP:03}"));
    record(&mut history, "kind", "file", NOW);
    assert_eq!(history.ranked("type", NOW + CAP as i64).len(), CAP);
}

#[test]
fn a_frequent_value_survives_the_cap_over_newer_single_uses() {
    let mut history = History::empty();
    for _ in 0..5 {
        record(&mut history, "type", "old", NOW);
    }
    for number in 0..CAP {
        record(&mut history, "type", &format!("t{number:03}"), NOW + 1);
    }
    let kept = history.ranked("type", NOW + 1);
    assert_eq!(kept.len(), CAP);
    assert_eq!(kept[0], "old");
    assert!(!kept.contains(&format!("t{:03}", CAP - 1)));
    assert!(kept.contains(&"t000".to_owned()));
}

#[test]
fn the_history_is_saved_and_loaded_back() {
    let temp = Temp::new();
    let (mut history, problem) = History::load(temp.file());
    assert_eq!(problem, None);
    record(&mut history, "type", "pdf", NOW);
    record(&mut history, "type", "pdf", NOW + 5);
    record(&mut history, "in", r"C:\Work", NOW + 5);
    assert!(temp.file().exists());
    let leftovers: Vec<_> = std::fs::read_dir(temp.file().parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(leftovers, ["ui-history.json"]);

    let (loaded, problem) = History::load(temp.file());
    assert_eq!(problem, None);
    assert_eq!(loaded.ranked("type", NOW + 5), ["pdf"]);
    assert_eq!(loaded.ranked("in", NOW + 5), [r"C:\Work"]);
    assert_eq!(loaded.values["type"][0].count, 2);
    assert_eq!(loaded.values["type"][0].last_used, NOW + 5);
}

#[test]
fn the_file_has_the_documented_shape() {
    let temp = Temp::new();
    let (mut history, _) = History::load(temp.file());
    record(&mut history, "type", "pdf", NOW);
    let text = std::fs::read_to_string(temp.file()).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&text).unwrap(),
        serde_json::json!({
            "version": 1,
            "values": { "type": [{ "value": "pdf", "count": 1, "last_used": NOW }] }
        })
    );
}

#[test]
fn a_missing_file_is_an_empty_history_without_a_problem() {
    let temp = Temp::new();
    let (history, problem) = History::load(temp.file());
    assert_eq!(problem, None);
    assert!(history.ranked("type", NOW).is_empty());
    assert!(!temp.file().exists());
}

#[test]
fn a_corrupt_file_is_an_empty_history_and_a_problem_until_the_next_save() {
    let temp = Temp::new();
    std::fs::create_dir_all(temp.file().parent().unwrap()).unwrap();
    for text in [
        "not json",
        "[1]",
        r#"{ "version": 1 }"#,
        r#"{ "version": 2, "values": {} }"#,
    ] {
        std::fs::write(temp.file(), text).unwrap();
        let (mut history, problem) = History::load(temp.file());
        let problem = problem.unwrap_or_else(|| panic!("{text}: no problem"));
        assert!(problem.contains("ui-history.json"), "{problem}");
        assert!(history.ranked("type", NOW).is_empty());
        assert_eq!(std::fs::read_to_string(temp.file()).unwrap(), text);
        record(&mut history, "type", "pdf", NOW);
        let (loaded, problem) = History::load(temp.file());
        assert_eq!(
            (loaded.ranked("type", NOW), problem),
            (vec!["pdf".to_owned()], None)
        );
    }
}

#[test]
fn an_unreadable_file_is_a_problem_too() {
    let temp = Temp::new();
    std::fs::create_dir_all(temp.file()).unwrap();
    let (history, problem) = History::load(temp.file());
    assert!(problem.is_some());
    assert!(history.ranked("type", NOW).is_empty());
}

#[test]
fn clearing_forgets_everything_and_deletes_the_file() {
    let temp = Temp::new();
    let (mut history, _) = History::load(temp.file());
    record(&mut history, "type", "pdf", NOW);
    assert!(temp.file().exists());
    history.clear().unwrap();
    assert!(history.ranked("type", NOW).is_empty());
    assert!(!temp.file().exists());
    history.clear().unwrap();
    History::empty().clear().unwrap();
    let (loaded, problem) = History::load(temp.file());
    assert_eq!((loaded.ranked("type", NOW), problem), (Vec::new(), None));
}

#[test]
fn a_clear_that_cannot_delete_the_file_keeps_the_values() {
    let temp = Temp::new();
    let (mut history, _) = History::load(temp.file());
    record(&mut history, "type", "pdf", NOW);
    std::fs::remove_file(temp.file()).unwrap();
    std::fs::create_dir(temp.file()).unwrap();
    std::fs::write(temp.file().join("inside"), "keeps the folder").unwrap();
    assert!(history.clear().is_err());
    assert_eq!(history.ranked("type", NOW), ["pdf"]);
}

#[test]
fn with_the_history_off_a_clear_deletes_its_file() {
    let temp = Temp::new();
    let (mut history, _) = History::load(temp.file());
    record(&mut history, "type", "pdf", NOW);
    drop(history);
    clear(None, Some(&temp.file())).unwrap();
    assert!(!temp.file().exists());
    clear(None, Some(&temp.file())).unwrap();
    clear(None, None).unwrap();
}

#[test]
fn a_failed_save_is_returned_and_memory_is_still_updated() {
    let temp = Temp::new();
    std::fs::create_dir_all(&temp.0).unwrap();
    std::fs::write(temp.0.join("Compass"), "a file").unwrap();
    let (mut history, _) = History::load(temp.file());
    assert!(history.record(&[use_of("type", "pdf")], NOW).is_err());
    assert_eq!(history.ranked("type", NOW), ["pdf"]);
}

const DATA: &str = r"C:\Users\someone\AppData\Local\Compass";

fn in_data() -> Option<PathBuf> {
    Some(Path::new(DATA).join("ui-history.json"))
}

#[test]
fn the_file_is_in_the_data_folder() {
    assert_eq!(path_from(None, Some(Path::new(DATA))), in_data());
}

#[test]
fn the_fixture_variable_names_the_file_instead() {
    let fixture = r"D:\repo\.tools\ui-test\ui-history.json";
    assert_eq!(
        path_from(Some(fixture.into()), Some(Path::new(DATA))),
        Some(PathBuf::from(fixture))
    );
}

#[test]
fn an_empty_fixture_variable_is_unset() {
    assert_eq!(
        path_from(Some(OsString::new()), Some(Path::new(DATA))),
        in_data()
    );
}

#[test]
fn without_either_folder_there_is_no_file() {
    assert_eq!(path_from(None, None), None);
    assert_eq!(path_from(Some(OsString::new()), None), None);
}
