use super::client::{connect_wakeup_pipe, open_pipe_client, request_on};
use super::delta::Delta;
use super::journal::{apply_usn_change, VolumeJournal};
use super::persistence::Persistence;
use super::scanner::{start_scanner, ScanTrigger};
use super::scope::{identity, path_eq, Scope};
use super::security::verify_server_owner;
use super::seed::publish_partial_volume;
use super::server::{accept_client, create_pipe, pipe_server};
use super::state::State;
use super::volume::{Unresolved, VolumeTree};
use super::watch::watch_targets;
use crate::protocol::{read_reply_frames, write_frame, write_reply, WireReply, MAX_MESSAGE};
use crate::{Reply, Request};
use anyhow::Result;
use compass_core::{attribute, path_identity_key, Entry, Store};
use compass_windows::{usn_reason, NtfsRecord, UsnChange, UsnCursor, VolumeSnapshot};
use std::collections::HashSet;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::{LocalFree, HANDLE};
use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_KERNEL_OBJECT};
use windows_sys::Win32::Security::{
    IsWellKnownSid, WinBuiltinAdministratorsSid, WinLocalSystemSid, OWNER_SECURITY_INFORMATION,
    PSID,
};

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
static NEVER_CANCELLED: AtomicBool = AtomicBool::new(false);

fn journal_at(root: &Path) -> VolumeJournal {
    VolumeJournal::new(
        root.to_path_buf(),
        UsnCursor {
            journal_id: 0,
            next_usn: 0,
        },
        VolumeTree::new(root.to_path_buf(), ROOT_ID),
    )
}

fn change(id: u64, parent: u64, name: &str, reason: u32, directory: bool) -> UsnChange {
    UsnChange {
        file_reference_number: id,
        parent_file_reference_number: parent,
        usn: 0,
        reason,
        file_attributes: if directory { attribute::DIRECTORY } else { 0 },
        name: name.into(),
        name_is_unicode: true,
    }
}

fn record(id: u64, parent: u64, name: &str, attributes: u32) -> NtfsRecord {
    NtfsRecord {
        file_reference_number: id,
        parent_file_reference_number: parent,
        name: name.into(),
        name_is_unicode: true,
        attributes,
    }
}

