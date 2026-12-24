use super::*;
use crate::test_support::TempDir;

const DAY: i64 = 24 * 60 * 60;
const MIB: u64 = 1024 * 1024;

#[cfg(windows)]
#[test]
fn a_scope_moves_to_another_letter_path_by_path() {
    let scope = "format 3\nntfs true\nroots\ne:\nexclusions\ne:/tmp\nee:/x";
    assert_eq!(
        scope_on(scope, "e:", "f:"),
        "format 3\nntfs true\nroots\nf:\nexclusions\nf:/tmp\nee:/x"
    );
    assert_eq!(
        scope_on("roots\ne:\nexclusions\n", "e:", "f:"),
        "roots\nf:\nexclusions\n"
    );
    assert_eq!(letter_of("e:"), Some('e'));
    assert_eq!(letter_of("c:/mnt/vol"), None);
}

#[test]
fn a_parked_volume_is_kept_for_less_than_thirty_days() {
    let now = 1_800_000_000;
    let volumes = [
        (now - 29 * DAY, MIB),
        (now - 30 * DAY + 1, MIB),
        (now - 30 * DAY, MIB),
        (now - 31 * DAY, MIB),
    ];
    assert_eq!(
        expiry(&volumes, now, MAX_AGE_SECS, BUDGET_BYTES),
        Expiry {
            delete: vec![2, 3],
            restamp: Vec::new()
        }
    );
}

#[test]
fn past_the_budget_the_oldest_departures_go_first() {
    let now = 1_800_000_000;
    let volumes = [
        (now - 3 * DAY, 350 * MIB),
        (now - 10 * DAY, 100 * MIB),
        (now - DAY, 150 * MIB),
        (now - 9 * DAY, 50 * MIB),
    ];
    assert_eq!(
        expiry(&volumes, now, MAX_AGE_SECS, BUDGET_BYTES).delete,
        [1, 3]
    );
    let fits = [(now - DAY, 250 * MIB), (now - 2 * DAY, 250 * MIB)];
    assert!(expiry(&fits, now, MAX_AGE_SECS, BUDGET_BYTES)
        .delete
        .is_empty());
    let huge = [(now, 501 * MIB)];
    assert_eq!(expiry(&huge, now, MAX_AGE_SECS, BUDGET_BYTES).delete, [0]);
}

#[test]
fn a_departure_in_the_future_counts_as_now() {
    let now = 1_800_000_000;
    let volumes = [(now + 365 * DAY, MIB), (now - DAY, MIB)];
    let decided = expiry(&volumes, now, MAX_AGE_SECS, BUDGET_BYTES);
    assert_eq!(
        decided,
        Expiry {
            delete: Vec::new(),
            restamp: vec![0]
        }
    );
    assert_eq!(
        expiry(&[(now, MIB)], now + 30 * DAY, MAX_AGE_SECS, BUDGET_BYTES).delete,
        [0]
    );
}

fn park(folder: &Path, key: &str, journal_id: u64, departed: i64) -> PathBuf {
    let mut store = Store::in_memory().unwrap();
    let index = compass_core::SearchIndex::new(vec![crate::test_support::entry(&format!(
        "{}\\a.txt",
        key.to_ascii_uppercase()
    ))]);
    let names = |_: &mut compass_core::NameVisitor<'_>| {};
    store
        .save_index(
            &index,
            &[compass_core::VolumeImage {
                checkpoint: Checkpoint {
                    volume: key.into(),
                    root_id: 5,
                    journal_id,
                    next_usn: 0,
                    renames: Vec::new(),
                },
                names: &names,
            }],
            &[],
        )
        .unwrap();
    let note = UnitNote {
        scope: "scope".into(),
        resumable: true,
        volume: None,
        scanned_unix: None,
    };
    let meta = notes(&note, departed);
    let meta: Vec<(&str, &str)> = meta.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let path = folder.join(file_name(key, journal_id));
    store
        .export_volume(key, &[volume_of(key).display().to_string()], &meta, &path)
        .unwrap();
    path
}

#[cfg(windows)]
fn marks_of(path: &Path) -> Vec<Operation> {
    reports()
        .marks
        .keys()
        .filter(|(marked, _)| marked == path)
        .map(|(_, operation)| *operation)
        .collect()
}

