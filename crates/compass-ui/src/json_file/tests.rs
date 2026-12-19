use super::*;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let directory = std::env::temp_dir().join(format!(
            "compass-ui-json-file-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&directory);
        Self(directory)
    }

    fn file(&self) -> PathBuf {
        self.0.join("Compass").join("store.json")
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.0.join("Compass"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_save_replaces_the_file_and_leaves_no_temporary_copy() {
    let temp = Temp::new();
    assert_eq!(read(&temp.file()).unwrap(), None);
    save(&temp.file(), &serde_json::json!({ "a": 1 })).unwrap();
    save(&temp.file(), &serde_json::json!({ "a": 2 })).unwrap();
    assert_eq!(
        read(&temp.file()).unwrap().as_deref(),
        Some("{\n  \"a\": 2\n}\n")
    );
    assert_eq!(temp.names(), ["store.json"]);
}

#[test]
fn a_save_that_cannot_replace_the_file_removes_its_temporary_copy() {
    let temp = Temp::new();
    std::fs::create_dir_all(temp.file()).unwrap();
    std::fs::write(temp.file().join("inside"), "keeps the folder").unwrap();
    assert!(save(&temp.file(), &serde_json::json!({})).is_err());
    assert_eq!(temp.names(), ["store.json"]);
}

#[test]
fn a_delete_removes_a_leftover_temporary_copy_too() {
    let temp = Temp::new();
    save(&temp.file(), &serde_json::json!({})).unwrap();
    std::fs::write(temporary(&temp.file()), "interrupted").unwrap();
    delete(&temp.file()).unwrap();
    assert!(temp.names().is_empty());
    delete(&temp.file()).unwrap();
}

#[test]
fn a_temporary_copy_that_cannot_be_deleted_keeps_the_file() {
    let temp = Temp::new();
    save(&temp.file(), &serde_json::json!({})).unwrap();
    std::fs::create_dir(temporary(&temp.file())).unwrap();
    std::fs::write(temporary(&temp.file()).join("inside"), "x").unwrap();
    assert!(delete(&temp.file()).is_err());
    assert!(temp.file().exists());
}
