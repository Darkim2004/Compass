use super::*;
use crate::store::tests::{checkpoint, names_of, saved_names, stored_renames, TempFile};
use crate::tests::{entry, folded};
use crate::{condition, Condition, PathRule, VolumeImage};

#[test]
fn an_exported_volume_stands_alone_and_comes_back_whole() {
    let main = TempFile::new("export-main");
    let parked = TempFile::new("export-parked");
    let index = folded(vec![
        entry("C:/a.txt", "a.txt", Some(1), false, 0),
        entry("D:/w", "w", None, true, 0),
        entry("D:/w/b.txt", "b.txt", Some(2), false, 0),
    ]);
    let names = names_of(&[(10, 5, "w"), (11, 10, "b.txt")]);
    let denied =
        Condition::warning(condition::code::SCAN_ACCESS_DENIED, "denied").with_path("D:/w/locked");
    let mut store = Store::open(&main.0).unwrap().with_rule(PathRule::Folded);
    store
        .save_index_with_recovery(
            &index,
            &[
                VolumeImage {
                    checkpoint: checkpoint("c:", 1),
                    names: &names,
                },
                VolumeImage {
                    checkpoint: checkpoint("d:", 7),
                    names: &names,
                },
            ],
            &[],
            std::slice::from_ref(&denied),
        )
        .unwrap();

    store
        .export_volume("d:", &["D:\\".to_owned()], &[("left", "42")], &parked.0)
        .unwrap();
    for suffix in ["-wal", "-shm"] {
        let mut log = parked.0.clone().into_os_string();
        log.push(suffix);
        assert!(!std::path::Path::new(&log).exists());
    }
    let exported = Store::exported_volume(&parked.0).unwrap();
    assert_eq!(exported.checkpoint, checkpoint("d:", 7));
    assert_eq!(exported.meta, [("left".to_owned(), "42".to_owned())]);
    {
        let alone = Store::open(&parked.0).unwrap();
        let paths: Vec<String> = alone
            .load_entries()
            .unwrap()
            .into_iter()
            .map(|entry| entry.path)
            .collect();
        assert_eq!(paths, ["D:/w", "D:/w/b.txt"]);
        assert_eq!(alone.recovery().unwrap(), std::slice::from_ref(&denied));
        assert_eq!(saved_names(&alone, "d:").len(), 2);
    }
    assert!(store
        .export_volume("d:", &["D:\\".to_owned()], &[], &parked.0)
        .is_err());

    let overlapping = TempFile::new("export-overlap");
    store
        .export_volume(
            "d:",
            &["D:\\".to_owned(), "D:\\w".to_owned()],
            &[],
            &overlapping.0,
        )
        .unwrap();

    store
        .forget_volume("d:", &["D:\\".to_owned()], &[])
        .unwrap();
    assert_eq!(stored_renames(&store), 1);
    store
        .upsert_entries(&[entry("D:/other.txt", "other.txt", Some(3), false, 0)])
        .unwrap();
    assert!(store.recovery().unwrap().is_empty());
    store
        .import_volume(&parked.0, &["D:\\".to_owned()], &[("units", "back")])
        .unwrap();
    assert_eq!(store.meta("units").unwrap().as_deref(), Some("back"));
    let mut under = Vec::new();
    assert!(store
        .for_each_entry_under(&["D:\\".to_owned()], |entry| {
            under.push(entry.path);
            true
        })
        .unwrap());
    assert_eq!(under, ["D:/w", "D:/w/b.txt"]);
    assert_eq!(store.load_entries().unwrap().len(), 3);
    assert_eq!(
        store.checkpoints().unwrap(),
        [checkpoint("c:", 1), checkpoint("d:", 7)]
    );
    assert_eq!(saved_names(&store, "d:").len(), 2);
    assert_eq!(store.recovery().unwrap(), [denied]);
    let other = TempFile::new("export-none");
    assert!(store
        .export_volume("e:", &["E:\\".to_owned()], &[], &other.0)
        .is_err());

    {
        let tampered = Connection::open(&overlapping.0).unwrap();
        tampered
            .execute(
                "UPDATE entries SET size = 'big' WHERE path = 'D:/w/b.txt'",
                [],
            )
            .unwrap();
    }
    let before = store.load_entries().unwrap();
    let error = store
        .import_volume(&overlapping.0, &["D:\\".to_owned()], &[])
        .unwrap_err();
    assert!(format!("{error:#}").contains("wrong types"), "{error:#}");
    assert_eq!(store.load_entries().unwrap(), before);
}

