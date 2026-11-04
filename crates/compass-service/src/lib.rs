//! Windows service host and local named-pipe IPC for Compass.
//!
//! The pipe is restricted to authenticated local users and rejects remote pipe
//! clients. Search and status are available to local users; rebuild requests
//! are additionally checked against the client's effective Administrators
//! token while identifying it. Clients connect at identification level (the
//! server cannot act as them) and refuse a pipe not owned by SYSTEM or
//! Administrators, so a process squatting the pipe name cannot pose as Compass.

use anyhow::{anyhow, Result};
#[cfg(windows)]
use compass_core::Entry;
use compass_core::SearchRequest;
use serde::{Deserialize, Serialize};
#[cfg(any(windows, test))]
use std::path::PathBuf;

mod log;

#[cfg(windows)]
const PIPE_NAME: &str = r"\\.\pipe\Compass.Index.v1";

/// Argument the installer registers with the Service Control Manager. The
/// service binary also accepts no arguments as SCM mode.
pub const SERVICE_LAUNCH_ARGUMENT: &str = "--service";

/// What a `compass-service` invocation should do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launch {
    Service,
    Foreground,
    Manage(String),
}

/// Parse `compass-service` arguments (excluding the program name).
pub fn parse_launch_args(args: &[String]) -> Result<Launch> {
    match args {
        [] => Ok(Launch::Service),
        [flag] if flag == SERVICE_LAUNCH_ARGUMENT => Ok(Launch::Service),
        [flag] if flag == "--foreground" => Ok(Launch::Foreground),
        [action]
            if ["--install", "--start", "--stop", "--uninstall"].contains(&action.as_str()) =>
        {
            Ok(Launch::Manage(action[2..].to_string()))
        }
        _ => Err(anyhow!(
            "usage: compass-service [--service|--foreground|--install|--start|--stop|--uninstall]"
        )),
    }
}

