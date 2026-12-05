use super::*;
use crate::windows::test_support::TempDir;

const DAY: i64 = 24 * 60 * 60;
const MIB: u64 = 1024 * 1024;

/// A scope moved to another letter names that letter's paths and
/// nothing else changes: an exclusion configured under the old letter
/// then reads as one under the new letter, which the configuration does
/// not have, so the notes differ and the volume is scanned.
#[test]
fn a_scope_moves_to_another_letter_path_by_path() {
    let scope = "format 3\nntfs true\nroots\ne:\nexclusions\ne:/tmp\nee:/x";
    assert_eq!(
        scope_on(scope, "e:", "f:"),
        "format 3\nntfs true\nroots\nf:\nexclusions\nf:/tmp\nee:/x"
    );
    // An empty last list keeps its line.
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
    // 650 MiB in all: the two oldest go, not the largest.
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
    // Exactly the budget is within it.
    let fits = [(now - DAY, 250 * MIB), (now - 2 * DAY, 250 * MIB)];
    assert!(expiry(&fits, now, MAX_AGE_SECS, BUDGET_BYTES)
        .delete
        .is_empty());
    // One volume larger than the budget is not kept either.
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
    // Restamped as now, it goes 30 days later like any other.
    assert_eq!(
        expiry(&[(now, MIB)], now + 30 * DAY, MAX_AGE_SECS, BUDGET_BYTES).delete,
        [0]
    );
}

/// Parked files on disk: listed, found by unit and journal, aged out,
/// restamped, and anything else in the folder deleted.
#[test]
fn parked_files_are_found_restamped_and_pruned() {
    let temp = TempDir::new();
    let folder = temp.0.join("parked");
    std::fs::create_dir_all(&folder).unwrap();
    let now = 1_800_000_000;
    let park = |key: &str, journal_id: u64, departed: i64| {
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
        };
        let meta = notes(&note, departed);
        let meta: Vec<(&str, &str)> = meta.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let path = folder.join(file_name(key, journal_id));
        store
            .export_volume(key, &[volume_of(key).display().to_string()], &meta, &path)
            .unwrap();
        path
    };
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
    // A budget of nothing leaves nothing.
    assert_eq!(prune_with(&folder, now, MAX_AGE_SECS, 0), 2);
    assert!(list(&folder).is_empty());
}

#[test]
fn a_drive_key_names_its_drive_root() {
    assert_eq!(volume_of("e:"), PathBuf::from("E:\\"));
    assert!(is_drive_key("e:"));
    assert!(!is_drive_key("//server/share"));
}