#[test]
fn an_exported_volume_comes_back_on_another_letter() {
    let main = TempFile::new("reletter-main");
    let parked = TempFile::new("reletter-parked");
    let index = folded(vec![
        entry("C:/a.txt", "a.txt", Some(1), false, 0),
        entry("D:/", "D:", None, true, 0),
        entry("D:/w", "w", None, true, 0),
        entry("D:/w/b.txt", "b.txt", Some(2), false, 0),
    ]);
    let names = names_of(&[(10, 5, "w"), (11, 10, "b.txt")]);
    let denied =
        Condition::warning(condition::code::SCAN_ACCESS_DENIED, "denied").with_path("D:/w/locked");
    let mut store = Store::open(&main.0).unwrap().with_rule(PathRule::Folded);
    let image = |volume: &str, journal| VolumeImage {
        checkpoint: checkpoint(volume, journal),
        names: &names,
    };
    store
        .save_index_with_recovery(
            &index,
            &[image("c:", 1), image("d:", 7)],
            &[],
            std::slice::from_ref(&denied),
        )
        .unwrap();
    store
        .export_volume("d:", &["D:\\".to_owned()], &[], &parked.0)
        .unwrap();
    let others = names_of(&[(20, 5, "old")]);
    store
        .save_index(
            &folded(vec![
                entry("C:/a.txt", "a.txt", Some(1), false, 0),
                entry("F:/old.txt", "old.txt", Some(3), false, 0),
            ]),
            &[
                image("c:", 1),
                VolumeImage {
                    checkpoint: checkpoint("f:", 9),
                    names: &others,
                },
            ],
            &[],
        )
        .unwrap();
    assert_eq!(stored_renames(&store), 2);

    store
        .import_volume_as(&parked.0, &["F:\\".to_owned()], &[("units", "moved")], 'F')
        .unwrap();
    assert_eq!(stored_renames(&store), 2);
    let entries = store.load_entries().unwrap();
    let paths: Vec<&str> = entries.iter().map(|entry| entry.path.as_str()).collect();
    assert_eq!(paths, ["C:/a.txt", "F:/", "F:/w", "F:/w/b.txt"]);
    assert_eq!(entries[1].name, "F:");
    assert_eq!(entries[3].name, "b.txt");
    let mut under = 0;
    assert!(store
        .for_each_entry_under(&["f:".to_owned()], |_| {
            under += 1;
            true
        })
        .unwrap());
    assert_eq!(under, 3);
    assert_eq!(
        store.checkpoints().unwrap(),
        [checkpoint("c:", 1), checkpoint("f:", 7)]
    );
    assert_eq!(saved_names(&store, "f:"), saved_names(&store, "c:"));
    assert_eq!(saved_names(&store, "f:").len(), 2);
    assert!(saved_names(&store, "d:").is_empty());
    assert_eq!(
        store.recovery().unwrap(),
        [
            Condition::warning(condition::code::SCAN_ACCESS_DENIED, "denied")
                .with_path("F:/w/locked")
        ]
    );
    assert_eq!(store.meta("units").unwrap().as_deref(), Some("moved"));
    assert!(store
        .import_volume_as(&parked.0, &["F:\\".to_owned()], &[], '1')
        .is_err());
}