#[test]
fn a_reason_is_told_once_per_path() {
    let mut reports = Reports::new();
    let path = Path::new("p/a.db");
    assert!(reports.tell(path, Operation::Reason, "deleting a"));
    assert!(!reports.tell(path, Operation::Reason, "deleting a"));
    assert!(reports.tell(Path::new("p/b.db"), Operation::Reason, "deleting a"));
    assert!(reports.tell(path, Operation::Remove, "deleting a"));
}

#[test]
fn a_removal_failure_is_told_once_per_text_and_again_after_forget() {
    let mut reports = Reports::new();
    let path = Path::new("p/a.db");
    assert!(reports.tell(path, Operation::Remove, "denied"));
    assert!(!reports.tell(path, Operation::Remove, "denied"));
    assert!(reports.tell(path, Operation::Remove, "in use"));
    assert!(!reports.tell(path, Operation::Remove, "in use"));
    reports.forget(path);
    assert!(reports.tell(path, Operation::Remove, "in use"));
}

#[test]
fn a_restamp_that_succeeded_is_told_again_when_it_fails_again() {
    let mut reports = Reports::new();
    let path = Path::new("p/a.db");
    assert!(reports.tell(path, Operation::Restamp, "locked"));
    assert!(!reports.tell(path, Operation::Restamp, "locked"));
    reports.settle(path, Operation::Restamp);
    assert!(reports.tell(path, Operation::Restamp, "locked"));
}

#[test]
fn a_listing_drops_only_the_marks_of_unlisted_paths_of_its_folder() {
    let mut reports = Reports::new();
    let (kept, gone, other) = (
        Path::new("p/kept.db"),
        Path::new("p/gone.db"),
        Path::new("q/other.db"),
    );
    for path in [kept, gone, other] {
        reports.tell(path, Operation::Remove, "denied");
    }
    reports.keep_listed(Path::new("p"), &[kept.to_path_buf()]);
    assert!(!reports.tell(kept, Operation::Remove, "denied"));
    assert!(reports.tell(gone, Operation::Remove, "denied"));
    assert!(!reports.tell(other, Operation::Remove, "denied"));
}

#[cfg(windows)] // Elsewhere an open file can be deleted.
#[test]
fn a_file_that_cannot_be_deleted_is_marked_once_until_it_goes() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

    let temp = TempDir::new();
    let now = 1_800_000_000;
    let path = park(&temp.0, "e:", 1, now - 31 * DAY);
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(&path)
        .unwrap();
    for _ in 0..2 {
        assert_eq!(prune_with(&temp.0, now, MAX_AGE_SECS, BUDGET_BYTES), 1);
        assert!(path.exists());
        assert_eq!(marks_of(&path), [Operation::Reason, Operation::Remove]);
    }
    drop(held);
    assert_eq!(prune_with(&temp.0, now, MAX_AGE_SECS, BUDGET_BYTES), 1);
    assert!(!path.exists());
    assert!(marks_of(&path).is_empty());
}

#[test]
fn parked_files_are_found_restamped_and_pruned() {
    let temp = TempDir::new();
    let folder = temp.0.join("parked");
    std::fs::create_dir_all(&folder).unwrap();
    let now = 1_800_000_000;
    let park = |key: &str, journal_id: u64, departed: i64| park(&folder, key, journal_id, departed);
    park("e:", 1, now - 31 * DAY);
    park("f:", 2, now + DAY);
    park("g:", 3, now - DAY);
    std::fs::write(folder.join("leftover.tmp"), "x").unwrap();

    let found = find(&folder, "g:", 3).expect("parked by unit and journal");
    assert_eq!(found.checkpoint.journal_id, 3);
    assert_eq!(found.note.scope, "scope");
    assert!(find(&folder, "g:", 4).is_none());

    assert_eq!(prune_with(&folder, now, MAX_AGE_SECS, BUDGET_BYTES), 1);
    let mut left: Vec<(String, i64)> = list(&folder)
        .into_iter()
        .map(|volume| (volume.checkpoint.volume, volume.departed_unix))
        .collect();
    left.sort();
    assert_eq!(left, [("f:".into(), now), ("g:".into(), now - DAY)]);
    assert!(!folder.join("leftover.tmp").exists());
    assert_eq!(prune_with(&folder, now, MAX_AGE_SECS, 0), 2);
    assert!(list(&folder).is_empty());
}

#[cfg(windows)]
#[test]
fn a_drive_key_names_its_drive_root() {
    assert_eq!(volume_of("e:"), PathBuf::from("E:\\"));
    assert!(is_drive_key("e:"));
    assert!(!is_drive_key("//server/share"));
}
