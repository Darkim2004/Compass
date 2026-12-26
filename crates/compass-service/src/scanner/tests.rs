use super::*;
use crate::drives::Probed;
use crate::state::State;
use crate::test_support::{directory_link, rename_with_retry, TempDir};
use crate::units::units_of;
use crate::volume::VolumeTree;
use crate::watch::{Changed, Stage, RECOVERY_RETRY};
use compass_core::condition::code;
use compass_core::{SearchRequest, Store};
use compass_windows::{file_reference_number, volume_root, UsnCursor};
use std::sync::{Mutex, RwLock};

#[cfg(windows)]
mod drives;
mod encrypted;
mod journals;
#[cfg(not(windows))]
mod linked;
mod links;
#[cfg(not(windows))]
mod mounts;
#[cfg(not(windows))]
mod names;
mod not_unicode;
mod plan;
#[cfg(windows)]
mod removal;
mod start;
mod watch_loss;
mod watched;

fn keys(units: &[Unit]) -> BTreeSet<String> {
    units.iter().map(|unit| unit.key.clone()).collect()
}

fn fingerprint(n: u32) -> Fingerprint {
    Fingerprint {
        guid: format!("\\\\?\\volume{{{n:08x}-0000-0000-0000-000000000000}}\\"),
        serial: n,
    }
}

fn follow_until_quiet(scanner: &mut Scanner) {
    let mut quiet_since = Instant::now();
    while quiet_since.elapsed() < Duration::from_millis(300) {
        let mut scan = None;
        let (_, paths) = scanner.take_in(None, &mut Vec::new(), &mut scan);
        assert_eq!(scan, None, "the watch lost changes");
        if !paths.is_empty() {
            scanner.apply_watched(&paths);
            quiet_since = Instant::now();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn watched_scanner(
    roots: Vec<PathBuf>,
    data: PathBuf,
    refuse: impl FnMut(&Path) -> bool + Send + 'static,
) -> (Scanner, SharedState) {
    let (attached, units) = Attached::start(Roots::Listed(roots.clone()), false);
    let shared: SharedState = Arc::new(RwLock::new(State::new(Vec::new())));
    shared.write().unwrap().set_units(units.clone());
    shared
        .write()
        .unwrap()
        .set_missing(attached.missing_conditions());
    let (mut watches, watch_rx) = WatchSet::new(data.clone(), WatchLimits::default());
    watches.refuse_with(refuse);
    let (_scan_tx, scan_rx) = mpsc::channel();
    let scanner = Scanner {
        shared: Arc::clone(&shared),
        persistence: Persistence::new(Store::in_memory().unwrap()),
        coverage: OwnedScope {
            roots: units.iter().flat_map(|unit| unit.roots.clone()).collect(),
            exclusions: Vec::new(),
            stop: Arc::new(AtomicBool::new(false)),
        },
        units,
        data_directory: data,
        ntfs_enabled: false,
        create_journals: false,
        watches,
        scan_rx,
        watch_rx,
        unreadable: UnreadableRetry::default(),
        attached,
        unreachable_journals: BTreeSet::new(),
        next_drive_poll: Instant::now(),
        parked_unit_resumed: false,
        held: BTreeSet::new(),
        being_removed: BTreeSet::new(),
        unloaded: BTreeSet::new(),
        held_back_reasons: Vec::new(),
        unverified: BTreeMap::new(),
        undecided: BTreeSet::new(),
        waiting_arrivals: Vec::new(),
        staged: BTreeMap::new(),
        caught_up: BTreeSet::new(),
        encrypted: EncryptedFolders::default(),
    };
    (scanner, shared)
}

fn found_complete(shared: &SharedState, names: &[&str]) -> Vec<usize> {
    let state = shared.read().unwrap();
    let status = state.status();
    assert!(status.complete, "{:?}", status.conditions);
    assert!(status.conditions.is_empty(), "{:?}", status.conditions);
    names
        .iter()
        .map(|name| {
            let request = SearchRequest {
                query: Some((*name).into()),
                ..SearchRequest::default()
            };
            state.query(&request).unwrap().entries.len()
        })
        .collect()
}

#[cfg(windows)]
fn another_volume_on(volume: &Path) -> Probed {
    Probed {
        mounted: vec![(
            volume.to_path_buf(),
            compass_windows::VolumeIdentity {
                guid: Some("\\\\?\\Volume{00000000-0000-0000-0000-0000000000ff}\\".into()),
                serial: 0xff,
                root_id: 1,
                journal: compass_windows::JournalState::Absent,
            },
        )],
        ..Probed::default()
    }
}

fn scanned_root(temp: &TempDir) -> (Scanner, SharedState, PathBuf) {
    let root = temp.0.join("root");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("here.txt"), "x").unwrap();
    let (mut scanner, shared) = watched_scanner(vec![root], temp.0.join("data"), |_| false);
    assert!(scanner
        .rebuild(Plan::All, Vec::new(), None)
        .unwrap()
        .is_empty());
    assert_eq!(found_complete(&shared, &["here.txt"]), [1]);
    let volume = scanner.units[0].volume.clone();
    (scanner, shared, volume)
}

#[cfg(windows)]
fn as_it_is(volume: &Path) -> Probed {
    Probed {
        mounted: vec![(
            volume.to_path_buf(),
            compass_windows::volume_identity(volume, false).unwrap(),
        )],
        ..Probed::default()
    }
}

#[cfg(windows)]
fn unclear(volume: &Path) -> Probed {
    Probed {
        unclear: vec![volume.to_path_buf()],
        ..Probed::default()
    }
}

#[cfg(not(windows))]
fn as_it_is(_volume: &Path) -> Probed {
    Probed::default()
}

fn outstanding(shared: &SharedState) -> (Vec<String>, bool) {
    let status = shared.read().unwrap().status();
    let codes = status.conditions.into_iter().map(|c| c.code).collect();
    (codes, status.complete)
}

#[test]
fn a_journal_that_cannot_be_read_is_told_with_the_volume_it_is_on() {
    let temp = TempDir::new();
    let (scanner, shared) = watched_scanner(Vec::new(), temp.0.join("data"), |_| false);
    let mut journals: Vec<_> = ["C:\\", "E:\\"]
        .map(|volume| {
            let cursor = UsnCursor {
                journal_id: 1,
                next_usn: 0,
            };
            VolumeJournal::new(volume.into(), cursor, VolumeTree::new(volume.into(), 5))
        })
        .into();
    scanner.journal_failed(&mut journals, 1, &anyhow::anyhow!("gone"));
    let status = shared.read().unwrap().status();
    let told = status
        .conditions
        .iter()
        .find(|condition| condition.code == code::JOURNAL_READ_FAILED);
    assert_eq!(told.unwrap().path.as_deref(), Some("E:\\"));
    assert_eq!(journals[0].volume(), Path::new("C:\\"));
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
        Roots::Listed(vec![root.clone()]),
        Vec::new(),
        temp.0.join("data"),
        false,
        false,
        Arc::clone(&stop),
    )
    .unwrap();
    scan_tx.send(ScanTrigger::Full).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while shared.read().unwrap().status().indexed_entries < 21 {
        assert!(Instant::now() < deadline, "initial scan never finished");
        thread::sleep(Duration::from_millis(10));
    }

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