/// Apply records against `roots` with no exclusions, one stat cache per call.
fn apply_all(journal: &mut VolumeJournal, roots: &[PathBuf], records: &[UsnChange]) -> Delta {
    let scope = Scope {
        roots,
        exclusions: &[],
        cancel: &NEVER_CANCELLED,
    };
    let mut delta = Delta::default();
    let mut stat_cache = HashSet::new();
    for record in records {
        apply_usn_change(journal, record, &scope, &mut delta, &mut stat_cache);
    }
    delta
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
fn notices_are_reported_without_making_the_index_incomplete() {
    let mut state = State::new(vec![entry("C:\\w\\a.txt")]);
    state.scan_complete = true;
    state.scan_notices = vec!["skipped 1 entry with a non-Unicode name".into()];
    state.set_notice("non-unicode:c:", Some("skipped 2 changed entries".into()));
    let mut delta = Delta::default();
    delta.notice(Path::new("C:\\w"), "skipped an entry under C:\\w".into());
    state.apply_delta(delta.finish());
    assert!(state.complete());
    assert_eq!(state.warnings().len(), 3);
}

#[test]
fn volume_tree_derives_paths_and_rejects_orphans_and_cycles() {
    let snapshot = VolumeSnapshot {
        volume_root: PathBuf::from("C:\\"),
        root_file_reference_number: 5,
        records: vec![
            record(10, 5, "docs", attribute::DIRECTORY),
            record(11, 10, "a.txt", attribute::ARCHIVE),
            record(12, 99, "orphan.txt", 0),
            record(20, 21, "loop-a", attribute::DIRECTORY),
            record(21, 20, "loop-b", attribute::DIRECTORY),
        ],
    };
    let (mut tree, mut entries, skipped) = VolumeTree::from_snapshot(snapshot, |_| true);
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    let paths: Vec<_> = entries.iter().map(|entry| entry.path.as_str()).collect();
    assert_eq!(paths, vec!["C:\\docs", "C:\\docs\\a.txt"]);
    assert_eq!(skipped, 0);
    assert!(entries[0].is_dir && !entries[1].is_dir);
    assert!(matches!(tree.path_of(20), Err(Unresolved::TooDeep)));
    assert!(matches!(tree.path_of(12), Err(Unresolved::Missing(99))));

    // Renaming a directory is one update; descendants follow automatically.
    tree.insert(10, 5, "papers", true);
    assert_eq!(
        tree.path_of(11).ok(),
        Some(PathBuf::from("C:\\papers\\a.txt"))
    );
}

#[test]
fn non_unicode_names_are_skipped_without_failing_seed_or_replay() {
    let mut bad = record(10, 5, "\u{FFFD}dir", attribute::DIRECTORY);
    bad.name_is_unicode = false;
    let snapshot = VolumeSnapshot {
        volume_root: PathBuf::from("C:\\"),
        root_file_reference_number: 5,
        records: vec![
            bad,
            record(11, 10, "inside.txt", 0),
            record(12, 5, "fine.txt", 0),
        ],
    };
    let (tree, entries, skipped) = VolumeTree::from_snapshot(snapshot, |_| true);
    let paths: Vec<_> = entries.iter().map(|entry| entry.path.as_str()).collect();
    assert_eq!(paths, vec!["C:\\fine.txt"]);
    assert_eq!(skipped, 1);
    assert!(matches!(tree.path_of(11), Err(Unresolved::NonUnicode)));

    let temp = TempDir::new();
    let mut journal = journal_at(&temp.0);
    let mut lossy = change(30, ROOT_ID, "\u{FFFD}.txt", usn_reason::FILE_CREATE, false);
    lossy.name_is_unicode = false;
    let delta = apply_all(&mut journal, std::slice::from_ref(&temp.0), &[lossy]);
    assert!(delta.is_empty());
    assert_eq!(journal.non_unicode.len(), 1);
    assert!(journal.unresolved.is_empty());
}

#[test]
fn short_lived_and_renamed_directories_do_not_fail_replay() {
    let temp = TempDir::new();
    let root = temp.0.clone();
    std::fs::create_dir_all(root.join("final")).unwrap();
    std::fs::write(root.join("final").join("a.txt"), "a").unwrap();
    let mut journal = journal_at(&root);
    // A directory is created, filled, and renamed before the poll reads the
    // journal, so its original path no longer exists. Then a second
    // directory is created, filled, and deleted entirely.
    let delta = apply_all(
        &mut journal,
        std::slice::from_ref(&root),
        &[
            change(10, ROOT_ID, "tmp", usn_reason::FILE_CREATE, true),
            change(11, 10, "a.txt", usn_reason::FILE_CREATE, false),
            change(10, ROOT_ID, "tmp", usn_reason::RENAME_OLD_NAME, true),
            change(10, ROOT_ID, "final", usn_reason::RENAME_NEW_NAME, true),
            change(20, ROOT_ID, "gone", usn_reason::FILE_CREATE, true),
            change(21, 20, "x.txt", usn_reason::FILE_CREATE, false),
            change(21, 20, "x.txt", usn_reason::FILE_DELETE, false),
            change(20, ROOT_ID, "gone", usn_reason::FILE_DELETE, true),
        ],
    );
    assert!(journal.unresolved.is_empty());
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
    let record = change(30, BOGUS_ID, "lost.txt", usn_reason::FILE_CREATE, false);
    let delta = apply_all(&mut journal, std::slice::from_ref(&temp.0), &[record]);
    assert_eq!(journal.unresolved.len(), 1);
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
    journal.tree.insert(2, ROOT_ID, "scope", true);
    let roots = vec![scope.clone()];

    let outside = change(40, ROOT_ID, "other.txt", usn_reason::DATA_EXTEND, false);
    assert!(apply_all(&mut journal, &roots, &[outside]).is_empty());

    let inside = change(41, 2, "in.txt", usn_reason::DATA_EXTEND, false);
    let parts = apply_all(&mut journal, &roots, &[inside]).finish();
    assert_eq!(parts.upserts.len(), 1);
    assert!(path_eq(
        Path::new(&parts.upserts[0].path),
        &scope.join("in.txt")
    ));
}

#[test]
fn repeated_records_in_one_buffer_read_metadata_once() {
    let temp = TempDir::new();
    let file = temp.0.join("log.txt");
    std::fs::write(&file, "x").unwrap();
    let mut journal = journal_at(&temp.0);
    let roots = vec![temp.0.clone()];
    let scope = Scope {
        roots: &roots,
        exclusions: &[],
        cancel: &NEVER_CANCELLED,
    };
    let write = change(50, ROOT_ID, "log.txt", usn_reason::DATA_EXTEND, false);
    let mut delta = Delta::default();
    let mut stat_cache = HashSet::new();
    apply_usn_change(&mut journal, &write, &scope, &mut delta, &mut stat_cache);
    // If the second record re-read metadata, it would now see the file gone.
    std::fs::remove_file(&file).unwrap();
    apply_usn_change(&mut journal, &write, &scope, &mut delta, &mut stat_cache);
    let parts = delta.finish();
    assert_eq!(parts.upserts.len(), 1);
    assert!(parts.removals.is_empty());

    // A new buffer reads metadata again.
    let parts = apply_all(&mut journal, &roots, &[write]).finish();
    assert!(parts.upserts.is_empty());
    assert_eq!(parts.removals.len(), 1);
}

#[test]
fn partial_publish_keeps_other_volumes_cached_results() {
    let shared = Arc::new(RwLock::new(State::new(vec![
        entry("C:\\old\\stale.txt"),
        entry("D:\\keep\\cached.txt"),
    ])));
    publish_partial_volume(
        &shared,
        &[PathBuf::from("C:\\")],
        &[entry("C:\\fresh\\named.txt")],
    );
    let state = shared.read().unwrap();
    let mut paths: Vec<_> = state
        .search
        .active_entries()
        .map(|entry| entry.path.clone())
        .collect();
    paths.sort();
    assert_eq!(paths, vec!["C:\\fresh\\named.txt", "D:\\keep\\cached.txt"]);
    assert!(state.scan_in_progress);
}

#[test]
fn watch_targets_skip_roots_on_journaled_volumes() {
    let journals = vec![VolumeJournal::new(
        PathBuf::from("C:\\"),
        UsnCursor {
            journal_id: 0,
            next_usn: 0,
        },
        VolumeTree::new(PathBuf::from("C:\\"), 5),
    )];
    let roots = vec![PathBuf::from("c:\\Users"), PathBuf::from("D:\\data")];
    assert_eq!(
        watch_targets(&roots, &journals, true),
        vec![PathBuf::from("D:\\data")]
    );
    assert_eq!(watch_targets(&roots, &journals, false), roots);
    assert_eq!(watch_targets(&roots, &[], true), roots);
}

#[test]
fn scanner_stops_promptly_while_a_client_still_holds_a_rebuild_sender() {
    let temp = TempDir::new();
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    for index in 0..20 {
        std::fs::write(root.join(format!("{index}.txt")), "x").unwrap();
    }
    let shared = Arc::new(RwLock::new(State::new(Vec::new())));
    let (scan_tx, scan_rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let scanner = start_scanner(
        Arc::clone(&shared),
        Persistence::new(Store::in_memory().unwrap()),
        scan_rx,
        vec![root.clone()],
        Vec::new(),
        temp.0.join("data"),
        false,
        Arc::clone(&stop),
    )
    .unwrap();
    scan_tx.send(ScanTrigger::Full).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while shared.read().unwrap().search.len() < 21 {
        assert!(Instant::now() < deadline, "initial scan never finished");
        thread::sleep(Duration::from_millis(10));
    }

    // `scan_tx` stays alive, like a pipe client thread blocked on a read.
    stop.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !scanner.is_finished() {
        assert!(
            Instant::now() < deadline,
            "scanner ignored the stop request"
        );
        thread::sleep(Duration::from_millis(10));
    }
    scanner.join().unwrap();
    drop(scan_tx);
}

fn test_pipe_name() -> String {
    format!(r"\\.\pipe\{}", unique("Compass.Test"))
}

/// Run a pipe server on a fresh name; returns the name, stop flag and thread.
fn start_test_server(
    entries: Vec<Entry>,
) -> (String, Arc<AtomicBool>, thread::JoinHandle<Result<()>>) {
    let name = test_pipe_name();
    let shared = Arc::new(RwLock::new(State::new(entries)));
    let (scan_tx, scan_rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let server = {
        let (stop, name) = (Arc::clone(&stop), name.clone());
        thread::spawn(move || {
            let _scan_rx = scan_rx;
            pipe_server(shared, scan_tx, stop, name)
        })
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while connect_wakeup_pipe(&name).is_err() {
        assert!(Instant::now() < deadline, "pipe never became available");
        thread::sleep(Duration::from_millis(10));
    }
    (name, stop, server)
}

fn stop_test_server(name: &str, stop: &AtomicBool, server: thread::JoinHandle<Result<()>>) {
    stop.store(true, Ordering::SeqCst);
    let _ = connect_wakeup_pipe(name);
    server.join().unwrap().unwrap();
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
    let (name, stop, server) = start_test_server(vec![entry("C:\\a\\report.txt")]);
    for _ in 0..50 {
        let _ = connect_wakeup_pipe(&name);
    }
    let Reply::Status(status) = request_on(&name, Request::Status).unwrap() else {
        panic!("expected status");
    };
    assert_eq!(status.indexed_entries, 1);
    assert!(
        !server.is_finished(),
        "listener exited after early disconnects"
    );
    stop_test_server(&name, &stop, server);
}

#[test]
fn concurrent_clients_wait_for_a_free_instance_instead_of_failing() {
    let (name, stop, server) = start_test_server(vec![entry("C:\\a\\report.txt")]);
    let clients: Vec<_> = (0..16)
        .map(|_| {
            let name = name.clone();
            thread::spawn(move || request_on(&name, Request::Status).map(|_| ()))
        })
        .collect();
    for client in clients {
        client.join().unwrap().unwrap();
    }
    stop_test_server(&name, &stop, server);
}

#[test]
fn rebuild_authorization_works_with_an_identification_level_client() {
    let (name, stop, server) = start_test_server(Vec::new());
    match request_on(&name, Request::Rebuild).unwrap() {
        Reply::Ack => {}
        Reply::Error(message) => assert_eq!(message, "administrator privileges are required"),
        other => panic!("unexpected reply {other:?}"),
    }
    stop_test_server(&name, &stop, server);
}

#[test]
fn clients_refuse_pipes_owned_by_untrusted_accounts() {
    let (name, stop, server) = start_test_server(Vec::new());
    let client = open_pipe_client(&name).unwrap();
    let handle = client.as_raw_handle() as HANDLE;
    // Foreground overrides accept a pipe owned by the current user.
    verify_server_owner(handle, true, &name).unwrap();

    // Without that allowance only SYSTEM or Administrators may own the pipe.
    // This test process owns it, so the outcome depends on its elevation.
    let mut owner: PSID = null_mut();
    let mut descriptor = null_mut();
    let status = unsafe {
        GetSecurityInfo(
            handle,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        )
    };
    assert_eq!(status, 0);
    let privileged_owner = unsafe {
        IsWellKnownSid(owner, WinLocalSystemSid) != 0
            || IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0
    };
    unsafe { LocalFree(descriptor as _) };
    let strict = verify_server_owner(handle, false, &name);
    assert_eq!(strict.is_ok(), privileged_owner, "{strict:?}");
    if let Err(err) = strict {
        assert!(err.to_string().contains("refusing to use"));
    }
    drop(client);
    stop_test_server(&name, &stop, server);
}
