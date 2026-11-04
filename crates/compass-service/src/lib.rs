//! Windows service host and local named-pipe IPC for Compass.
//!
//! The pipe is restricted to authenticated local users and rejects remote pipe
//! clients. Search and status are available to local users; rebuild requests
//! are additionally checked against the client's effective Administrators
//! token while impersonating it.

use anyhow::{anyhow, Context, Result};
use compass_core::{Entry, SearchRequest};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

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

fn data_dir(foreground: bool) -> Result<PathBuf> {
    #[cfg(windows)]
    {
        if foreground {
            if let Some(path) = std::env::var_os("COMPASS_DATA_DIR") {
                return Ok(PathBuf::from(path));
            }
            return Ok(std::env::current_dir()?.join(".compass-dev"));
        }
        let program_data = std::env::var_os("ProgramData")
            .ok_or_else(|| anyhow!("ProgramData environment variable is unavailable"))?;
        Ok(PathBuf::from(program_data).join("Compass"))
    }
    #[cfg(not(windows))]
    {
        if foreground {
            if let Some(path) = std::env::var_os("COMPASS_DATA_DIR") {
                return Ok(PathBuf::from(path));
            }
            return Ok(std::env::current_dir()?.join(".compass-dev"));
        }
        let data = std::env::var_os("LOCALAPPDATA")
            .or_else(|| std::env::var_os("HOME"))
            .ok_or_else(|| anyhow!("neither LOCALAPPDATA nor HOME is available"))?;
        Ok(PathBuf::from(data).join("Compass"))
    }
}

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
}