/// Launch arguments registered for the installed service.
pub fn service_launch_arguments() -> Vec<std::ffi::OsString> {
    vec![SERVICE_LAUNCH_ARGUMENT.into()]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Request {
    Search(Box<SearchRequest>),
    Status,
    Rebuild,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Reply {
    Search(compass_core::Response),
    Status(Status),
    Ack,
    Error(String),
}

#[cfg(windows)]
#[derive(Debug, Serialize, Deserialize)]
enum WireReply {
    Single(Reply),
    SearchStart {
        complete: bool,
        warnings: Vec<String>,
    },
    SearchChunk {
        entries: Vec<Entry>,
    },
    SearchEnd,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Status {
    pub indexed_entries: usize,
    pub complete: bool,
    pub last_scan_unix: Option<i64>,
    pub scan_in_progress: bool,
    pub warnings: Vec<String>,
    /// Why the most recent recovery rescan ran. The rescan itself resolves the
    /// condition, so this is informational and does not affect `complete`.
    #[serde(default)]
    pub last_rescan_reason: Option<String>,
}

/// Send a request to the service's local named pipe and decode one response.
/// The protocol is a four-byte little-endian payload size followed by JSON.
pub fn request(request: Request) -> Result<Reply> {
    platform::request(request)
}

/// Install, start, stop, or uninstall the Windows service.
///
/// Supported actions are `install`, `start`, `stop`, and `uninstall`.
pub fn manage_service(action: &str) -> Result<()> {
    platform::manage_service(action)
}

/// Run the host as a foreground process. This is useful for diagnostics and
/// does not require the Service Control Manager.
pub fn run_foreground() -> Result<()> {
    platform::run_foreground()
}

/// Dispatch the process to the Windows Service Control Manager.
pub fn run_service() -> Result<()> {
    platform::run_service()
}

/// Resolve a configured path once against the current directory, so that
/// exclusion and event filtering always compare absolute paths.
#[cfg(any(windows, test))]
fn absolute(path: PathBuf) -> PathBuf {
    std::path::absolute(&path).unwrap_or(path)
}

#[cfg(windows)]
fn data_dir(foreground: bool) -> Result<PathBuf> {
    if foreground {
        if let Some(path) = std::env::var_os("COMPASS_DATA_DIR") {
            return Ok(absolute(PathBuf::from(path)));
        }
        return Ok(std::env::current_dir()?.join(".compass-dev"));
    }
    let program_data = std::env::var_os("ProgramData")
        .ok_or_else(|| anyhow!("ProgramData environment variable is unavailable"))?;
    Ok(PathBuf::from(program_data).join("Compass"))
}

#[cfg(windows)]
fn store_path(dir: &std::path::Path) -> PathBuf {
    dir.join("index.db")
}

#[cfg(test)]
mod launch_tests {
    use super::*;

    #[test]
    fn installer_launch_arguments_select_service_mode() {
        let args: Vec<String> = service_launch_arguments()
            .into_iter()
            .map(|arg| arg.into_string().unwrap())
            .collect();
        assert_eq!(parse_launch_args(&args).unwrap(), Launch::Service);
    }

    #[test]
    fn launch_arguments_cover_every_mode() {
        let parse = |args: &[&str]| {
            parse_launch_args(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>())
        };
        assert_eq!(parse(&[]).unwrap(), Launch::Service);
        assert_eq!(parse(&["--foreground"]).unwrap(), Launch::Foreground);
        assert_eq!(
            parse(&["--uninstall"]).unwrap(),
            Launch::Manage("uninstall".into())
        );
        assert!(parse(&["--bogus"]).is_err());
        assert!(parse(&["--service", "--foreground"]).is_err());
    }

    #[test]
    fn relative_configured_paths_become_absolute() {
        let resolved = absolute(PathBuf::from("data"));
        assert!(resolved.is_absolute());
        assert_eq!(resolved, std::env::current_dir().unwrap().join("data"));
    }
}

#[cfg(windows)]
mod platform {
    use super::*;
    use anyhow::{bail, Context};
    use compass_core::{attribute, descendant_key_range, path_identity_key, SearchIndex, Store};
    use compass_windows::{
        discover_roots, enumerate_volume, path_from_file_reference, query_usn_cursor,
        replay_usn_journal, scan_with_cancel, usn_reason, volume_root, UsnChange, UsnCursor,
        VolumeSnapshot,
    };
    use notify::{RecommendedWatcher, RecursiveMode, Watcher};
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::ffi::OsStr;
    use std::io::{Read, Write};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
    use std::path::Path;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc, RwLock};
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    use windows_service::service::{
        ServiceAccess, ServiceAction, ServiceActionType, ServiceControl, ServiceControlAccept,
        ServiceErrorControl, ServiceExitCode, ServiceFailureActions, ServiceFailureResetPeriod,
        ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
    };
    use windows_service::service_control_handler::{
        self, ServiceControlHandlerResult, ServiceStatusHandle,
    };
    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
    use windows_service::{define_windows_service, service_dispatcher};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_NO_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        GetSecurityInfo, SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT, SE_KERNEL_OBJECT,
    };
    use windows_sys::Win32::Security::{
        CheckTokenMembership, CreateWellKnownSid, EqualSid, GetTokenInformation, IsWellKnownSid,
        RevertToSelf, TokenUser, WinBuiltinAdministratorsSid, WinLocalSystemSid,
        DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
        PSID, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_GENERIC_READ,
        FILE_WRITE_DATA, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION,
        SECURITY_SQOS_PRESENT,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, ImpersonateNamedPipeClient, WaitNamedPipeW,
        PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES,
        PIPE_WAIT,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    const SERVICE_NAME: &str = "CompassIndexService";
    const SERVICE_DISPLAY_NAME: &str = "Compass Index Service";
    const MAX_MESSAGE: usize = 4 * 1024 * 1024;
    const MAX_STATUS_WARNINGS: usize = 32;
    const RESCAN_INTERVAL: Duration = Duration::from_secs(15 * 60);
    const JOURNAL_POLL_INTERVAL: Duration = Duration::from_secs(2);
    /// Upper bound on journal buffers (1 MiB each) drained per poll, so stop
    /// requests, rebuilds and watcher events are still serviced during bursts.
    const MAX_JOURNAL_READS_PER_POLL: usize = 64;
    const PERSIST_RETRY_INTERVAL: Duration = Duration::from_secs(60);
    /// How long a client waits for a free pipe instance.
    const CLIENT_BUSY_TIMEOUT: Duration = Duration::from_secs(5);
    const STOP_WAIT_HINT: Duration = Duration::from_secs(30);
    const SECURITY_MAX_SID_SIZE: usize = 68;
    /// Deeper parent chains than this are treated as corrupt (or cyclic).
    const MAX_PATH_DEPTH: usize = 1024;

    // Keys for conditions in `State::issues` and `State::notices`.
    const WATCH_ISSUE: &str = "watch:";
    const JOURNAL_ISSUE: &str = "journal:";
    const PERSIST_ISSUE: &str = "persist";
    const CURSOR_ISSUE: &str = "cursors";
    const NON_UNICODE_NOTICE: &str = "non-unicode:";

    type SharedState = Arc<RwLock<State>>;
    type ScanSignal = mpsc::Sender<ScanTrigger>;

    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    struct ServiceConfig {
        #[serde(default)]
        roots: Vec<PathBuf>,
        #[serde(default)]
        exclusions: Vec<PathBuf>,
    }

    #[derive(Debug)]
    enum ScanTrigger {
        Full,
    }

    #[derive(Debug)]
    enum WatchSignal {
        Paths(Vec<PathBuf>),
        Rescan(String),
    }

    /// Live index plus the conditions that decide whether it is complete.
    ///
    /// Completeness combines the last full scan with unresolved conditions
    /// found since. Per-path conditions clear when that path is later indexed
    /// or removed; other conditions clear when their cause succeeds, and every
    /// non-watch condition is reconciled by the next full scan. Notices (such
    /// as skipped non-Unicode names) are reported but never make the index
    /// incomplete: they describe policy, not a coverage gap.
    struct State {
        search: SearchIndex,
        last_scan_unix: Option<i64>,
        last_rescan_reason: Option<String>,
        scan_in_progress: bool,
        scan_complete: bool,
        scan_warnings: Vec<String>,
        scan_notices: Vec<String>,
        /// Keyed by path identity.
        path_issues: BTreeMap<String, String>,
        /// Keyed by category (see the `*_ISSUE` constants).
        issues: BTreeMap<String, String>,
        /// Keyed by path identity.
        path_notices: BTreeMap<String, String>,
        /// Keyed by category (see the `*_NOTICE` constants).
        notices: BTreeMap<String, String>,
    }

    impl State {
        fn new(entries: Vec<Entry>) -> Self {
            Self {
                search: SearchIndex::new(entries),
                last_scan_unix: None,
                last_rescan_reason: None,
                scan_in_progress: false,
                scan_complete: false,
                scan_warnings: Vec::new(),
                scan_notices: Vec::new(),
                path_issues: BTreeMap::new(),
                issues: BTreeMap::new(),
                path_notices: BTreeMap::new(),
                notices: BTreeMap::new(),
            }
        }

        fn complete(&self) -> bool {
            self.scan_complete
                && !self.scan_in_progress
                && self.path_issues.is_empty()
                && self.issues.is_empty()
        }

        fn warnings(&self) -> Vec<String> {
            let total = self.scan_warnings.len()
                + self.issues.len()
                + self.path_issues.len()
                + self.scan_notices.len()
                + self.notices.len()
                + self.path_notices.len();
            let all = self
                .scan_warnings
                .iter()
                .chain(self.issues.values())
                .chain(self.path_issues.values())
                .chain(self.scan_notices.iter())
                .chain(self.notices.values())
                .chain(self.path_notices.values());
            if total <= MAX_STATUS_WARNINGS {
                return all.cloned().collect();
            }
            let mut warnings: Vec<String> = all.take(MAX_STATUS_WARNINGS - 1).cloned().collect();
            warnings.push(format!(
                "{} additional warnings omitted",
                total - (MAX_STATUS_WARNINGS - 1)
            ));
            warnings
        }

        fn status(&self) -> Status {
            Status {
                indexed_entries: self.search.len(),
                complete: self.complete(),
                last_scan_unix: self.last_scan_unix,
                scan_in_progress: self.scan_in_progress,
                warnings: self.warnings(),
                last_rescan_reason: self.last_rescan_reason.clone(),
            }
        }

        fn set_issue(&mut self, key: impl Into<String>, message: Option<String>) {
            set_condition(&mut self.issues, key.into(), message, log::Level::Warn);
        }

        fn set_notice(&mut self, key: impl Into<String>, message: Option<String>) {
            set_condition(&mut self.notices, key.into(), message, log::Level::Info);
        }

        fn apply_delta(&mut self, delta: DeltaParts) {
            for path in &delta.removals {
                let key = path_identity_key(path);
                remove_key_subtree(&mut self.path_issues, &key);
                remove_key_subtree(&mut self.path_notices, &key);
            }
            for entry in &delta.upserts {
                let key = path_identity_key(&entry.path);
                self.path_issues.remove(&key);
                self.path_notices.remove(&key);
            }
            self.search.apply_changes(delta.upserts, &delta.removals);
            for (key, message) in delta.path_issues {
                if self.path_issues.get(&key) != Some(&message) {
                    log::warn(&message);
                }
                self.path_issues.insert(key, message);
            }
            self.path_notices.extend(delta.path_notices);
        }
    }

    /// Insert or clear a keyed condition, logging only actual changes.
    fn set_condition(
        map: &mut BTreeMap<String, String>,
        key: String,
        message: Option<String>,
        level: log::Level,
    ) {
        match message {
            Some(message) => {
                if map.get(&key) != Some(&message) {
                    log::write(level, &message);
                    map.insert(key, message);
                }
            }
            None => {
                if map.remove(&key).is_some() {
                    log::info(&format!("resolved: {key}"));
                }
            }
        }
    }

    fn remove_key_subtree<V>(map: &mut BTreeMap<String, V>, key: &str) {
        map.remove(key);
        let (lower, upper) = descendant_key_range(key);
        let doomed: Vec<String> = map
            .range(lower..upper)
            .map(|(key, _)| key.clone())
            .collect();
        for key in doomed {
            map.remove(&key);
        }
    }

    /// Index changes accumulated in observation order.
    ///
    /// The index and the store apply all removals before all upserts. A
    /// removal therefore discards pending upserts and conditions under the
    /// removed path, which makes that batched application equal to applying
    /// every operation in sequence (a file created and then deleted within one
    /// batch is not resurrected).
    #[derive(Default)]
    struct Delta {
        removals: Vec<String>,
        upserts: BTreeMap<String, Entry>,
        path_issues: BTreeMap<String, String>,
        path_notices: BTreeMap<String, String>,
    }

    struct DeltaParts {
        removals: Vec<String>,
        upserts: Vec<Entry>,
        path_issues: BTreeMap<String, String>,
        path_notices: BTreeMap<String, String>,
    }

    impl Delta {
        fn remove(&mut self, path: &Path) {
            let text = path.to_string_lossy().into_owned();
            let key = path_identity_key(&text);
            remove_key_subtree(&mut self.upserts, &key);
            remove_key_subtree(&mut self.path_issues, &key);
            remove_key_subtree(&mut self.path_notices, &key);
            self.removals.push(text);
        }

        fn upsert(&mut self, entry: Entry) {
            let key = path_identity_key(&entry.path);
            self.path_issues.remove(&key);
            self.path_notices.remove(&key);
            self.upserts.insert(key, entry);
        }

        fn issue(&mut self, path: &Path, message: String) {
            self.path_issues.insert(identity(path), message);
        }

        fn notice(&mut self, path: &Path, message: String) {
            self.path_notices.insert(identity(path), message);
        }

        fn is_empty(&self) -> bool {
            self.removals.is_empty()
                && self.upserts.is_empty()
                && self.path_issues.is_empty()
                && self.path_notices.is_empty()
        }

        fn finish(self) -> DeltaParts {
            DeltaParts {
                removals: self.removals,
                upserts: self.upserts.into_values().collect(),
                path_issues: self.path_issues,
                path_notices: self.path_notices,
            }
        }
    }

    /// What is indexed, plus the cancellation flag for long walks.
    struct Scope<'a> {
        roots: &'a [PathBuf],
        exclusions: &'a [PathBuf],
        cancel: &'a AtomicBool,
    }

    impl Scope<'_> {
        fn contains(&self, path: &Path) -> bool {
            is_index_path(path, self.roots, self.exclusions)
        }

        fn cancelled(&self) -> bool {
            self.cancel.load(Ordering::SeqCst)
        }
    }

    /// The SQLite cache plus whether it has fallen behind the live index.
    struct Persistence {
        store: Store,
        dirty: bool,
        retry_at: Instant,
    }

    impl Persistence {
        fn new(store: Store) -> Self {
            Self {
                store,
                dirty: false,
                retry_at: Instant::now(),
            }
        }

        fn replace_all(&mut self, entries: &[Entry]) -> Result<()> {
            let result = self.store.save_entries(entries);
            self.set_dirty(result.is_err());
            result
        }

        fn set_dirty(&mut self, dirty: bool) {
            self.dirty = dirty;
            if dirty {
                self.retry_at = Instant::now() + PERSIST_RETRY_INTERVAL;
            }
        }

        /// After a failed write the store no longer mirrors memory, so later
        /// deltas cannot be applied to it incrementally. Rewrite it from the
        /// live index, at most once per retry interval.
        fn retry_snapshot(&mut self, shared: &SharedState) {
            if !self.dirty || Instant::now() < self.retry_at {
                return;
            }
            let snapshot: Vec<Entry> = match shared.read() {
                Ok(state) => state.search.active_entries().cloned().collect(),
                Err(_) => return,
            };
            let result = self.store.save_entries(&snapshot);
            self.set_dirty(result.is_err());
            if let Ok(mut state) = shared.write() {
                state.set_issue(
                    PERSIST_ISSUE,
                    result
                        .err()
                        .map(|err| format!("cannot persist index updates; will retry: {err:#}")),
                );
            }
        }
    }

    struct Node {
        parent: u64,
        name: Box<str>,
        /// False when `name` is a lossy stand-in for a non-Unicode name.
        unicode: bool,
    }

    enum Unresolved {
        Missing(u64),
        TooDeep,
        NonUnicode,
    }

    /// Why a journal record could not be given a path.
    #[derive(Debug, PartialEq, Eq)]
    enum Unplaced {
        /// A component is not valid Unicode; skipped by policy.
        NonUnicode,
        /// An ancestor is unknown even to the file system's ID lookup.
        Unknown,
    }

    /// Compact namespace of one NTFS volume: each file reference number maps
    /// to its parent and name. Paths are derived on demand, so renaming a
    /// directory is a single update; metadata lives in the search index.
    /// Nodes stay mapped until a delete record arrives, even when their
    /// metadata cannot be read, so later records under them still resolve.
    struct VolumeTree {
        root: PathBuf,
        root_id: u64,
        nodes: HashMap<u64, Node>,
        /// Paths of directories missing from `nodes`, resolved by file ID.
        anchors: HashMap<u64, PathBuf>,
    }

    impl VolumeTree {
        fn new(root: PathBuf, root_id: u64) -> Self {
            Self {
                root,
                root_id,
                nodes: HashMap::new(),
                anchors: HashMap::new(),
            }
        }

        /// Build the tree. Returns name-only entries for in-scope paths and
        /// the number of in-scope non-Unicode names skipped (each with its
        /// contents).
        fn from_snapshot(
            snapshot: VolumeSnapshot,
            mut in_scope: impl FnMut(&Path) -> bool,
        ) -> (Self, Vec<Entry>, usize) {
            let mut tree = Self::new(snapshot.volume_root, snapshot.root_file_reference_number);
            tree.nodes.reserve(snapshot.records.len());
            let mut attributes = Vec::with_capacity(snapshot.records.len());
            for record in snapshot.records {
                attributes.push((record.file_reference_number, record.attributes));
                tree.nodes.insert(
                    record.file_reference_number,
                    Node {
                        parent: record.parent_file_reference_number,
                        name: record.name.into_boxed_str(),
                        unicode: record.name_is_unicode,
                    },
                );
            }
            let mut directories = HashMap::new();
            let mut entries = Vec::new();
            let mut skipped = 0;
            for (id, attributes) in attributes {
                if id == tree.root_id {
                    continue;
                }
                let node = &tree.nodes[&id];
                let Some(path) = tree
                    .cached_directory_path(node.parent, &mut directories)
                    .map(|parent| parent.join(&*node.name))
                else {
                    continue;
                };
                if !in_scope(&path) {
                    continue;
                }
                if !node.unicode {
                    skipped += 1;
                    continue;
                }
                entries.push(Entry {
                    path: path.to_string_lossy().into_owned(),
                    name: node.name.to_string(),
                    // USN timestamps describe journal events, not file
                    // modification times. Metadata is enriched separately.
                    size: None,
                    created: None,
                    modified: None,
                    is_dir: attributes & attribute::DIRECTORY != 0,
                    attributes,
                });
            }
            (tree, entries, skipped)
        }

        /// Path of a directory, memoized for bulk resolution during seeding.
        /// Directories below a non-Unicode name have no path.
        fn cached_directory_path(
            &self,
            id: u64,
            cache: &mut HashMap<u64, Option<PathBuf>>,
        ) -> Option<PathBuf> {
            let mut chain = Vec::new();
            let mut current = id;
            let mut path = loop {
                if current == self.root_id {
                    break Some(self.root.clone());
                }
                if let Some(cached) = cache.get(&current) {
                    break cached.clone();
                }
                if chain.len() >= MAX_PATH_DEPTH {
                    break None;
                }
                match self.nodes.get(&current) {
                    Some(node) if node.unicode => {
                        chain.push(current);
                        current = node.parent;
                    }
                    _ => break None,
                }
            };
            for id in chain.into_iter().rev() {
                path = path.map(|parent| parent.join(&*self.nodes[&id].name));
                cache.insert(id, path.clone());
            }
            path
        }

        fn path_of(&self, id: u64) -> std::result::Result<PathBuf, Unresolved> {
            let mut names = Vec::new();
            let mut current = id;
            let mut path = loop {
                if current == self.root_id {
                    break self.root.clone();
                }
                if let Some(node) = self.nodes.get(&current) {
                    if !node.unicode {
                        return Err(Unresolved::NonUnicode);
                    }
                    if names.len() >= MAX_PATH_DEPTH {
                        return Err(Unresolved::TooDeep);
                    }
                    names.push(&*node.name);
                    current = node.parent;
                    continue;
                }
                if let Some(anchor) = self.anchors.get(&current) {
                    break anchor.clone();
                }
                return Err(Unresolved::Missing(current));
            };
            for name in names.into_iter().rev() {
                path.push(name);
            }
            Ok(path)
        }

        /// Like `path_of`, but asks the file system for the path of an
        /// unknown ancestor (for example a system directory absent from the
        /// enumeration) and remembers it.
        fn resolve(&mut self, id: u64, volume: &Path) -> std::result::Result<PathBuf, Unplaced> {
            for _ in 0..8 {
                match self.path_of(id) {
                    Ok(path) => return Ok(path),
                    Err(Unresolved::Missing(missing)) => {
                        let path = path_from_file_reference(volume, missing)
                            .map_err(|_| Unplaced::Unknown)?;
                        self.anchors.insert(missing, path);
                    }
                    Err(Unresolved::TooDeep) => return Err(Unplaced::Unknown),
                    Err(Unresolved::NonUnicode) => return Err(Unplaced::NonUnicode),
                }
            }
            Err(Unplaced::Unknown)
        }

        fn insert(&mut self, id: u64, parent: u64, name: &str, unicode: bool) {
            self.anchors.remove(&id);
            self.nodes.insert(
                id,
                Node {
                    parent,
                    name: name.into(),
                    unicode,
                },
            );
        }

        fn remove(&mut self, id: u64) {
            self.nodes.remove(&id);
            self.anchors.remove(&id);
        }
    }

    struct VolumeJournal {
        volume: PathBuf,
        cursor: UsnCursor,
        tree: VolumeTree,
        /// IDs since the last full scan whose path could not be resolved.
        unresolved: HashSet<u64>,
        /// IDs since the last full scan skipped for non-Unicode names.
        non_unicode: HashSet<u64>,
    }

    impl VolumeJournal {
        fn new(volume: PathBuf, cursor: UsnCursor, tree: VolumeTree) -> Self {
            Self {
                volume,
                cursor,
                tree,
                unresolved: HashSet::new(),
                non_unicode: HashSet::new(),
            }
        }
    }

    #[derive(Serialize, Deserialize)]
    struct SavedCursor {
        volume: String,
        journal_id: u64,
        next_usn: i64,
    }

    /// Filesystem notifications for roots the USN journal does not cover.
    struct WatchSet {
        watcher: RecommendedWatcher,
        watched: Vec<PathBuf>,
    }

    impl WatchSet {
        fn sync(&mut self, targets: &[PathBuf], shared: &SharedState) {
            for root in std::mem::take(&mut self.watched) {
                if targets.iter().any(|target| path_eq(target, &root)) {
                    self.watched.push(root);
                } else {
                    let _ = self.watcher.unwatch(&root);
                }
            }
            let mut updates = Vec::new();
            for target in targets {
                let key = watch_issue_key(target);
                if self.watched.iter().any(|root| path_eq(root, target)) {
                    updates.push((key, None));
                    continue;
                }
                match self.watcher.watch(target, RecursiveMode::Recursive) {
                    Ok(()) => {
                        self.watched.push(target.clone());
                        updates.push((key, None));
                    }
                    Err(err) => updates.push((
                        key,
                        Some(format!("cannot watch {}: {err}", target.display())),
                    )),
                }
            }
            if let Ok(mut state) = shared.write() {
                state.issues.retain(|key, _| {
                    !key.starts_with(WATCH_ISSUE)
                        || targets.iter().any(|target| *key == watch_issue_key(target))
                });
                for (key, message) in updates {
                    state.set_issue(key, message);
                }
            }
        }

        fn covers(&self, path: &Path) -> bool {
            self.watched.iter().any(|root| path_is_under(path, root))
        }
    }

    fn watch_issue_key(root: &Path) -> String {
        format!("{WATCH_ISSUE}{}", identity(root))
    }

    /// Roots that need notifications: every root without the NTFS backend,
    /// otherwise only roots on volumes without an active journal.
    fn watch_targets(
        roots: &[PathBuf],
        journals: &[VolumeJournal],
        ntfs_enabled: bool,
    ) -> Vec<PathBuf> {
        roots
            .iter()
            .filter(|root| {
                !ntfs_enabled
                    || !journals.iter().any(|journal| {
                        volume_root(root).is_ok_and(|volume| path_eq(&volume, &journal.volume))
                    })
            })
            .cloned()
            .collect()
    }

    pub(super) fn request(request: Request) -> Result<Reply> {
        let pipe_name =
            std::env::var("COMPASS_PIPE_NAME").unwrap_or_else(|_| PIPE_NAME.to_string());
        request_on(&pipe_name, request)
    }

    fn request_on(pipe_name: &str, request: Request) -> Result<Reply> {
        let mut stream = open_pipe_client(pipe_name)?;
        // A foreground host (reached through a pipe-name override) runs as the
        // user, so its pipe is owned by that user rather than by SYSTEM.
        verify_server_owner(
            stream.as_raw_handle() as HANDLE,
            pipe_name != PIPE_NAME,
            pipe_name,
        )?;
        // Byte-mode pipes already use byte read mode. Changing handle state
        // would require extra attribute-write rights that search clients do not need.
        let payload = serde_json::to_vec(&request).context("serialize service request")?;
        if payload.len() > MAX_MESSAGE {
            bail!("request exceeds the service protocol limit");
        }
        stream
            .write_all(&(payload.len() as u32).to_le_bytes())
            .and_then(|_| stream.write_all(&payload))
            .context("write service request")?;
        read_reply_frames(&mut stream)
    }

    /// Open a client end of the pipe, waiting up to `CLIENT_BUSY_TIMEOUT`
    /// while every instance is serving another client. The connection is at
    /// identification level: the server may check who the caller is (for
    /// rebuild authorization) but cannot act as the caller.
    fn open_pipe_client(pipe_name: &str) -> Result<std::fs::File> {
        let name = wide(pipe_name);
        let deadline = Instant::now() + CLIENT_BUSY_TIMEOUT;
        loop {
            let raw = unsafe {
                CreateFileW(
                    name.as_ptr(),
                    FILE_GENERIC_READ | FILE_WRITE_DATA,
                    0,
                    null(),
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    null_mut(),
                )
            };
            if raw != INVALID_HANDLE_VALUE {
                return Ok(unsafe { std::fs::File::from_raw_handle(raw as RawHandle) });
            }
            let error = std::io::Error::last_os_error();
            let remaining = deadline.saturating_duration_since(Instant::now());
            if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && !remaining.is_zero() {
                let wait = u32::try_from(remaining.as_millis())
                    .unwrap_or(u32::MAX)
                    .max(1);
                unsafe { WaitNamedPipeW(name.as_ptr(), wait) };
                continue;
            }
            return Err(error).context("connect to Compass service pipe");
        }
    }

    /// Refuse a server whose pipe is not owned by SYSTEM or Administrators
    /// (or, when `allow_current_user`, by the calling user).
    fn verify_server_owner(pipe: HANDLE, allow_current_user: bool, pipe_name: &str) -> Result<()> {
        let mut owner: PSID = null_mut();
        let mut descriptor = null_mut();
        let status = unsafe {
            GetSecurityInfo(
                pipe,
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut descriptor,
            )
        };
        if status != 0 {
            return Err(std::io::Error::from_raw_os_error(status as i32))
                .context("read the owner of the Compass service pipe");
        }
        let trusted = unsafe {
            IsWellKnownSid(owner, WinLocalSystemSid) != 0
                || IsWellKnownSid(owner, WinBuiltinAdministratorsSid) != 0
        } || (allow_current_user && is_current_user(owner));
        let owner_text = if trusted {
            String::new()
        } else {
            sid_string(owner)
        };
        unsafe { LocalFree(descriptor as _) };
        if !trusted {
            bail!(
                "refusing to use {pipe_name}: it is owned by {owner_text}, not by SYSTEM or \
                 Administrators, so it may not be the Compass service"
            );
        }
        Ok(())
    }

    fn is_current_user(sid: PSID) -> bool {
        let mut token = null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return false;
        }
        let token = Handle(token);
        // u64 storage keeps TOKEN_USER suitably aligned.
        let mut buffer = vec![0u64; 64];
        let mut needed = 0u32;
        let ok = unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                (buffer.len() * 8) as u32,
                &mut needed,
            )
        };
        if ok == 0 {
            return false;
        }
        let user = unsafe { &*(buffer.as_ptr() as *const TOKEN_USER) };
        unsafe { EqualSid(user.User.Sid, sid) != 0 }
    }

    fn sid_string(sid: PSID) -> String {
        let mut text = null_mut();
        if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
            return "an unknown account".into();
        }
        let length = (0..).take_while(|&i| unsafe { *text.add(i) } != 0).count();
        let value = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, length) });
        unsafe { LocalFree(text as _) };
        value
    }

    pub(super) fn run_foreground() -> Result<()> {
        run_host(None, true)
    }

    pub(super) fn run_service() -> Result<()> {
        service_dispatcher::start(SERVICE_NAME, ffi_service_main)
            .context("start Compass service dispatcher")
    }

    define_windows_service!(ffi_service_main, service_main);

    fn service_main(_args: Vec<std::ffi::OsString>) {
        // run_host logs failures and reports them to the SCM.
        let _ = run_host(Some(SERVICE_NAME), false);
    }

    /// Run the host until stopped. With an SCM status handle, the final
    /// status carries a service-specific exit code on failure, so Windows
    /// records it and applies the configured restart actions.
    fn run_host(service_name: Option<&str>, foreground: bool) -> Result<()> {
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let status_handle = if let Some(name) = service_name {
            let tx = stop_tx.clone();
            let handle = service_control_handler::register(name, move |control| match control {
                ServiceControl::Stop | ServiceControl::Shutdown => {
                    let _ = tx.send(());
                    ServiceControlHandlerResult::NoError
                }
                ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
                _ => ServiceControlHandlerResult::NotImplemented,
            });
            match handle {
                Ok(handle) => Some(handle),
                Err(err) => {
                    let err = anyhow!(err).context("register SCM control handler");
                    log::error(&format!("{err:#}"));
                    return Err(err);
                }
            }
        } else {
            let tx = stop_tx.clone();
            ctrlc::set_handler(move || {
                let _ = tx.send(());
            })
            .context("register foreground Ctrl+C handler")?;
            None
        };
        if let Some(handle) = &status_handle {
            set_service_status(
                handle,
                ServiceState::StartPending,
                ServiceControlAccept::empty(),
                ServiceExitCode::Win32(0),
                1,
                Duration::from_secs(10),
            );
        }
        let result = host(status_handle.as_ref(), stop_tx, stop_rx, foreground);
        if let Err(err) = &result {
            log::error(&format!("Compass host failed: {err:#}"));
        }
        if let Some(handle) = &status_handle {
            let exit_code = match result {
                Ok(()) => ServiceExitCode::Win32(0),
                Err(_) => ServiceExitCode::ServiceSpecific(1),
            };
            set_service_status(
                handle,
                ServiceState::Stopped,
                ServiceControlAccept::empty(),
                exit_code,
                0,
                Duration::ZERO,
            );
        }
        result
    }

    fn host(
        status_handle: Option<&ServiceStatusHandle>,
        stop_tx: mpsc::Sender<()>,
        stop_rx: mpsc::Receiver<()>,
        foreground: bool,
    ) -> Result<()> {
        let dir = data_dir(foreground)?;
        std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        if !foreground {
            protect_directory(&dir, "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")?;
        }
        if let Err(err) = log::init(&dir.join("logs"), foreground) {
            log::warn(&format!("cannot open the service log: {err}"));
        }
        log::info(&format!(
            "Compass {} host starting (version {}, data directory {})",
            if foreground { "foreground" } else { "service" },
            env!("CARGO_PKG_VERSION"),
            dir.display()
        ));
        let store = Store::open(store_path(&dir)).context("open service index store")?;
        let entries = store.load_entries().context("load service index")?;
        let shared = Arc::new(RwLock::new(State::new(entries)));
        let (scan_tx, scan_rx) = mpsc::channel::<ScanTrigger>();
        let config = load_config(&dir, foreground)?;
        let (roots, mut exclusions) = resolve_scopes(config, foreground)?;
        if !exclusions.iter().any(|excluded| path_eq(excluded, &dir)) {
            exclusions.push(dir.clone());
        }
        log::info(&format!(
            "roots: {}; exclusions: {}",
            display_paths(&roots),
            display_paths(&exclusions)
        ));
        let stop = Arc::new(AtomicBool::new(false));
        let scanner_thread = start_scanner(
            Arc::clone(&shared),
            Persistence::new(store),
            scan_rx,
            roots,
            exclusions,
            dir.clone(),
            !foreground,
            Arc::clone(&stop),
        )?;
        let _ = scan_tx.send(ScanTrigger::Full);

        let pipe_name = if foreground {
            std::env::var("COMPASS_PIPE_NAME").unwrap_or_else(|_| PIPE_NAME.to_string())
        } else {
            PIPE_NAME.to_string()
        };

        let pipe_thread = {
            let state = Arc::clone(&shared);
            let pipe_name = pipe_name.clone();
            let stop = Arc::clone(&stop);
            thread::Builder::new()
                .name("compass-pipe".to_string())
                .spawn(move || {
                    let result = pipe_server(state, scan_tx, stop, pipe_name);
                    if result.is_err() {
                        // Without IPC the host is useless: stop it with an error.
                        let _ = stop_tx.send(());
                    }
                    result
                })
                .context("start named pipe listener")?
        };

        if let Some(handle) = status_handle {
            set_service_status(
                handle,
                ServiceState::Running,
                ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
                ServiceExitCode::Win32(0),
                0,
                Duration::ZERO,
            );
        }

        let _ = stop_rx.recv();
        log::info("stop requested");
        let report_stopping = |checkpoint| {
            if let Some(handle) = status_handle {
                set_service_status(
                    handle,
                    ServiceState::StopPending,
                    ServiceControlAccept::empty(),
                    ServiceExitCode::Win32(0),
                    checkpoint,
                    STOP_WAIT_HINT,
                );
            }
        };
        report_stopping(1);
        // Scans and journal replay observe this flag and return promptly;
        // client threads hold nothing the shutdown waits for.
        stop.store(true, Ordering::SeqCst);
        // Wake ConnectNamedPipe so the listener can observe the stop flag.
        let _ = connect_wakeup_pipe(&pipe_name);
        let pipe_result = pipe_thread
            .join()
            .unwrap_or_else(|_| Err(anyhow!("pipe listener panicked")));
        report_stopping(2);
        let _ = scanner_thread.join();
        log::info("stopped");
        pipe_result.context("named pipe listener failed")
    }

    fn display_paths(paths: &[PathBuf]) -> String {
        if paths.is_empty() {
            return "(none)".into();
        }
        paths
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join("; ")
    }

    fn load_config(dir: &Path, foreground: bool) -> Result<ServiceConfig> {
        let path = dir.join("config.json");
        let mut config = if path.is_file() {
            let bytes = std::fs::read(&path).with_context(|| format!("read {}", path.display()))?;
            serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?
        } else {
            ServiceConfig::default()
        };
        if foreground {
            if let Some(roots) = std::env::var_os("COMPASS_ROOTS") {
                config.roots = split_paths(roots.to_string_lossy().as_ref());
            }
            if let Some(exclusions) = std::env::var_os("COMPASS_EXCLUSIONS") {
                config
                    .exclusions
                    .extend(split_paths(exclusions.to_string_lossy().as_ref()));
            }
        }
        config.roots = config.roots.into_iter().map(absolute).collect();
        config.exclusions = config.exclusions.into_iter().map(absolute).collect();
        Ok(config)
    }

    fn split_paths(value: &str) -> Vec<PathBuf> {
        value
            .split(';')
            .filter(|part| !part.trim().is_empty())
            .map(PathBuf::from)
            .collect()
    }

    fn resolve_scopes(
        config: ServiceConfig,
        foreground: bool,
    ) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
        let roots = if !config.roots.is_empty() {
            config.roots
        } else if foreground {
            vec![std::env::current_dir().context("get current directory for foreground scan")?]
        } else {
            discover_roots()
        };
        Ok((roots, config.exclusions))
    }

    #[allow(clippy::too_many_arguments)] // Hands the worker its channels and configuration.
    fn start_scanner(
        shared: SharedState,
        persistence: Persistence,
        scan_rx: mpsc::Receiver<ScanTrigger>,
        roots: Vec<PathBuf>,
        exclusions: Vec<PathBuf>,
        data_directory: PathBuf,
        ntfs_enabled: bool,
        stop: Arc<AtomicBool>,
    ) -> Result<thread::JoinHandle<()>> {
        let (watch_tx, watch_rx) = mpsc::channel::<WatchSignal>();
        let excluded_for_callback = data_directory.clone();
        let watcher: RecommendedWatcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| match event {
                Err(err) => {
                    let _ = watch_tx.send(WatchSignal::Rescan(format!(
                        "filesystem watcher error: {err}"
                    )));
                }
                Ok(event) => {
                    if matches!(event.kind, notify::EventKind::Other) {
                        let _ = watch_tx.send(WatchSignal::Rescan(
                            "filesystem watcher reported possible event loss".into(),
                        ));
                    }
                    let paths: Vec<_> = event
                        .paths
                        .into_iter()
                        .filter(|path| !path.starts_with(&excluded_for_callback))
                        .collect();
                    if !paths.is_empty() {
                        let _ = watch_tx.send(WatchSignal::Paths(paths));
                    }
                }
            })
            .context("create filesystem watcher")?;
        let mut watches = WatchSet {
            watcher,
            watched: Vec::new(),
        };
        // Watch before the first scan so changes during it are not missed.
        // Journaled volumes need no watch: replay starts at a cursor taken
        // before their enumeration.
        let initial_targets: Vec<PathBuf> = roots
            .iter()
            .filter(|root| {
                !ntfs_enabled
                    || volume_root(root)
                        .and_then(|volume| query_usn_cursor(&volume))
                        .is_err()
            })
            .cloned()
            .collect();
        watches.sync(&initial_targets, &shared);
        let thread = thread::Builder::new()
            .name("compass-scanner".into())
            .spawn(move || {
                scanner_loop(Scanner {
                    shared,
                    persistence,
                    roots,
                    exclusions,
                    data_directory,
                    ntfs_enabled,
                    watches,
                    scan_rx,
                    watch_rx,
                    stop,
                });
            })
            .context("start scan worker")?;
        Ok(thread)
    }

    struct Scanner {
        shared: SharedState,
        persistence: Persistence,
        roots: Vec<PathBuf>,
        exclusions: Vec<PathBuf>,
        data_directory: PathBuf,
        ntfs_enabled: bool,
        watches: WatchSet,
        scan_rx: mpsc::Receiver<ScanTrigger>,
        watch_rx: mpsc::Receiver<WatchSignal>,
        stop: Arc<AtomicBool>,
    }

    impl Scanner {
        fn stopping(&self) -> bool {
            self.stop.load(Ordering::SeqCst)
        }

        /// `None` when the scan was cancelled by a stop request.
        fn full_scan(&mut self, reason: Option<String>) -> Option<Vec<VolumeJournal>> {
            let scope = Scope {
                roots: &self.roots,
                exclusions: &self.exclusions,
                cancel: &self.stop,
            };
            let journals = scan_all(
                &self.shared,
                &mut self.persistence,
                &scope,
                &self.data_directory,
                self.ntfs_enabled,
                reason,
            )?;
            let targets = watch_targets(&self.roots, &journals, self.ntfs_enabled);
            self.watches.sync(&targets, &self.shared);
            Some(journals)
        }

        /// Drain the journals in bounded steps, committing each buffer. An
        /// error means a journal could not be read and a rescan is needed.
        fn drain_journals(&mut self, journals: &mut [VolumeJournal]) -> Result<()> {
            let scope = Scope {
                roots: &self.roots,
                exclusions: &self.exclusions,
                cancel: &self.stop,
            };
            let mut cursors_moved = false;
            for _ in 0..MAX_JOURNAL_READS_PER_POLL {
                if scope.cancelled() {
                    break;
                }
                let (delta, moved) = replay_journals(journals, &scope)?;
                commit_delta(&self.shared, &mut self.persistence, delta);
                cursors_moved |= moved;
                if !moved {
                    break;
                }
            }
            record_journal_counts(&self.shared, journals);
            if cursors_moved {
                record_cursor_save(
                    &self.shared,
                    save_journal_cursors(&self.data_directory, journals),
                );
            }
            Ok(())
        }
    }

    fn scanner_loop(mut scanner: Scanner) {
        let mut next_periodic = Instant::now() + RESCAN_INTERVAL;
        let mut next_journal_poll = Instant::now();
        let mut journals = Vec::new();
        loop {
            if scanner.stopping() {
                return;
            }
            let mut full_scan = false;
            let mut rescan_reasons = Vec::new();
            let mut changed_paths = Vec::new();
            match scanner.scan_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(ScanTrigger::Full) => full_scan = true,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            while matches!(scanner.scan_rx.try_recv(), Ok(ScanTrigger::Full)) {
                full_scan = true;
            }
            for signal in scanner.watch_rx.try_iter() {
                match signal {
                    WatchSignal::Paths(paths) => changed_paths.extend(paths),
                    WatchSignal::Rescan(reason) => {
                        full_scan = true;
                        rescan_reasons.push(reason);
                    }
                }
            }
            // Events queued before a root was unwatched (for example once its
            // journal became available) are covered by the journal instead.
            changed_paths.retain(|path| {
                !path.starts_with(&scanner.data_directory) && scanner.watches.covers(path)
            });
            if Instant::now() >= next_periodic {
                full_scan = true;
            }
            if full_scan {
                changed_paths.clear();
                next_periodic = Instant::now() + RESCAN_INTERVAL;
                let reason = (!rescan_reasons.is_empty()).then(|| rescan_reasons.join("; "));
                match scanner.full_scan(reason) {
                    Some(fresh) => journals = fresh,
                    None => return,
                }
                next_journal_poll = Instant::now();
            }
            if !journals.is_empty() && Instant::now() >= next_journal_poll {
                next_journal_poll = Instant::now() + JOURNAL_POLL_INTERVAL;
                if let Err(err) = scanner.drain_journals(&mut journals) {
                    // A replaced or truncated journal invalidates its cursor.
                    match scanner.full_scan(Some(format!(
                        "USN journal replay failed; index rescanned: {err:#}"
                    ))) {
                        Some(fresh) => journals = fresh,
                        None => return,
                    }
                    next_periodic = Instant::now() + RESCAN_INTERVAL;
                    next_journal_poll = Instant::now() + JOURNAL_POLL_INTERVAL;
                }
            }
            if !changed_paths.is_empty() {
                let scope = Scope {
                    roots: &scanner.roots,
                    exclusions: &scanner.exclusions,
                    cancel: &scanner.stop,
                };
                incremental_scan(
                    &scanner.shared,
                    &mut scanner.persistence,
                    &changed_paths,
                    &scope,
                );
            }
            scanner.persistence.retry_snapshot(&scanner.shared);
        }
    }

    #[derive(Default)]
    struct Seed {
        entries: Vec<Entry>,
        warnings: Vec<String>,
        notices: Vec<String>,
        journals: Vec<VolumeJournal>,
        incomplete: bool,
    }

    /// Rebuild the whole index. Returns `None`, publishing nothing, when a
    /// stop request cancelled the scan.
    fn scan_all(
        shared: &SharedState,
        persistence: &mut Persistence,
        scope: &Scope,
        data_directory: &Path,
        ntfs_enabled: bool,
        rescan_reason: Option<String>,
    ) -> Option<Vec<VolumeJournal>> {
        let started = Instant::now();
        match &rescan_reason {
            Some(reason) => log::info(&format!("full scan started: {reason}")),
            None => log::info("full scan started"),
        }
        if let Ok(mut state) = shared.write() {
            state.scan_in_progress = true;
        }
        let mut seed = if ntfs_enabled {
            seed_ntfs(shared, scope)
        } else {
            // Walk order is kept, so results list in a stable order.
            match scan_with_cancel(scope.roots, scope.exclusions, scope.cancel) {
                Ok(result) => Seed {
                    incomplete: !result.warnings.is_empty(),
                    entries: result.entries,
                    warnings: result.warnings,
                    notices: result.notices,
                    journals: Vec::new(),
                },
                Err(err) => Seed {
                    warnings: vec![format!("scan failed: {err:#}")],
                    incomplete: true,
                    ..Seed::default()
                },
            }
        };
        if scope.cancelled() {
            log::info("full scan cancelled by stop request");
            return None;
        }
        if scope.roots.is_empty() {
            seed.warnings
                .push("no scan roots are configured or available".into());
            seed.incomplete = true;
        }
        let persist_error = persistence
            .replace_all(&seed.entries)
            .err()
            .map(|err| format!("failed to persist index; will retry: {err:#}"));
        let indexed = seed.entries.len();
        let warning_count = seed.warnings.len();
        let search = SearchIndex::new(seed.entries);
        if let Ok(mut state) = shared.write() {
            state.search = search;
            state.last_scan_unix = now_unix();
            if rescan_reason.is_some() {
                state.last_rescan_reason = rescan_reason;
            }
            state.scan_warnings = bounded_warnings(seed.warnings);
            state.scan_notices = bounded_warnings(seed.notices);
            state.scan_in_progress = false;
            state.scan_complete = !seed.incomplete;
            // A full scan reconciles every per-path and journal condition.
            // Watch conditions are re-evaluated by the caller's watch sync.
            state.path_issues.clear();
            state.path_notices.clear();
            state.notices.clear();
            state.issues.retain(|key, _| key.starts_with(WATCH_ISSUE));
            state.set_issue(PERSIST_ISSUE, persist_error);
        }
        log::info(&format!(
            "full scan finished in {:.1?}: {indexed} entries, {warning_count} warnings, \
             coverage {}",
            started.elapsed(),
            if seed.incomplete {
                "incomplete"
            } else {
                "complete"
            }
        ));
        record_cursor_save(shared, save_journal_cursors(data_directory, &seed.journals));
        Some(seed.journals)
    }

    fn seed_ntfs(shared: &SharedState, scope: &Scope) -> Seed {
        let mut by_key = HashMap::<String, Entry>::new();
        let mut seed = Seed::default();

        // One enumeration and one journal per volume, however many roots it has.
        let mut volumes: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
        for root in scope.roots {
            match volume_root(root) {
                Ok(volume) => match volumes
                    .iter_mut()
                    .find(|(known, _)| path_eq(known, &volume))
                {
                    Some((_, volume_roots)) => volume_roots.push(root.clone()),
                    None => volumes.push((volume, vec![root.clone()])),
                },
                Err(err) => {
                    seed.warnings.push(format!(
                        "USN unavailable for {}; using watcher and periodic scans: {err:#}",
                        root.display()
                    ));
                    seed_portable(std::slice::from_ref(root), scope, &mut by_key, &mut seed);
                }
            }
        }

        for (volume, volume_roots) in volumes {
            if scope.cancelled() {
                break;
            }
            let cursor = match query_usn_cursor(&volume) {
                Ok(cursor) => cursor,
                Err(err) => {
                    seed.warnings.push(format!(
                        "USN unavailable for {}; using watcher and periodic scans: {err:#}",
                        volume.display()
                    ));
                    seed_portable(&volume_roots, scope, &mut by_key, &mut seed);
                    continue;
                }
            };
            let snapshot = match enumerate_volume(&volume, scope.cancel) {
                Ok(snapshot) => snapshot,
                Err(_) if scope.cancelled() => break,
                Err(err) => {
                    seed.warnings.push(format!(
                        "NTFS seed failed for {}; using filesystem scan: {err:#}",
                        volume.display()
                    ));
                    seed_portable(&volume_roots, scope, &mut by_key, &mut seed);
                    continue;
                }
            };
            let (tree, named, skipped) =
                VolumeTree::from_snapshot(snapshot, |path| scope.contains(path));
            if skipped > 0 {
                seed.notices.push(format!(
                    "skipped {skipped} NTFS entries with non-Unicode names (and their contents) \
                     under {}",
                    volume.display()
                ));
            }

            // Publish names and attributes before the separate metadata walk so
            // large NTFS volumes become searchable while metadata is collected.
            publish_partial_volume(shared, &volume_roots, &named);

            // The MFT pass supplies names and stable IDs. A separate metadata
            // pass enriches size and timestamps without opening file contents.
            // Its non-Unicode notices duplicate the count above.
            let metadata = match scan_with_cancel(&volume_roots, scope.exclusions, scope.cancel) {
                Ok(result) => result,
                Err(err) => {
                    seed.warnings.push(format!(
                        "metadata scan failed for {}: {err:#}",
                        volume.display()
                    ));
                    compass_windows::ScanResult::default()
                }
            };
            if metadata.cancelled {
                break;
            }
            seed.warnings.extend(metadata.warnings);
            let mut metadata_by_key = metadata
                .entries
                .into_iter()
                .map(|entry| (path_identity_key(&entry.path), entry))
                .collect::<HashMap<_, _>>();
            let mut unknown_metadata = 0usize;
            for mut entry in named {
                if scope.cancelled() {
                    break;
                }
                let key = path_identity_key(&entry.path);
                let enriched = match metadata_by_key.remove(&key) {
                    Some(enriched) => Some(enriched),
                    None => match entry_from_path(Path::new(&entry.path), &entry.name, 0) {
                        Ok(enriched) => Some(enriched),
                        // Removed since the enumeration; the journal confirms it.
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                        Err(_) => None,
                    },
                };
                match enriched {
                    Some(enriched) => {
                        entry.size = enriched.size;
                        entry.created = enriched.created;
                        entry.modified = enriched.modified;
                        entry.attributes = enriched.attributes;
                        entry.is_dir = enriched.is_dir;
                    }
                    None if !entry.is_dir => unknown_metadata += 1,
                    None => {}
                }
                by_key.insert(key, entry);
            }
            if unknown_metadata > 0 {
                seed.incomplete = true;
                seed.warnings.push(format!(
                    "metadata is unavailable for {unknown_metadata} NTFS files under {}",
                    volume.display()
                ));
            }
            for (key, entry) in metadata_by_key {
                if scope.contains(Path::new(&entry.path)) {
                    by_key.insert(key, entry);
                }
            }
            seed.journals.push(VolumeJournal::new(volume, cursor, tree));
        }
        seed.entries = by_key.into_values().collect();
        seed
    }

    /// Make one volume's names searchable while keeping every other cached
    /// or already-seeded result. The new index is built without holding the
    /// lock; only the scanner thread modifies the index, so the snapshot
    /// taken under the read lock is still current when it is swapped in.
    fn publish_partial_volume(shared: &SharedState, volume_roots: &[PathBuf], named: &[Entry]) {
        let mut entries: Vec<Entry> = match shared.read() {
            Ok(state) => state
                .search
                .active_entries()
                .filter(|entry| {
                    !volume_roots
                        .iter()
                        .any(|root| path_is_under(Path::new(&entry.path), root))
                })
                .cloned()
                .collect(),
            Err(_) => return,
        };
        entries.extend(named.iter().cloned());
        let search = SearchIndex::new(entries);
        if let Ok(mut state) = shared.write() {
            state.search = search;
            state.scan_in_progress = true;
            state.scan_warnings = vec!["NTFS names loaded; metadata scan is in progress".into()];
        }
    }

    /// Walk `roots` (fallback for volumes without a journal) into `entries`,
    /// recording warnings, notices and incomplete coverage in `seed`.
    fn seed_portable(
        roots: &[PathBuf],
        scope: &Scope,
        entries: &mut HashMap<String, Entry>,
        seed: &mut Seed,
    ) {
        match scan_with_cancel(roots, scope.exclusions, scope.cancel) {
            Ok(result) => {
                seed.incomplete |= !result.warnings.is_empty();
                for entry in result.entries {
                    entries.insert(path_identity_key(&entry.path), entry);
                }
                seed.warnings.extend(result.warnings);
                seed.notices.extend(result.notices);
            }
            Err(err) => {
                seed.warnings.push(format!("scan failed: {err:#}"));
                seed.incomplete = true;
            }
        }
    }

    /// Read one buffer from every journal; returns the delta and whether any
    /// cursor moved (more records may follow).
    fn replay_journals(journals: &mut [VolumeJournal], scope: &Scope) -> Result<(Delta, bool)> {
        let mut delta = Delta::default();
        let mut cursors_moved = false;
        for journal in journals {
            let before = journal.cursor;
            let changes = replay_usn_journal(&journal.volume, &mut journal.cursor)
                .with_context(|| format!("replay USN journal for {}", journal.volume.display()))?;
            cursors_moved |= journal.cursor != before;
            // Every record in one buffer was written before the buffer was
            // read, so one metadata read per unmoved file reflects them all.
            let mut stat_cache = HashSet::new();
            for change in changes {
                apply_usn_change(journal, &change, scope, &mut delta, &mut stat_cache);
            }
        }
        Ok((delta, cursors_moved))
    }

    /// Translate one journal record into tree and index changes. Records are
    /// processed some time after they were written, so the file may already
    /// be gone or renamed; that is normal and later records describe it.
    fn apply_usn_change(
        journal: &mut VolumeJournal,
        change: &UsnChange,
        scope: &Scope,
        delta: &mut Delta,
        stat_cache: &mut HashSet<u64>,
    ) {
        let id = change.file_reference_number;
        let reason = change.reason;
        if reason & usn_reason::RENAME_OLD_NAME != 0 && reason & usn_reason::RENAME_NEW_NAME == 0 {
            // The matching new-name record carries the destination. Until it
            // arrives the tree keeps the source path, which move handling needs.
            return;
        }
        let previous = journal.tree.path_of(id).ok();
        if reason & usn_reason::FILE_DELETE != 0 {
            let path = previous.or_else(|| {
                journal
                    .tree
                    .resolve(change.parent_file_reference_number, &journal.volume)
                    .ok()
                    .map(|parent| parent.join(&change.name))
            });
            if let Some(path) = path {
                if scope.contains(&path) {
                    delta.remove(&path);
                }
            }
            journal.tree.remove(id);
            stat_cache.remove(&id);
            journal.non_unicode.remove(&id);
            return;
        }

        journal.tree.insert(
            id,
            change.parent_file_reference_number,
            &change.name,
            change.name_is_unicode,
        );
        let path = match journal.tree.resolve(id, &journal.volume) {
            Ok(path) => path,
            Err(unplaced) => {
                match unplaced {
                    Unplaced::NonUnicode => journal.non_unicode.insert(id),
                    Unplaced::Unknown => journal.unresolved.insert(id),
                };
                if let Some(previous) = previous.filter(|path| scope.contains(path)) {
                    delta.remove(&previous);
                }
                stat_cache.remove(&id);
                return;
            }
        };
        journal.non_unicode.remove(&id);
        // Exact comparison, so a case-only rename also re-paths descendants.
        let moved_from = previous.filter(|previous| *previous != path);
        if let Some(previous) = &moved_from {
            stat_cache.remove(&id);
            if scope.contains(previous) {
                delta.remove(previous);
            }
        }
        if !scope.contains(&path) {
            return;
        }
        if !stat_cache.insert(id) && moved_from.is_none() {
            return;
        }
        match entry_from_path(&path, &change.name, change.file_attributes) {
            Ok(entry) => {
                let is_dir = entry.is_dir;
                delta.upsert(entry);
                if is_dir && moved_from.is_some() {
                    // Descendants' paths changed (or entered the scope).
                    rescan_into(&path, scope, delta);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => delta.remove(&path),
            Err(error) => {
                delta.remove(&path);
                delta.issue(
                    &path,
                    format!("metadata unavailable for {}: {error}", path.display()),
                );
            }
        }
    }

    /// Index the current contents of `path` (inclusive) into `delta`.
    fn rescan_into(path: &Path, scope: &Scope, delta: &mut Delta) {
        match scan_with_cancel(&[path.to_path_buf()], scope.exclusions, scope.cancel) {
            // Shutting down: the partial walk is discarded with the process.
            Ok(result) if result.cancelled => {}
            Ok(result) => {
                for entry in result.entries {
                    delta.upsert(entry);
                }
                if let Some(summary) = summarize(&result.warnings) {
                    delta.issue(path, summary);
                }
                if let Some(summary) = summarize(&result.notices) {
                    delta.notice(path, summary);
                }
            }
            Err(err) => delta.issue(path, format!("scan {} failed: {err:#}", path.display())),
        }
    }

    fn summarize(messages: &[String]) -> Option<String> {
        let first = messages.first()?;
        Some(match messages.len() {
            1 => first.clone(),
            count => format!("{first} (and {} more)", count - 1),
        })
    }

    fn record_journal_counts(shared: &SharedState, journals: &[VolumeJournal]) {
        if let Ok(mut state) = shared.write() {
            for journal in journals {
                let volume = identity(&journal.volume);
                state.set_issue(
                    format!("{JOURNAL_ISSUE}{volume}"),
                    (!journal.unresolved.is_empty()).then(|| {
                        format!(
                            "{} changed entries under {} could not be placed; the next periodic \
                             scan will reconcile them",
                            journal.unresolved.len(),
                            journal.volume.display()
                        )
                    }),
                );
                state.set_notice(
                    format!("{NON_UNICODE_NOTICE}{volume}"),
                    (!journal.non_unicode.is_empty()).then(|| {
                        format!(
                            "skipped {} changed entries with non-Unicode names under {}",
                            journal.non_unicode.len(),
                            journal.volume.display()
                        )
                    }),
                );
            }
        }
    }

    fn record_cursor_save(shared: &SharedState, result: Result<()>) {
        if let Ok(mut state) = shared.write() {
            state.set_issue(
                CURSOR_ISSUE,
                result
                    .err()
                    .map(|err| format!("cannot save USN cursors: {err:#}")),
            );
        }
    }

    fn entry_from_path(path: &Path, name: &str, attributes: u32) -> std::io::Result<Entry> {
        use std::os::windows::fs::MetadataExt;
        let metadata = std::fs::symlink_metadata(path)?;
        let is_dir = metadata.is_dir();
        Ok(Entry {
            path: path.to_string_lossy().into_owned(),
            name: name.to_string(),
            size: if is_dir { None } else { Some(metadata.len()) },
            created: metadata.created().ok().and_then(system_time_seconds),
            modified: metadata.modified().ok().and_then(system_time_seconds),
            is_dir,
            attributes: if attributes == 0 {
                metadata.file_attributes()
            } else {
                attributes
            },
        })
    }

    fn system_time_seconds(time: SystemTime) -> Option<i64> {
        match time.duration_since(UNIX_EPOCH) {
            Ok(value) => i64::try_from(value.as_secs()).ok(),
            Err(error) => i64::try_from(error.duration().as_secs())
                .ok()
                .map(|seconds| -seconds),
        }
    }

    fn identity(path: &Path) -> String {
        path_identity_key(&path.to_string_lossy())
    }

    fn key_is_under(key: &str, root: &str) -> bool {
        key == root
            || key
                .strip_prefix(root)
                .is_some_and(|rest| rest.starts_with('/') || root.ends_with('/'))
    }

    fn is_index_path(path: &Path, roots: &[PathBuf], exclusions: &[PathBuf]) -> bool {
        let key = identity(path);
        roots.iter().any(|root| key_is_under(&key, &identity(root)))
            && !exclusions
                .iter()
                .any(|excluded| key_is_under(&key, &identity(excluded)))
    }

    fn path_eq(left: &Path, right: &Path) -> bool {
        identity(left) == identity(right)
    }

    fn path_is_under(path: &Path, root: &Path) -> bool {
        key_is_under(&identity(path), &identity(root))
    }

    fn save_journal_cursors(data_directory: &Path, journals: &[VolumeJournal]) -> Result<()> {
        let cursors = journals
            .iter()
            .map(|journal| SavedCursor {
                volume: journal.volume.to_string_lossy().into_owned(),
                journal_id: journal.cursor.journal_id,
                next_usn: journal.cursor.next_usn,
            })
            .collect::<Vec<_>>();
        let bytes = serde_json::to_vec(&cursors).context("serialize USN cursors")?;
        let path = data_directory.join("usn-cursors.json");
        let temporary = data_directory.join("usn-cursors.json.tmp");
        std::fs::write(&temporary, bytes).context("write USN cursor file")?;
        std::fs::rename(&temporary, &path).context("replace USN cursor file")?;
        Ok(())
    }

    /// Persist a delta, then apply it to the live index. The live index is
    /// updated even when persistence fails; the store is then rewritten from
    /// it by `Persistence::retry_snapshot`.
    fn commit_delta(shared: &SharedState, persistence: &mut Persistence, delta: Delta) {
        if delta.is_empty() {
            return;
        }
        let delta = delta.finish();
        let mut persist_error = None;
        if !persistence.dirty {
            if let Err(err) = persistence
                .store
                .apply_changes(&delta.upserts, &delta.removals)
            {
                persistence.set_dirty(true);
                persist_error = Some(format!("cannot persist index updates; will retry: {err:#}"));
            }
        }
        if let Ok(mut state) = shared.write() {
            state.apply_delta(delta);
            state.last_scan_unix = now_unix();
            if persist_error.is_some() {
                state.set_issue(PERSIST_ISSUE, persist_error);
            }
        }
    }

    fn incremental_scan(
        shared: &SharedState,
        persistence: &mut Persistence,
        changed_paths: &[PathBuf],
        scope: &Scope,
    ) {
        let mut delta = Delta::default();
        for path in dedupe_paths(changed_paths, scope.roots, scope.exclusions) {
            if scope.cancelled() {
                return;
            }
            match std::fs::symlink_metadata(&path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    delta.remove(&path);
                    continue;
                }
                Err(error) => {
                    delta.issue(&path, format!("cannot read {}: {error}", path.display()));
                    continue;
                }
                Ok(_) => {}
            }
            delta.remove(&path);
            rescan_into(&path, scope, &mut delta);
        }
        commit_delta(shared, persistence, delta);
    }

    fn dedupe_paths(paths: &[PathBuf], roots: &[PathBuf], exclusions: &[PathBuf]) -> Vec<PathBuf> {
        let mut sorted: Vec<_> = paths
            .iter()
            .filter(|path| {
                !exclusions
                    .iter()
                    .any(|excluded| path_is_under(path, excluded))
                    && !roots.iter().any(|root| path_eq(path, root))
            })
            .cloned()
            .collect();
        sorted.sort_by_key(|path| path.components().count());
        let mut result: Vec<PathBuf> = Vec::new();
        for path in sorted {
            if !result.iter().any(|parent| path_is_under(&path, parent)) {
                result.push(path);
            }
        }
        result
    }

    fn now_unix() -> Option<i64> {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|d| d.as_secs() as i64)
    }

    fn bounded_warnings(mut warnings: Vec<String>) -> Vec<String> {
        if warnings.len() > MAX_STATUS_WARNINGS {
            let omitted = warnings.len() - (MAX_STATUS_WARNINGS - 1);
            warnings.truncate(MAX_STATUS_WARNINGS - 1);
            warnings.push(format!("{omitted} additional warnings omitted"));
        }
        warnings
    }

    /// Connect and immediately disconnect, waking a listener blocked in
    /// `ConnectNamedPipe`.
    fn connect_wakeup_pipe(pipe_name: &str) -> Result<()> {
        open_pipe_client(pipe_name).map(drop)
    }

    /// Wait for a client on `pipe`. `Ok(false)` means a client connected and
    /// closed before the wait began (ERROR_NO_DATA): the instance is unusable
    /// but the listener is healthy.
    fn accept_client(pipe: &Handle) -> std::io::Result<bool> {
        if unsafe { ConnectNamedPipe(pipe.0, null_mut()) } != 0 {
            return Ok(true);
        }
        match unsafe { GetLastError() } {
            ERROR_PIPE_CONNECTED => Ok(true),
            ERROR_NO_DATA => Ok(false),
            code => Err(std::io::Error::from_raw_os_error(code as i32)),
        }
    }

    fn pipe_server(
        shared: SharedState,
        scan_tx: ScanSignal,
        stop: Arc<AtomicBool>,
        pipe_name: String,
    ) -> Result<()> {
        let mut first_instance = true;
        let mut failures = 0u32;
        while !stop.load(Ordering::SeqCst) {
            let pipe = match create_pipe(&pipe_name, first_instance) {
                Ok(pipe) => pipe,
                // The first instance fails when another process owns the name;
                // refusing to continue is the squatting protection.
                Err(err) if first_instance => return Err(err),
                Err(err) => {
                    listener_backoff(&mut failures, &err);
                    continue;
                }
            };
            first_instance = false;
            match accept_client(&pipe) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(err) => {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    listener_backoff(
                        &mut failures,
                        &anyhow!(err).context("connect named pipe client"),
                    );
                    continue;
                }
            }
            let state = Arc::clone(&shared);
            let scan = scan_tx.clone();
            let spawned = thread::Builder::new()
                .name("compass-pipe-client".into())
                .spawn(move || {
                    let _ = serve_client(pipe, state, scan);
                });
            match spawned {
                Ok(_) => failures = 0,
                Err(err) => listener_backoff(
                    &mut failures,
                    &anyhow!(err).context("spawn pipe client handler"),
                ),
            }
        }
        Ok(())
    }

    /// Transient listener failures must not stop IPC for the life of the
    /// process; back off (up to about 1.6 s) and keep serving.
    fn listener_backoff(failures: &mut u32, error: &anyhow::Error) {
        *failures = failures.saturating_add(1);
        log::warn(&format!(
            "pipe listener error (attempt {failures}): {error:#}"
        ));
        thread::sleep(Duration::from_millis(50u64 << (*failures).min(5)));
    }

    fn create_pipe(pipe_name: &str, first_instance: bool) -> Result<Handle> {
        // Authenticated Users can query; client-token authorization below
        // limits rebuild to elevated Administrators. Remote clients are also
        // rejected by PIPE_REJECT_REMOTE_CLIENTS.
        let mut descriptor = null_mut();
        // Local authenticated users can read and write the pipe data only.
        // Rebuild authorization is checked separately against the caller token.
        // Foreground hosts must be able to create subsequent pipe instances
        // as the object owner; clients receive data access without instance creation.
        let sddl = wide("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;0x0012008b;;;AU)");
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error()).context("build named pipe ACL");
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let name = wide(pipe_name);
        let open_mode = if first_instance {
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            PIPE_ACCESS_DUPLEX
        };
        let raw = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                open_mode,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
                0,
                &attributes,
            )
        };
        unsafe { LocalFree(descriptor as _) };
        if raw == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error()).context("create named pipe");
        }
        Ok(Handle(raw))
    }

    fn serve_client(pipe: Handle, shared: SharedState, scan_tx: ScanSignal) -> Result<()> {
        let raw = pipe.0;
        std::mem::forget(pipe);
        let mut stream = unsafe { std::fs::File::from_raw_handle(raw as RawHandle) };
        let mut size = [0u8; 4];
        stream.read_exact(&mut size).context("read request size")?;
        let size = u32::from_le_bytes(size) as usize;
        if size > MAX_MESSAGE {
            return write_reply(
                &mut stream,
                &Reply::Error("request exceeds protocol limit".into()),
            );
        }
        let mut body = vec![0; size];
        stream.read_exact(&mut body).context("read request")?;
        let request: Request = match serde_json::from_slice(&body) {
            Ok(value) => value,
            Err(err) => {
                return write_reply(
                    &mut stream,
                    &Reply::Error(format!("invalid request: {err}")),
                )
            }
        };
        let reply = match request {
            Request::Search(query) => {
                let state = shared
                    .read()
                    .map_err(|_| anyhow!("service state lock poisoned"))?;
                match state.search.search(&query) {
                    Ok(entries) => Reply::Search(compass_core::Response {
                        entries,
                        complete: state.complete(),
                        warnings: state.warnings(),
                    }),
                    Err(err) => Reply::Error(format!("search failed: {err:#}")),
                }
            }
            Request::Status => {
                let state = shared
                    .read()
                    .map_err(|_| anyhow!("service state lock poisoned"))?;
                Reply::Status(state.status())
            }
            Request::Rebuild => match client_is_administrator(pipe_handle_from_file(&stream)) {
                Ok(true) => {
                    log::info("rebuild requested by an administrator");
                    let _ = scan_tx.send(ScanTrigger::Full);
                    Reply::Ack
                }
                Ok(false) => Reply::Error("administrator privileges are required".into()),
                Err(err) => Reply::Error(format!("unable to authorize rebuild: {err:#}")),
            },
        };
        write_reply(&mut stream, &reply)
    }

    // File::as_raw_handle is exposed through this helper to keep ownership in
    // the File while Windows APIs use the underlying named pipe handle.
    fn pipe_handle_from_file(file: &std::fs::File) -> HANDLE {
        file.as_raw_handle() as HANDLE
    }

    /// Check the client's token for Administrators membership. Clients connect
    /// at identification level, which is sufficient for this check.
    fn client_is_administrator(pipe: HANDLE) -> Result<bool> {
        let mut sid = [0u8; SECURITY_MAX_SID_SIZE];
        let mut sid_len = sid.len() as u32;
        if unsafe {
            CreateWellKnownSid(
                WinBuiltinAdministratorsSid,
                null_mut(),
                sid.as_mut_ptr().cast(),
                &mut sid_len,
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error()).context("create Administrators SID");
        }
        if unsafe { ImpersonateNamedPipeClient(pipe) } == 0 {
            return Err(std::io::Error::last_os_error()).context("identify pipe client");
        }
        let mut is_member = 0;
        let result =
            unsafe { CheckTokenMembership(null_mut(), sid.as_mut_ptr().cast(), &mut is_member) };
        let auth_error = if result == 0 {
            Some(std::io::Error::last_os_error())
        } else {
            None
        };
        unsafe { RevertToSelf() };
        if let Some(err) = auth_error {
            return Err(err).context("check Administrators membership");
        }
        Ok(is_member != 0)
    }

    fn write_reply(stream: &mut impl Write, reply: &Reply) -> Result<()> {
        match reply {
            Reply::Search(response) => {
                write_frame(
                    stream,
                    &WireReply::SearchStart {
                        complete: response.complete,
                        warnings: response.warnings.clone(),
                    },
                )?;
                let empty_size =
                    serde_json::to_vec(&WireReply::SearchChunk { entries: vec![] })?.len();
                let mut batch = Vec::new();
                let mut batch_bytes = 0usize;
                for entry in &response.entries {
                    let entry_bytes = serde_json::to_vec(entry)?.len();
                    let added = entry_bytes + usize::from(!batch.is_empty());
                    if empty_size + batch_bytes + added > MAX_MESSAGE {
                        if batch.is_empty() {
                            return Err(anyhow!("a search entry exceeds the IPC frame limit"));
                        }
                        write_frame(
                            stream,
                            &WireReply::SearchChunk {
                                entries: std::mem::take(&mut batch),
                            },
                        )?;
                        batch_bytes = 0;
                    }
                    if empty_size + entry_bytes > MAX_MESSAGE {
                        return Err(anyhow!("a search entry exceeds the IPC frame limit"));
                    }
                    batch_bytes += entry_bytes + usize::from(!batch.is_empty());
                    batch.push(entry.clone());
                }
                if !batch.is_empty() {
                    write_frame(stream, &WireReply::SearchChunk { entries: batch })?;
                }
                write_frame(stream, &WireReply::SearchEnd)
            }
            other => write_frame(stream, &WireReply::Single(other.clone())),
        }
    }

    fn write_frame(stream: &mut impl Write, frame: &WireReply) -> Result<()> {
        let payload = serde_json::to_vec(frame).context("serialize service reply frame")?;
        if payload.len() > MAX_MESSAGE {
            return Err(anyhow!("service reply frame exceeds the protocol limit"));
        }
        stream.write_all(&(payload.len() as u32).to_le_bytes())?;
        stream.write_all(&payload)?;
        Ok(())
    }

    fn read_reply_frames(stream: &mut impl Read) -> Result<Reply> {
        let mut search: Option<(Vec<Entry>, bool, Vec<String>)> = None;
        loop {
            let mut size = [0u8; 4];
            stream
                .read_exact(&mut size)
                .context("read service reply size")?;
            let size = u32::from_le_bytes(size) as usize;
            if size > MAX_MESSAGE {
                bail!("service reply frame exceeds the protocol limit");
            }
            let mut data = vec![0; size];
            stream
                .read_exact(&mut data)
                .context("read service reply frame")?;
            let frame: WireReply =
                serde_json::from_slice(&data).context("decode service reply frame")?;
            match frame {
                WireReply::Single(reply) if search.is_none() => return Ok(reply),
                WireReply::SearchStart { complete, warnings } if search.is_none() => {
                    search = Some((Vec::new(), complete, warnings));
                }
                WireReply::SearchChunk { entries } => {
                    let Some((results, _, _)) = search.as_mut() else {
                        bail!("received a search chunk before its start frame");
                    };
                    results.extend(entries);
                }
                WireReply::SearchEnd => {
                    let Some((entries, complete, warnings)) = search.take() else {
                        bail!("received a search end frame without a start frame");
                    };
                    return Ok(Reply::Search(compass_core::Response {
                        entries,
                        complete,
                        warnings,
                    }));
                }
                _ => bail!("invalid service reply frame sequence"),
            }
        }
    }

    fn protect_directory(dir: &Path, sddl: &str) -> Result<()> {
        let path = wide(dir.as_os_str());
        let sddl = wide(sddl);
        let mut descriptor = null_mut();
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        } == 0
        {
            return Err(std::io::Error::last_os_error()).context("create service directory ACL");
        }
        use windows_sys::Win32::Security::GetSecurityDescriptorDacl;
        let mut present = 0;
        let mut defaulted = 0;
        let mut dacl = null_mut();
        let ok = unsafe {
            GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted)
        };
        let status = if ok == 0 || present == 0 {
            unsafe { GetLastError() }
        } else {
            unsafe {
                SetNamedSecurityInfoW(
                    path.as_ptr() as *mut _,
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    null_mut(),
                    null_mut(),
                    dacl,
                    null_mut(),
                )
            }
        };
        unsafe { LocalFree(descriptor as _) };
        if status != 0 {
            return Err(std::io::Error::from_raw_os_error(status as i32))
                .context("set service directory ACL");
        }
        Ok(())
    }

    fn set_service_status(
        handle: &ServiceStatusHandle,
        state: ServiceState,
        controls: ServiceControlAccept,
        exit_code: ServiceExitCode,
        checkpoint: u32,
        wait_hint: Duration,
    ) {
        let _ = handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: controls,
            exit_code,
            checkpoint,
            wait_hint,
            process_id: None,
        });
    }

    pub(super) fn manage_service(action: &str) -> Result<()> {
        let manager = ServiceManager::local_computer(
            None::<&str>,
            ServiceManagerAccess::CONNECT
                | ServiceManagerAccess::CREATE_SERVICE
                | ServiceManagerAccess::ENUMERATE_SERVICE,
        )
        .context("connect to Service Control Manager")?;
        match action.to_ascii_lowercase().as_str() {
            "install" => install_service(&manager),
            "start" => {
                let service = manager
                    .open_service(
                        SERVICE_NAME,
                        ServiceAccess::START | ServiceAccess::QUERY_STATUS,
                    )
                    .context("open Compass service")?;
                service
                    .start(&[] as &[&OsStr])
                    .context("start Compass service")
            }
            "stop" => {
                let service = manager
                    .open_service(
                        SERVICE_NAME,
                        ServiceAccess::STOP | ServiceAccess::QUERY_STATUS,
                    )
                    .context("open Compass service")?;
                stop_service(&service)
            }
            "uninstall" => {
                if let Ok(service) = manager.open_service(
                    SERVICE_NAME,
                    ServiceAccess::STOP | ServiceAccess::DELETE | ServiceAccess::QUERY_STATUS,
                ) {
                    stop_service(&service)?;
                    service.delete().context("delete Compass service")?;
                }
                Ok(())
            }
            other => bail!(
                "unknown service action `{other}`; expected install, start, stop, or uninstall"
            ),
        }
    }

    fn stop_service(service: &windows_service::service::Service) -> Result<()> {
        use windows_service::service::ServiceState;
        let current = service
            .query_status()
            .context("query Compass service status")?;
        if current.current_state == ServiceState::Stopped {
            return Ok(());
        }
        let _ = service.stop().context("send stop to Compass service")?;
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            let status = service
                .query_status()
                .context("wait for Compass service to stop")?;
            if status.current_state == ServiceState::Stopped {
                return Ok(());
            }
            if std::time::Instant::now() >= deadline {
                bail!("timed out waiting for Compass service to stop");
            }
            thread::sleep(Duration::from_millis(200));
        }
    }

    fn install_service(manager: &ServiceManager) -> Result<()> {
        if manager
            .open_service(SERVICE_NAME, ServiceAccess::QUERY_STATUS)
            .is_ok()
        {
            bail!("Compass service is already installed; uninstall it before reinstalling");
        }
        let program_files = std::env::var_os("ProgramFiles")
            .ok_or_else(|| anyhow!("ProgramFiles is unavailable"))?;
        let install_dir = PathBuf::from(program_files).join("Compass");
        std::fs::create_dir_all(&install_dir)
            .with_context(|| format!("create {}", install_dir.display()))?;
        let current = std::env::current_exe().context("find current executable")?;
        let source_service = if current
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("compass-service.exe"))
        {
            current.clone()
        } else {
            current
                .parent()
                .ok_or_else(|| anyhow!("current executable has no parent directory"))?
                .join("compass-service.exe")
        };
        if !source_service.is_file() {
            bail!("service executable not found at {}; install from the Compass distribution directory", source_service.display());
        }
        let service_exe = install_dir.join("compass-service.exe");
        protect_directory(
            &install_dir,
            "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)",
        )?;
        if source_service != service_exe {
            std::fs::copy(&source_service, &service_exe)
                .with_context(|| format!("copy service to {}", service_exe.display()))?;
        }
        let source_cli = if current
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("compass.exe"))
        {
            Some(current.clone())
        } else {
            current
                .parent()
                .map(|p| p.join("compass.exe"))
                .filter(|p| p.is_file())
        };
        if let Some(cli) = source_cli {
            let target = install_dir.join("compass.exe");
            if cli != target {
                std::fs::copy(cli, target).context("copy Compass CLI")?;
            }
        }
        let info = ServiceInfo {
            name: SERVICE_NAME.into(),
            display_name: SERVICE_DISPLAY_NAME.into(),
            service_type: ServiceType::OWN_PROCESS,
            start_type: ServiceStartType::AutoStart,
            error_control: ServiceErrorControl::Normal,
            executable_path: service_exe,
            launch_arguments: service_launch_arguments(),
            dependencies: vec![],
            account_name: None,
            account_password: None,
        };
        let service = manager
            .create_service(
                &info,
                ServiceAccess::START
                    | ServiceAccess::STOP
                    | ServiceAccess::QUERY_STATUS
                    | ServiceAccess::DELETE
                    | ServiceAccess::CHANGE_CONFIG,
            )
            .context("install Compass service")?;
        service
            .update_failure_actions(ServiceFailureActions {
                reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86_400)),
                reboot_msg: None,
                command: None,
                actions: Some(vec![
                    ServiceAction {
                        action_type: ServiceActionType::Restart,
                        delay: Duration::from_secs(5),
                    },
                    ServiceAction {
                        action_type: ServiceActionType::Restart,
                        delay: Duration::from_secs(30),
                    },
                ]),
            })
            .context("configure Compass service recovery")?;
        service
            .set_failure_actions_on_non_crash_failures(true)
            .context("configure Compass service recovery for failures")?;
        let dir = data_dir(false)?;
        std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        protect_directory(&dir, "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")?;
        service
            .start(&[] as &[&OsStr])
            .context("start Compass service")?;
        Ok(())
    }

    struct Handle(HANDLE);
    // Ownership of each pipe HANDLE moves to exactly one client thread; the
    // Win32 handle itself is safe to transfer between threads.
    unsafe impl Send for Handle {}

    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
        value.as_ref().encode_wide().chain(Some(0)).collect()
    }

    #[cfg(test)]
    mod tests;
}

#[cfg(not(windows))]
mod platform {
    use super::*;

    fn unsupported() -> anyhow::Error {
        anyhow!("Compass service host is supported only on Windows")
    }
    pub(super) fn request(_: Request) -> Result<Reply> {
        Err(unsupported())
    }
    pub(super) fn manage_service(_: &str) -> Result<()> {
        Err(unsupported())
    }
    pub(super) fn run_foreground() -> Result<()> {
        Err(unsupported())
    }
    pub(super) fn run_service() -> Result<()> {
        Err(unsupported())
    }
}
