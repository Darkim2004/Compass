use super::*;
use compass_windows::NtfsRecord;

fn entry(path: &str) -> Entry {
    Entry {
        path: path.into(),
        name: "report.txt".into(),
        size: Some(12),
        created: None,
        modified: None,
        is_dir: false,
        attributes: 0,
    }
}

fn unique(prefix: &str) -> String {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{prefix}-{}-{nonce}", std::process::id())
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(unique("compass-service-test"));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const ROOT_ID: u64 = 1;
/// A record index far beyond any real MFT, so lookups by ID fail.
const BOGUS_ID: u64 = 0x0000_ffff_ffff_fff0;

fn journal_at(root: &Path) -> VolumeJournal {
    VolumeJournal {
        volume: root.to_path_buf(),
        cursor: UsnCursor {
            journal_id: 0,
            next_usn: 0,
        },
        tree: VolumeTree::new(root.to_path_buf(), ROOT_ID),
        unresolved: 0,
    }
}

fn change(id: u64, parent: u64, name: &str, reason: u32, directory: bool) -> UsnChange {
    UsnChange {
        file_reference_number: id,
        parent_file_reference_number: parent,
        usn: 0,
        reason,
        file_attributes: if directory { attribute::DIRECTORY } else { 0 },
        name: name.into(),
    }
}

fn key(path: &Path) -> String {
    identity(path)
}

#[test]
fn large_search_round_trips_across_frames() {
    let entries = (0..25_000)
        .map(|i| {
            entry(&format!(
                "C:\\{}\\{i}\\report.txt",
                "long-directory".repeat(15)
            ))
        })
        .collect::<Vec<_>>();
    let expected = entries.clone();
    let mut bytes = Vec::new();
    write_reply(
        &mut bytes,
        &Reply::Search(compass_core::Response::new(entries)),
    )
    .unwrap();
    assert!(bytes.len() > MAX_MESSAGE);
    let Reply::Search(response) = read_reply_frames(&mut std::io::Cursor::new(bytes)).unwrap()
    else {
        panic!("expected search");
    };
    assert_eq!(response.entries, expected);
    assert!(response.complete);
}

#[test]
fn malformed_frame_order_is_rejected() {
    let mut bytes = Vec::new();
    write_frame(&mut bytes, &WireReply::SearchEnd).unwrap();
    assert!(read_reply_frames(&mut std::io::Cursor::new(bytes)).is_err());
}

#[test]
fn delta_batches_match_sequential_application() {
    let mut delta = Delta::default();
    delta.upsert(entry("C:\\w\\a.txt"));
    delta.issue(Path::new("C:\\w\\b.txt"), "denied".into());
    delta.remove(Path::new("C:\\W"));
    delta.upsert(entry("C:\\w\\c.txt"));
    delta.upsert(entry("C:\\w-old\\d.txt"));
    let parts = delta.finish();
    let paths: Vec<_> = parts
        .upserts
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    // a.txt was created then removed with its parent: it must not come back.
    assert_eq!(paths, vec!["C:\\w-old\\d.txt", "C:\\w\\c.txt"]);
    assert_eq!(parts.removals, vec!["C:\\W".to_string()]);
    assert!(parts.path_issues.is_empty());
}

#[test]
fn path_issues_clear_when_the_path_is_indexed_or_removed() {
    let mut state = State::new(vec![entry("C:\\w\\a.txt"), entry("C:\\w\\b.txt")]);
    state.scan_complete = true;
    assert!(state.complete());

    let mut delta = Delta::default();
    delta.issue(Path::new("C:\\w\\a.txt"), "access denied".into());
    delta.issue(Path::new("C:\\w\\b.txt"), "access denied".into());
    state.apply_delta(delta.finish());
    assert!(!state.complete());
    assert_eq!(state.warnings().len(), 2);

    let mut delta = Delta::default();
    delta.upsert(entry("C:\\W\\A.TXT"));
    state.apply_delta(delta.finish());
    assert_eq!(state.warnings(), vec!["access denied".to_string()]);

    let mut delta = Delta::default();
    delta.remove(Path::new("C:\\w"));
    state.apply_delta(delta.finish());
    assert!(state.complete());
    assert_eq!(state.search.len(), 0);
}

#[test]
fn volume_tree_derives_paths_and_rejects_orphans_and_cycles() {
    let snapshot = VolumeSnapshot {
        volume_root: PathBuf::from("C:\\"),
        root_file_reference_number: 5,
        records: vec![
            NtfsRecord {
                file_reference_number: 10,
                parent_file_reference_number: 5,
                name: "docs".into(),
                attributes: attribute::DIRECTORY,
            },
            NtfsRecord {
                file_reference_number: 11,
                parent_file_reference_number: 10,
                name: "a.txt".into(),
                attributes: attribute::ARCHIVE,
            },
            NtfsRecord {
                file_reference_number: 12,
                parent_file_reference_number: 99,
                name: "orphan.txt".into(),
                attributes: 0,
            },
            NtfsRecord {
                file_reference_number: 20,
                parent_file_reference_number: 21,
                name: "loop-a".into(),
                attributes: attribute::DIRECTORY,
            },
            NtfsRecord {
                file_reference_number: 21,
                parent_file_reference_number: 20,
                name: "loop-b".into(),
                attributes: attribute::DIRECTORY,
            },
        ],
    };
    let (mut tree, mut entries) = VolumeTree::from_snapshot(snapshot, |_| true);
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    let paths: Vec<_> = entries.iter().map(|entry| entry.path.as_str()).collect();
    assert_eq!(paths, vec!["C:\\docs", "C:\\docs\\a.txt"]);
    assert!(entries[0].is_dir && !entries[1].is_dir);
    assert!(matches!(tree.path_of(20), Err(Unresolved::TooDeep)));
    assert!(matches!(tree.path_of(12), Err(Unresolved::Missing(99))));

    // Renaming a directory is one update; descendants follow automatically.
    tree.insert(10, 5, "papers");
    assert_eq!(
        tree.path_of(11).ok(),
        Some(PathBuf::from("C:\\papers\\a.txt"))
    );
}

#[test]
fn short_lived_and_renamed_directories_do_not_fail_replay() {
    let temp = TempDir::new();
    let root = temp.0.clone();
    std::fs::create_dir_all(root.join("final")).unwrap();
    std::fs::write(root.join("final").join("a.txt"), "a").unwrap();
    let mut journal = journal_at(&root);
    let roots = vec![root.clone()];
    let mut delta = Delta::default();
    // A directory is created, filled, and renamed before the poll reads the
    // journal, so its original path no longer exists. Then a second
    // directory is created, filled, and deleted entirely.
    for record in [
        change(10, ROOT_ID, "tmp", usn_reason::FILE_CREATE, true),
        change(11, 10, "a.txt", usn_reason::FILE_CREATE, false),
        change(10, ROOT_ID, "tmp", usn_reason::RENAME_OLD_NAME, true),
        change(10, ROOT_ID, "final", usn_reason::RENAME_NEW_NAME, true),
        change(20, ROOT_ID, "gone", usn_reason::FILE_CREATE, true),
        change(21, 20, "x.txt", usn_reason::FILE_CREATE, false),
        change(21, 20, "x.txt", usn_reason::FILE_DELETE, false),
        change(20, ROOT_ID, "gone", usn_reason::FILE_DELETE, true),
    ] {
        apply_usn_change(&mut journal, &record, &roots, &[], &mut delta);
    }
    assert_eq!(journal.unresolved, 0);
    let parts = delta.finish();
    assert!(parts.path_issues.is_empty(), "{:?}", parts.path_issues);
    let upserted: Vec<String> = parts
        .upserts
        .iter()
        .map(|entry| path_identity_key(&entry.path))
        .collect();
    assert_eq!(
        upserted,
        vec![
            key(&root.join("final")),
            key(&root.join("final").join("a.txt"))
        ]
    );
    assert!(parts
        .removals
        .iter()
        .any(|path| path_eq(Path::new(path), &root.join("tmp"))));
    assert!(!journal.tree.nodes.contains_key(&20));
    assert_eq!(
        journal.tree.path_of(11).ok(),
        Some(root.join("final").join("a.txt"))
    );
}

#[test]
fn unknown_parents_are_counted_instead_of_failing_replay() {
    let temp = TempDir::new();
    let mut journal = journal_at(&temp.0);
    let mut delta = Delta::default();
    let record = change(30, BOGUS_ID, "lost.txt", usn_reason::FILE_CREATE, false);
    apply_usn_change(
        &mut journal,
        &record,
        std::slice::from_ref(&temp.0),
        &[],
        &mut delta,
    );
    assert_eq!(journal.unresolved, 1);
    assert!(delta.is_empty());
}

#[test]
fn records_outside_the_roots_are_ignored() {
    let temp = TempDir::new();
    let scope = temp.0.join("scope");
    std::fs::create_dir_all(&scope).unwrap();
    std::fs::write(temp.0.join("other.txt"), "x").unwrap();
    std::fs::write(scope.join("in.txt"), "x").unwrap();
    let mut journal = journal_at(&temp.0);
    journal.tree.insert(2, ROOT_ID, "scope");
    let roots = vec![scope.clone()];

    let mut delta = Delta::default();
    let outside = change(40, ROOT_ID, "other.txt", usn_reason::DATA_EXTEND, false);
    apply_usn_change(&mut journal, &outside, &roots, &[], &mut delta);
    assert!(delta.is_empty());

    let inside = change(41, 2, "in.txt", usn_reason::DATA_EXTEND, false);
    apply_usn_change(&mut journal, &inside, &roots, &[], &mut delta);
    let parts = delta.finish();
    assert_eq!(parts.upserts.len(), 1);
    assert!(path_eq(
        Path::new(&parts.upserts[0].path),
        &scope.join("in.txt")
    ));
}

#[test]
fn watch_targets_skip_roots_on_journaled_volumes() {
    let journals = vec![VolumeJournal {
        volume: PathBuf::from("C:\\"),
        cursor: UsnCursor {
            journal_id: 0,
            next_usn: 0,
        },
        tree: VolumeTree::new(PathBuf::from("C:\\"), 5),
        unresolved: 0,
    }];
    let roots = vec![PathBuf::from("c:\\Users"), PathBuf::from("D:\\data")];
    assert_eq!(
        watch_targets(&roots, &journals, true),
        vec![PathBuf::from("D:\\data")]
    );
    assert_eq!(watch_targets(&roots, &journals, false), roots);
    assert_eq!(watch_targets(&roots, &[], true), roots);
}

fn test_pipe_name() -> String {
    format!(r"\\.\pipe\{}", unique("Compass.Test"))
}

#[test]
fn accept_reports_a_client_that_left_before_the_wait() {
    let name = test_pipe_name();
    let pipe = create_pipe(&name, true).unwrap();
    connect_wakeup_pipe(&name).unwrap(); // connects, then closes immediately
    assert!(!accept_client(&pipe).unwrap());
}

#[test]
fn listener_keeps_serving_after_clients_disconnect_early() {
    let name = test_pipe_name();
    let shared = Arc::new(RwLock::new(State::new(vec![entry("C:\\a\\report.txt")])));
    let (scan_tx, _scan_rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let server = {
        let (shared, stop, name) = (Arc::clone(&shared), Arc::clone(&stop), name.clone());
        thread::spawn(move || pipe_server(shared, scan_tx, stop, name))
    };
    // Clients may briefly see the pipe as missing or busy between instances
    // (a known client-side limitation), so connection attempts are retried.
    let retry = |attempt: &mut dyn FnMut() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !attempt() {
            assert!(Instant::now() < deadline, "pipe never became available");
            thread::sleep(Duration::from_millis(10));
        }
    };
    retry(&mut || connect_wakeup_pipe(&name).is_ok());
    for _ in 0..50 {
        let _ = connect_wakeup_pipe(&name);
    }
    let mut status = None;
    retry(&mut || match request_on(&name, Request::Status) {
        Ok(Reply::Status(reply)) => {
            status = Some(reply);
            true
        }
        _ => false,
    });
    assert_eq!(status.unwrap().indexed_entries, 1);
    assert!(
        !server.is_finished(),
        "listener exited after early disconnects"
    );

    stop.store(true, Ordering::SeqCst);
    retry(&mut || connect_wakeup_pipe(&name).is_ok() || server.is_finished());
    server.join().unwrap().unwrap();
}