#[cfg(windows)]
mod platform {
    use super::*;
    use anyhow::bail;
    use compass_core::{attribute, descendant_key_range, path_identity_key, SearchIndex, Store};
    use compass_windows::{
        discover_roots, enumerate_volume, path_from_file_reference, query_usn_cursor,
        replay_usn_journal, scan, usn_reason, volume_root, UsnChange, UsnCursor, VolumeSnapshot,
    };
    use notify::{RecommendedWatcher, RecursiveMode, Watcher};
    use std::collections::{BTreeMap, HashMap};
    use std::ffi::OsStr;
    use std::io::{Read, Write};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{FromRawHandle, RawHandle};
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
    use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
    use windows_service::{define_windows_service, service_dispatcher};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, HANDLE,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SetNamedSecurityInfoW,
        SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        CheckTokenMembership, CreateWellKnownSid, RevertToSelf, WinBuiltinAdministratorsSid,
        DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, SECURITY_ATTRIBUTES,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX,
    };
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, ImpersonateNamedPipeClient, PIPE_READMODE_BYTE,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
    };

    const SERVICE_NAME: &str = "CompassIndexService";
    const SERVICE_DISPLAY_NAME: &str = "Compass Index Service";
    const MAX_MESSAGE: usize = 4 * 1024 * 1024;
    const MAX_STATUS_WARNINGS: usize = 32;
    const RESCAN_INTERVAL: Duration = Duration::from_secs(15 * 60);
    const JOURNAL_POLL_INTERVAL: Duration = Duration::from_secs(2);
    const PERSIST_RETRY_INTERVAL: Duration = Duration::from_secs(60);
    const SECURITY_MAX_SID_SIZE: usize = 68;
    /// Deeper parent chains than this are treated as corrupt (or cyclic).
    const MAX_PATH_DEPTH: usize = 1024;

    // Keys for conditions in `State::issues`.
    const WATCH_ISSUE: &str = "watch:";
    const JOURNAL_ISSUE: &str = "journal:";
    const PERSIST_ISSUE: &str = "persist";
    const CURSOR_ISSUE: &str = "cursors";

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
    /// non-watch condition is reconciled by the next full scan.
    struct State {
        search: SearchIndex,
        last_scan_unix: Option<i64>,
        last_rescan_reason: Option<String>,
        scan_in_progress: bool,
        scan_complete: bool,
        scan_warnings: Vec<String>,
        /// Keyed by path identity.
        path_issues: BTreeMap<String, String>,
        /// Keyed by category (see the `*_ISSUE` constants).
        issues: BTreeMap<String, String>,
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
                path_issues: BTreeMap::new(),
                issues: BTreeMap::new(),
            }
        }

        fn complete(&self) -> bool {
            self.scan_complete
                && !self.scan_in_progress
                && self.path_issues.is_empty()
                && self.issues.is_empty()
        }

        fn warnings(&self) -> Vec<String> {
            let total = self.scan_warnings.len() + self.issues.len() + self.path_issues.len();
            let all = self
                .scan_warnings
                .iter()
                .chain(self.issues.values())
                .chain(self.path_issues.values());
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
            let key = key.into();
            match message {
                Some(message) => {
                    self.issues.insert(key, message);
                }
                None => {
                    self.issues.remove(&key);
                }
            }
        }

        fn apply_delta(&mut self, delta: DeltaParts) {
            for path in &delta.removals {
                remove_key_subtree(&mut self.path_issues, &path_identity_key(path));
            }
            for entry in &delta.upserts {
                self.path_issues.remove(&path_identity_key(&entry.path));
            }
            self.search.apply_changes(delta.upserts, &delta.removals);
            self.path_issues.extend(delta.path_issues);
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
    /// removal therefore discards pending upserts and issues under the removed
    /// path, which makes that batched application equal to applying every
    /// operation in sequence (a file created and then deleted within one batch
    /// is not resurrected).
    #[derive(Default)]
    struct Delta {
        removals: Vec<String>,
        upserts: BTreeMap<String, Entry>,
        path_issues: BTreeMap<String, String>,
    }

    struct DeltaParts {
        removals: Vec<String>,
        upserts: Vec<Entry>,
        path_issues: BTreeMap<String, String>,
    }

    impl Delta {
        fn remove(&mut self, path: &Path) {
            let text = path.to_string_lossy().into_owned();
            let key = path_identity_key(&text);
            remove_key_subtree(&mut self.upserts, &key);
            remove_key_subtree(&mut self.path_issues, &key);
            self.removals.push(text);
        }

        fn upsert(&mut self, entry: Entry) {
            let key = path_identity_key(&entry.path);
            self.path_issues.remove(&key);
            self.upserts.insert(key, entry);
        }

        fn issue(&mut self, path: &Path, message: String) {
            self.path_issues
                .insert(path_identity_key(&path.to_string_lossy()), message);
        }

        fn is_empty(&self) -> bool {
            self.removals.is_empty() && self.upserts.is_empty() && self.path_issues.is_empty()
        }

        fn finish(self) -> DeltaParts {
            DeltaParts {
                removals: self.removals,
                upserts: self.upserts.into_values().collect(),
                path_issues: self.path_issues,
            }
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
    }

    enum Unresolved {
        Missing(u64),
        TooDeep,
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

        /// Build the tree and return name-only entries for in-scope paths.
        fn from_snapshot(
            snapshot: VolumeSnapshot,
            mut in_scope: impl FnMut(&Path) -> bool,
        ) -> (Self, Vec<Entry>) {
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
                    },
                );
            }
            let mut directories = HashMap::new();
            let mut entries = Vec::new();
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
            (tree, entries)
        }

        /// Path of a directory, memoized for bulk resolution during seeding.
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
                    Some(node) => {
                        chain.push(current);
                        current = node.parent;
                    }
                    None => break None,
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
        fn resolve(&mut self, id: u64, volume: &Path) -> Option<PathBuf> {
            for _ in 0..8 {
                match self.path_of(id) {
                    Ok(path) => return Some(path),
                    Err(Unresolved::Missing(missing)) => {
                        let path = path_from_file_reference(volume, missing).ok()?;
                        self.anchors.insert(missing, path);
                    }
                    Err(Unresolved::TooDeep) => return None,
                }
            }
            None
        }

        fn insert(&mut self, id: u64, parent: u64, name: &str) {
            self.anchors.remove(&id);
            self.nodes.insert(
                id,
                Node {
                    parent,
                    name: name.into(),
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
        /// Records since the last full scan whose path could not be resolved.
        unresolved: usize,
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
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_WRITE_DATA, OPEN_EXISTING,
        };

        let name = wide(pipe_name);
        let raw = unsafe {
            CreateFileW(
                name.as_ptr(),
                FILE_GENERIC_READ | FILE_WRITE_DATA,
                0,
                null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                null_mut(),
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error()).context("connect to Compass service pipe");
        }
        // Byte-mode pipes already use byte read mode. Changing handle state
        // would require extra attribute-write rights that search clients do not need.
        let payload = serde_json::to_vec(&request).context("serialize service request")?;
        if payload.len() > MAX_MESSAGE {
            unsafe { CloseHandle(raw) };
            bail!("request exceeds the service protocol limit");
        }
        let mut stream = unsafe { std::fs::File::from_raw_handle(raw as RawHandle) };
        stream
            .write_all(&(payload.len() as u32).to_le_bytes())
            .and_then(|_| stream.write_all(&payload))
            .context("write service request")?;
        read_reply_frames(&mut stream)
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
        if let Err(err) = run_host(Some(SERVICE_NAME), false) {
            eprintln!("Compass service failed: {err:#}");
        }
    }

    fn run_host(service_name: Option<&str>, foreground: bool) -> Result<()> {
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let status_handle = if let Some(name) = service_name {
            let tx = stop_tx.clone();
            Some(
                service_control_handler::register(name, move |control| match control {
                    ServiceControl::Stop | ServiceControl::Shutdown => {
                        let _ = tx.send(());
                        ServiceControlHandlerResult::NoError
                    }
                    _ => ServiceControlHandlerResult::NotImplemented,
                })
                .context("register SCM control handler")?,
            )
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
            );
        }

        let dir = data_dir(foreground)?;
        std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        if !foreground {
            protect_directory(&dir, "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)")?;
        }
        let store = Store::open(store_path(&dir)).context("open service index store")?;
        let entries = store.load_entries().context("load service index")?;
        let shared = Arc::new(RwLock::new(State::new(entries)));
        let (scan_tx, scan_rx) = mpsc::channel::<ScanTrigger>();
        let config = load_config(&dir, foreground)?;
        let (roots, mut exclusions) = resolve_scopes(config, foreground)?;
        if !exclusions.contains(&dir) {
            exclusions.push(dir.clone());
        }
        let scanner_thread = start_scanner(
            Arc::clone(&shared),
            Persistence::new(store),
            scan_rx,
            roots,
            exclusions,
            dir.clone(),
            !foreground,
        )?;
        let _ = scan_tx.send(ScanTrigger::Full);

        let pipe_name = if foreground {
            std::env::var("COMPASS_PIPE_NAME").unwrap_or_else(|_| PIPE_NAME.to_string())
        } else {
            PIPE_NAME.to_string()
        };

        if let Some(handle) = &status_handle {
            set_service_status(
                handle,
                ServiceState::Running,
                ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
            );
        }

        let pipe_stop = Arc::new(AtomicBool::new(false));
        let pipe_thread = {
            let state = Arc::clone(&shared);
            let scan = scan_tx;
            let pipe_name = pipe_name.clone();
            let stop = Arc::clone(&pipe_stop);
            thread::Builder::new()
                .name("compass-pipe".to_string())
                .spawn(move || {
                    if let Err(err) = pipe_server(state, scan, stop, pipe_name) {
                        eprintln!("Compass pipe server stopped: {err:#}");
                    }
                })
                .context("start named pipe listener")?
        };

        let _ = stop_rx.recv();
        pipe_stop.store(true, Ordering::SeqCst);
        // Wake ConnectNamedPipe so the listener can observe the stop flag.
        let _ = connect_wakeup_pipe(&pipe_name);
        let _ = pipe_thread.join();
        let _ = scanner_thread.join();
        if let Some(handle) = status_handle {
            set_service_status(
                &handle,
                ServiceState::Stopped,
                ServiceControlAccept::empty(),
            );
        }
        Ok(())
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

    fn start_scanner(
        shared: SharedState,
        persistence: Persistence,
        scan_rx: mpsc::Receiver<ScanTrigger>,
        roots: Vec<PathBuf>,
        exclusions: Vec<PathBuf>,
        data_directory: PathBuf,
        ntfs_enabled: bool,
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
    }

    impl Scanner {
        fn full_scan(&mut self, reason: Option<String>) -> Vec<VolumeJournal> {
            let journals = scan_all(
                &self.shared,
                &mut self.persistence,
                &self.roots,
                &self.exclusions,
                &self.data_directory,
                self.ntfs_enabled,
                reason,
            );
            let targets = watch_targets(&self.roots, &journals, self.ntfs_enabled);
            self.watches.sync(&targets, &self.shared);
            journals
        }
    }

    fn scanner_loop(mut scanner: Scanner) {
        let mut next_periodic = Instant::now() + RESCAN_INTERVAL;
        let mut next_journal_poll = Instant::now();
        let mut journals = Vec::new();
        loop {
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
                journals = scanner.full_scan(reason);
                next_journal_poll = Instant::now();
            }
            if !journals.is_empty() && Instant::now() >= next_journal_poll {
                next_journal_poll = Instant::now() + JOURNAL_POLL_INTERVAL;
                match replay_journals(&mut journals, &scanner.roots, &scanner.exclusions) {
                    Ok((delta, cursors_moved)) => {
                        commit_delta(&scanner.shared, &mut scanner.persistence, delta);
                        record_unresolved(&scanner.shared, &journals);
                        if cursors_moved {
                            record_cursor_save(
                                &scanner.shared,
                                save_journal_cursors(&scanner.data_directory, &journals),
                            );
                        }
                    }
                    Err(err) => {
                        // A replaced or truncated journal invalidates its cursor.
                        journals = scanner.full_scan(Some(format!(
                            "USN journal replay failed; index rescanned: {err:#}"
                        )));
                        next_periodic = Instant::now() + RESCAN_INTERVAL;
                        next_journal_poll = Instant::now() + JOURNAL_POLL_INTERVAL;
                    }
                }
            }
            if !changed_paths.is_empty() {
                incremental_scan(
                    &scanner.shared,
                    &mut scanner.persistence,
                    &changed_paths,
                    &scanner.roots,
                    &scanner.exclusions,
                );
            }
            scanner.persistence.retry_snapshot(&scanner.shared);
        }
    }

    struct Seed {
        entries: Vec<Entry>,
        warnings: Vec<String>,
        journals: Vec<VolumeJournal>,
        incomplete: bool,
    }

    fn scan_all(
        shared: &SharedState,
        persistence: &mut Persistence,
        roots: &[PathBuf],
        exclusions: &[PathBuf],
        data_directory: &Path,
        ntfs_enabled: bool,
        rescan_reason: Option<String>,
    ) -> Vec<VolumeJournal> {
        if let Ok(mut state) = shared.write() {
            state.scan_in_progress = true;
        }
        let mut seed = if ntfs_enabled {
            seed_ntfs(shared, roots, exclusions)
        } else {
            match scan(roots, exclusions) {
                Ok(result) => Seed {
                    incomplete: !result.warnings.is_empty(),
                    entries: result.entries,
                    warnings: result.warnings,
                    journals: Vec::new(),
                },
                Err(err) => Seed {
                    entries: Vec::new(),
                    warnings: vec![format!("scan failed: {err:#}")],
                    journals: Vec::new(),
                    incomplete: true,
                },
            }
        };
        if roots.is_empty() {
            seed.warnings
                .push("no scan roots are configured or available".into());
            seed.incomplete = true;
        }
        let persist_error = persistence
            .replace_all(&seed.entries)
            .err()
            .map(|err| format!("failed to persist index; will retry: {err:#}"));
        let search = SearchIndex::new(seed.entries);
        if let Ok(mut state) = shared.write() {
            state.search = search;
            state.last_scan_unix = now_unix();
            if rescan_reason.is_some() {
                state.last_rescan_reason = rescan_reason;
            }
            state.scan_warnings = bounded_warnings(seed.warnings);
            state.scan_in_progress = false;
            state.scan_complete = !seed.incomplete;
            // A full scan reconciles every per-path and journal condition.
            // Watch conditions are re-evaluated by the caller's watch sync.
            state.path_issues.clear();
            state.issues.retain(|key, _| key.starts_with(WATCH_ISSUE));
            state.set_issue(PERSIST_ISSUE, persist_error);
        }
        record_cursor_save(shared, save_journal_cursors(data_directory, &seed.journals));
        seed.journals
    }

    fn seed_ntfs(shared: &SharedState, roots: &[PathBuf], exclusions: &[PathBuf]) -> Seed {
        let mut by_key = HashMap::<String, Entry>::new();
        let mut warnings = Vec::new();
        let mut journals = Vec::new();
        let mut incomplete = false;

        // One enumeration and one journal per volume, however many roots it has.
        let mut volumes: Vec<(PathBuf, Vec<PathBuf>)> = Vec::new();
        for root in roots {
            match volume_root(root) {
                Ok(volume) => match volumes
                    .iter_mut()
                    .find(|(known, _)| path_eq(known, &volume))
                {
                    Some((_, volume_roots)) => volume_roots.push(root.clone()),
                    None => volumes.push((volume, vec![root.clone()])),
                },
                Err(err) => {
                    warnings.push(format!(
                        "USN unavailable for {}; using watcher and periodic scans: {err:#}",
                        root.display()
                    ));
                    incomplete |= seed_portable(
                        std::slice::from_ref(root),
                        exclusions,
                        &mut by_key,
                        &mut warnings,
                    );
                }
            }
        }

        for (volume, volume_roots) in volumes {
            let cursor = match query_usn_cursor(&volume) {
                Ok(cursor) => cursor,
                Err(err) => {
                    warnings.push(format!(
                        "USN unavailable for {}; using watcher and periodic scans: {err:#}",
                        volume.display()
                    ));
                    incomplete |=
                        seed_portable(&volume_roots, exclusions, &mut by_key, &mut warnings);
                    continue;
                }
            };
            let snapshot = match enumerate_volume(&volume) {
                Ok(snapshot) => snapshot,
                Err(err) => {
                    warnings.push(format!(
                        "NTFS seed failed for {}; using filesystem scan: {err:#}",
                        volume.display()
                    ));
                    incomplete |=
                        seed_portable(&volume_roots, exclusions, &mut by_key, &mut warnings);
                    continue;
                }
            };
            let (tree, named) =
                VolumeTree::from_snapshot(snapshot, |path| is_index_path(path, roots, exclusions));

            // Publish names and attributes before the separate metadata walk so
            // large NTFS volumes become searchable while metadata is collected.
            for entry in &named {
                by_key.insert(path_identity_key(&entry.path), entry.clone());
            }
            publish_partial_seed(shared, by_key.values().cloned().collect());

            // The MFT pass supplies names and stable IDs. A separate metadata
            // pass enriches size and timestamps without opening file contents.
            let metadata = match scan(&volume_roots, exclusions) {
                Ok(result) => result,
                Err(err) => {
                    warnings.push(format!(
                        "metadata scan failed for {}: {err:#}",
                        volume.display()
                    ));
                    compass_windows::ScanResult::default()
                }
            };
            warnings.extend(metadata.warnings);
            let mut metadata_by_key = metadata
                .entries
                .into_iter()
                .map(|entry| (path_identity_key(&entry.path), entry))
                .collect::<HashMap<_, _>>();
            let mut unknown_metadata = 0usize;
            for mut entry in named {
                let key = path_identity_key(&entry.path);
                let enriched = match metadata_by_key.remove(&key) {
                    Some(enriched) => Some(enriched),
                    None => match entry_from_path(Path::new(&entry.path), &entry.name, 0) {
                        Ok(enriched) => Some(enriched),
                        // Removed since the enumeration; the journal confirms it.
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                            by_key.remove(&key);
                            continue;
                        }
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
                incomplete = true;
                warnings.push(format!(
                    "metadata is unavailable for {unknown_metadata} NTFS files under {}",
                    volume.display()
                ));
            }
            for (key, entry) in metadata_by_key {
                if is_index_path(Path::new(&entry.path), roots, exclusions) {
                    by_key.insert(key, entry);
                }
            }
            journals.push(VolumeJournal {
                volume,
                cursor,
                tree,
                unresolved: 0,
            });
        }
        Seed {
            entries: by_key.into_values().collect(),
            warnings,
            journals,
            incomplete,
        }
    }

    fn publish_partial_seed(shared: &SharedState, entries: Vec<Entry>) {
        if let Ok(mut state) = shared.write() {
            state.search = SearchIndex::new(entries);
            state.scan_in_progress = true;
            state.scan_warnings = vec!["NTFS names loaded; metadata scan is in progress".into()];
        }
    }

    /// Returns whether coverage is incomplete.
    fn seed_portable(
        roots: &[PathBuf],
        exclusions: &[PathBuf],
        entries: &mut HashMap<String, Entry>,
        warnings: &mut Vec<String>,
    ) -> bool {
        match scan(roots, exclusions) {
            Ok(result) => {
                let incomplete = !result.warnings.is_empty();
                for entry in result.entries {
                    entries.insert(path_identity_key(&entry.path), entry);
                }
                warnings.extend(result.warnings);
                incomplete
            }
            Err(err) => {
                warnings.push(format!("scan failed: {err:#}"));
                true
            }
        }
    }

    /// Replay every journal; returns the delta and whether any cursor moved.
    fn replay_journals(
        journals: &mut [VolumeJournal],
        roots: &[PathBuf],
        exclusions: &[PathBuf],
    ) -> Result<(Delta, bool)> {
        let mut delta = Delta::default();
        let mut cursors_moved = false;
        for journal in journals {
            let before = journal.cursor;
            let changes = replay_usn_journal(&journal.volume, &mut journal.cursor)
                .with_context(|| format!("replay USN journal for {}", journal.volume.display()))?;
            cursors_moved |= journal.cursor != before;
            for change in changes {
                apply_usn_change(journal, &change, roots, exclusions, &mut delta);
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
        roots: &[PathBuf],
        exclusions: &[PathBuf],
        delta: &mut Delta,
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
                    .map(|parent| parent.join(&change.name))
            });
            if let Some(path) = path {
                if is_index_path(&path, roots, exclusions) {
                    delta.remove(&path);
                }
            }
            journal.tree.remove(id);
            return;
        }

        journal
            .tree
            .insert(id, change.parent_file_reference_number, &change.name);
        let Some(path) = journal.tree.resolve(id, &journal.volume) else {
            journal.unresolved += 1;
            if let Some(previous) = previous.filter(|path| is_index_path(path, roots, exclusions)) {
                delta.remove(&previous);
            }
            return;
        };
        // Exact comparison, so a case-only rename also re-paths descendants.
        let moved_from = previous.filter(|previous| *previous != path);
        if let Some(previous) = &moved_from {
            if is_index_path(previous, roots, exclusions) {
                delta.remove(previous);
            }
        }
        if !is_index_path(&path, roots, exclusions) {
            return;
        }
        match entry_from_path(&path, &change.name, change.file_attributes) {
            Ok(entry) => {
                let is_dir = entry.is_dir;
                delta.upsert(entry);
                if is_dir && moved_from.is_some() {
                    // Descendants' paths changed (or entered the scope).
                    rescan_into(&path, exclusions, delta);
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
    fn rescan_into(path: &Path, exclusions: &[PathBuf], delta: &mut Delta) {
        match scan(&[path.to_path_buf()], exclusions) {
            Ok(result) => {
                for entry in result.entries {
                    delta.upsert(entry);
                }
                if let Some(summary) = summarize_warnings(&result.warnings) {
                    delta.issue(path, summary);
                }
            }
            Err(err) => delta.issue(path, format!("scan {} failed: {err:#}", path.display())),
        }
    }

    fn summarize_warnings(warnings: &[String]) -> Option<String> {
        let first = warnings.first()?;
        Some(match warnings.len() {
            1 => first.clone(),
            count => format!("{first} (and {} more)", count - 1),
        })
    }

    fn record_unresolved(shared: &SharedState, journals: &[VolumeJournal]) {
        if let Ok(mut state) = shared.write() {
            for journal in journals.iter().filter(|journal| journal.unresolved > 0) {
                let message = format!(
                    "{} USN records under {} could not be placed; the next periodic scan will reconcile them",
                    journal.unresolved,
                    journal.volume.display()
                );
                state.set_issue(
                    format!("{JOURNAL_ISSUE}{}", identity(&journal.volume)),
                    Some(message),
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
        roots: &[PathBuf],
        exclusions: &[PathBuf],
    ) {
        let mut delta = Delta::default();
        for path in dedupe_paths(changed_paths, roots, exclusions) {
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
            rescan_into(&path, exclusions, &mut delta);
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

    fn connect_wakeup_pipe(pipe_name: &str) -> Result<()> {
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_WRITE_DATA, OPEN_EXISTING,
        };
        let name = wide(pipe_name);
        let raw = unsafe {
            CreateFileW(
                name.as_ptr(),
                FILE_GENERIC_READ | FILE_WRITE_DATA,
                0,
                null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                null_mut(),
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error()).context("wake named pipe listener");
        }
        unsafe { CloseHandle(raw) };
        Ok(())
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
        eprintln!("Compass pipe listener error (attempt {failures}): {error:#}");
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
        use std::os::windows::io::AsRawHandle;
        file.as_raw_handle() as HANDLE
    }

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
            return Err(std::io::Error::last_os_error()).context("impersonate pipe client");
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
        handle: &windows_service::service_control_handler::ServiceStatusHandle,
        state: ServiceState,
        controls: ServiceControlAccept,
    ) {
        let _ = handle.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: controls,
            exit_code: ServiceExitCode::Win32(0),
            checkpoint: 0,
            wait_hint: Duration::from_secs(5),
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
