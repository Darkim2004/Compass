//! Windows service host and local named-pipe IPC for Compass.
//!
//! The pipe is restricted to authenticated local users and rejects remote pipe
//! clients. Search and status are available to local users; rebuild requests
//! are additionally checked against the client's effective Administrators
//! token while impersonating it.

use anyhow::{anyhow, Context, Result};
use compass_core::{Entry, SearchIndex, SearchRequest, Store};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const PIPE_NAME: &str = r"\\.\pipe\Compass.Index.v1";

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
}

struct State {
    entries: Vec<Entry>,
    search: SearchIndex,
    last_scan_unix: Option<i64>,
    scan_in_progress: bool,
    complete: bool,
    warnings: Vec<String>,
}

impl State {
    fn new(entries: Vec<Entry>) -> Self {
        let search = SearchIndex::new(entries.clone());
        Self {
            entries,
            search,
            last_scan_unix: None,
            scan_in_progress: false,
            complete: false,
            warnings: Vec::new(),
        }
    }

    fn status(&self) -> Status {
        Status {
            indexed_entries: self.entries.len(),
            complete: self.complete && !self.scan_in_progress,
            last_scan_unix: self.last_scan_unix,
            scan_in_progress: self.scan_in_progress,
            warnings: self.warnings.clone(),
        }
    }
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

#[cfg(windows)]
mod platform {
    use super::*;
    use anyhow::bail;
    use compass_windows::{
        discover_roots, enumerate_ntfs_with_ids, query_usn_cursor, replay_usn_journal, scan,
        usn_reason, UsnChange, UsnCursor,
    };
    use notify::{RecommendedWatcher, RecursiveMode, Watcher};
    use std::collections::{HashMap, HashSet};
    use std::ffi::OsStr;
    use std::io::{Read, Write};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{FromRawHandle, RawHandle};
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
        CloseHandle, GetLastError, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE,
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
    const SECURITY_MAX_SID_SIZE: usize = 68;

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

    #[derive(Clone)]
    struct SeedRecord {
        entry: Entry,
        path: PathBuf,
    }

    struct VolumeJournal {
        root: PathBuf,
        cursor: Option<UsnCursor>,
        by_id: HashMap<u64, SeedRecord>,
        pending_renames: HashSet<u64>,
    }

    #[derive(Serialize, Deserialize)]
    struct SavedCursor {
        volume: String,
        journal_id: u64,
        next_usn: i64,
    }

    pub(super) fn request(request: Request) -> Result<Reply> {
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_WRITE_DATA, OPEN_EXISTING,
        };

        let pipe_name =
            std::env::var("COMPASS_PIPE_NAME").unwrap_or_else(|_| PIPE_NAME.to_string());
        let name = wide(&pipe_name);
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
            store,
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

    fn load_config(dir: &std::path::Path, foreground: bool) -> Result<ServiceConfig> {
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
        store: Store,
        scan_rx: mpsc::Receiver<ScanTrigger>,
        roots: Vec<PathBuf>,
        exclusions: Vec<PathBuf>,
        data_directory: PathBuf,
        ntfs_enabled: bool,
    ) -> Result<thread::JoinHandle<()>> {
        let (watch_tx, watch_rx) = mpsc::channel::<WatchSignal>();
        let excluded_for_callback = data_directory.clone();
        let mut watcher: RecommendedWatcher =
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
        let mut watch_setup_warnings = Vec::new();
        for root in &roots {
            if let Err(err) = watcher.watch(root, RecursiveMode::Recursive) {
                watch_setup_warnings.push(format!("cannot watch {}: {err}", root.display()));
            }
        }
        let thread = thread::Builder::new()
            .name("compass-scanner".into())
            .spawn(move || {
                scanner_loop(
                    shared,
                    store,
                    roots,
                    exclusions,
                    scan_rx,
                    watch_rx,
                    data_directory,
                    ntfs_enabled,
                    watch_setup_warnings,
                );
                drop(watcher);
            })
            .context("start scan worker")?;
        Ok(thread)
    }

    #[allow(clippy::too_many_arguments)] // Owns the worker's channels and backend configuration.
    fn scanner_loop(
        shared: SharedState,
        mut store: Store,
        roots: Vec<PathBuf>,
        exclusions: Vec<PathBuf>,
        scan_rx: mpsc::Receiver<ScanTrigger>,
        watch_rx: mpsc::Receiver<WatchSignal>,
        data_directory: PathBuf,
        ntfs_enabled: bool,
        watch_setup_warnings: Vec<String>,
    ) {
        let mut next_periodic = Instant::now() + RESCAN_INTERVAL;
        let mut next_journal_poll = Instant::now();
        let mut journals = Vec::new();
        loop {
            let mut full_scan = false;
            let mut rescan_reasons = Vec::new();
            let mut changed_paths = Vec::new();
            match scan_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(ScanTrigger::Full) => full_scan = true,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            while matches!(scan_rx.try_recv(), Ok(ScanTrigger::Full)) {
                full_scan = true;
            }
            for signal in watch_rx.try_iter() {
                match signal {
                    WatchSignal::Paths(paths) => changed_paths.extend(paths),
                    WatchSignal::Rescan(reason) => {
                        full_scan = true;
                        rescan_reasons.push(reason);
                    }
                }
            }
            changed_paths.retain(|path| !path.starts_with(&data_directory));
            if Instant::now() >= next_periodic {
                full_scan = true;
            }
            if full_scan {
                changed_paths.clear();
                next_periodic = Instant::now() + RESCAN_INTERVAL;
                journals = scan_all(
                    &shared,
                    &mut store,
                    &roots,
                    &exclusions,
                    &data_directory,
                    ntfs_enabled,
                    &watch_setup_warnings,
                    &rescan_reasons,
                );
                next_journal_poll = Instant::now();
            }
            if ntfs_enabled && !journals.is_empty() && Instant::now() >= next_journal_poll {
                next_journal_poll = Instant::now() + Duration::from_secs(2);
                let previous_cursors = journals
                    .iter()
                    .map(|journal| journal.cursor)
                    .collect::<Vec<_>>();
                match replay_journals(&mut journals, &roots, &exclusions) {
                    Ok(delta) => {
                        let current_cursors = journals
                            .iter()
                            .map(|journal| journal.cursor)
                            .collect::<Vec<_>>();
                        if !delta.upserts.is_empty()
                            || !delta.removals.is_empty()
                            || !delta.warnings.is_empty()
                        {
                            let persisted = apply_journal_delta(
                                &shared,
                                &mut store,
                                delta,
                                &watch_setup_warnings,
                            );
                            if !persisted {
                                for (journal, cursor) in
                                    journals.iter_mut().zip(previous_cursors.iter())
                                {
                                    journal.cursor = *cursor;
                                }
                            } else if current_cursors != previous_cursors {
                                if let Err(error) = save_journal_cursors(&data_directory, &journals)
                                {
                                    if let Ok(mut state) = shared.write() {
                                        state.complete = false;
                                        state
                                            .warnings
                                            .push(format!("cannot save USN cursors: {error:#}"));
                                    }
                                }
                            }
                        }
                    }
                    Err(err) => {
                        // A replaced or truncated journal invalidates its cursor.
                        journals = scan_all(
                            &shared,
                            &mut store,
                            &roots,
                            &exclusions,
                            &data_directory,
                            ntfs_enabled,
                            &watch_setup_warnings,
                            &[format!(
                                "USN journal replay failed; index rescanned: {err:#}"
                            )],
                        );
                        next_periodic = Instant::now() + RESCAN_INTERVAL;
                        next_journal_poll = Instant::now() + Duration::from_secs(2);
                    }
                }
            }
            if !changed_paths.is_empty() {
                incremental_scan(
                    &shared,
                    &mut store,
                    &changed_paths,
                    &roots,
                    &exclusions,
                    &watch_setup_warnings,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)] // Coordinates snapshot, storage and backend recovery.
    fn scan_all(
        shared: &SharedState,
        store: &mut Store,
        roots: &[PathBuf],
        exclusions: &[PathBuf],
        data_directory: &std::path::Path,
        ntfs_enabled: bool,
        watch_setup_warnings: &[String],
        rescan_reasons: &[String],
    ) -> Vec<VolumeJournal> {
        if let Ok(mut state) = shared.write() {
            state.scan_in_progress = true;
            state.complete = false;
        }
        let (entries, mut warnings, journals, coverage_incomplete) = if ntfs_enabled {
            seed_ntfs(shared, roots, exclusions)
        } else {
            match scan(roots, exclusions) {
                Ok(result) => {
                    let incomplete = !result.warnings.is_empty();
                    (result.entries, result.warnings, Vec::new(), incomplete)
                }
                Err(err) => (
                    Vec::new(),
                    vec![format!("scan failed: {err:#}")],
                    Vec::new(),
                    true,
                ),
            }
        };
        let mut coverage_incomplete = coverage_incomplete;
        if roots.is_empty() {
            warnings.push("no scan roots are configured or available".into());
            coverage_incomplete = true;
        }
        if !watch_setup_warnings.is_empty() || !rescan_reasons.is_empty() {
            coverage_incomplete = true;
        }
        warnings.extend(watch_setup_warnings.iter().cloned());
        warnings.extend(rescan_reasons.iter().cloned());
        let new_search = SearchIndex::new(entries.clone());
        if let Err(err) = store.save_entries(&entries) {
            warnings.push(format!("failed to persist index: {err:#}"));
            if let Ok(mut state) = shared.write() {
                state.warnings = bounded_warnings(warnings);
                state.scan_in_progress = false;
                state.complete = false;
            }
            return journals;
        }
        if let Ok(mut state) = shared.write() {
            state.entries = entries;
            state.search = new_search;
            state.last_scan_unix = now_unix();
            state.warnings = bounded_warnings(warnings.clone());
            state.scan_in_progress = false;
            state.complete = !coverage_incomplete;
        }
        if let Err(err) = save_journal_cursors(data_directory, &journals) {
            if let Ok(mut state) = shared.write() {
                state
                    .warnings
                    .push(format!("cannot save USN cursors: {err:#}"));
                state.warnings = bounded_warnings(std::mem::take(&mut state.warnings));
                state.complete = false;
            }
        }
        journals
    }

    fn seed_ntfs(
        shared: &SharedState,
        roots: &[PathBuf],
        exclusions: &[PathBuf],
    ) -> (Vec<Entry>, Vec<String>, Vec<VolumeJournal>, bool) {
        let mut entries_by_path = HashMap::<String, Entry>::new();
        let mut warnings = Vec::new();
        let mut journals = Vec::new();
        let mut coverage_incomplete = false;
        for root in roots {
            let cursor = match query_usn_cursor(root) {
                Ok(cursor) => cursor,
                Err(err) => {
                    warnings.push(format!(
                        "USN unavailable for {}; using watcher and periodic scans: {err:#}",
                        root.display()
                    ));
                    if seed_portable_root(root, exclusions, &mut entries_by_path, &mut warnings) {
                        coverage_incomplete = true;
                    }
                    continue;
                }
            };
            let items = match enumerate_ntfs_with_ids(root) {
                Ok(items) => items,
                Err(err) => {
                    warnings.push(format!(
                        "NTFS seed failed for {}; using filesystem scan: {err:#}",
                        root.display()
                    ));
                    if seed_portable_root(root, exclusions, &mut entries_by_path, &mut warnings) {
                        coverage_incomplete = true;
                    }
                    continue;
                }
            };

            // Publish names and attributes before the separate metadata walk so
            // large NTFS volumes become searchable while metadata is collected.
            for item in &items {
                if is_index_path(PathBuf::from(&item.entry.path).as_path(), roots, exclusions) {
                    entries_by_path.insert(path_key(&item.entry.path), item.entry.clone());
                }
            }
            publish_partial_seed(shared, entries_by_path.values().cloned().collect());

            // The MFT pass supplies names and stable IDs. A separate metadata
            // pass enriches size and timestamps without opening file contents.
            let metadata = match scan(std::slice::from_ref(root), exclusions) {
                Ok(result) => result,
                Err(err) => {
                    warnings.push(format!(
                        "metadata scan failed for {}: {err:#}",
                        root.display()
                    ));
                    compass_windows::ScanResult::default()
                }
            };
            warnings.extend(metadata.warnings);
            let mut metadata_by_path = metadata
                .entries
                .into_iter()
                .map(|entry| (path_key(&entry.path), entry))
                .collect::<HashMap<_, _>>();
            let mut by_id = HashMap::with_capacity(items.len());
            let mut unknown_metadata = 0usize;
            for item in items {
                let mut entry = item.entry;
                if let Some(enriched) = metadata_by_path.remove(&path_key(&entry.path)) {
                    entry.size = enriched.size;
                    entry.created = enriched.created;
                    entry.modified = enriched.modified;
                    entry.attributes = enriched.attributes;
                    entry.is_dir = enriched.is_dir;
                }
                let path = PathBuf::from(&entry.path);
                let in_scope = is_index_path(&path, roots, exclusions);
                if in_scope
                    && !entry.is_dir
                    && (entry.size.is_none() || entry.created.is_none() || entry.modified.is_none())
                {
                    unknown_metadata += 1;
                }
                by_id.insert(
                    item.file_reference_number,
                    SeedRecord {
                        entry: entry.clone(),
                        path: path.clone(),
                    },
                );
                if in_scope {
                    entries_by_path.insert(path_key(&entry.path), entry);
                }
            }
            if unknown_metadata > 0 {
                coverage_incomplete = true;
                warnings.push(format!(
                    "metadata is unavailable for {unknown_metadata} NTFS files under {}",
                    root.display()
                ));
            }
            for entry in metadata_by_path.into_values() {
                if is_index_path(PathBuf::from(&entry.path).as_path(), roots, exclusions) {
                    entries_by_path.insert(path_key(&entry.path), entry);
                }
            }
            journals.push(VolumeJournal {
                root: root.clone(),
                cursor: Some(cursor),
                by_id,
                pending_renames: HashSet::new(),
            });
        }
        (
            entries_by_path.into_values().collect(),
            warnings,
            journals,
            coverage_incomplete,
        )
    }

    fn publish_partial_seed(shared: &SharedState, entries: Vec<Entry>) {
        if let Ok(mut state) = shared.write() {
            state.search = SearchIndex::new(entries.clone());
            state.entries = entries;
            state.complete = false;
            state.scan_in_progress = true;
            state.warnings = vec!["NTFS names loaded; metadata scan is in progress".into()];
        }
    }

    fn seed_portable_root(
        root: &std::path::Path,
        exclusions: &[PathBuf],
        entries: &mut HashMap<String, Entry>,
        warnings: &mut Vec<String>,
    ) -> bool {
        match scan(&[root.to_path_buf()], exclusions) {
            Ok(result) => {
                let incomplete = !result.warnings.is_empty();
                for entry in result.entries {
                    entries.insert(path_key(&entry.path), entry);
                }
                warnings.extend(result.warnings);
                incomplete
            }
            Err(err) => {
                warnings.push(format!("scan {} failed: {err:#}", root.display()));
                true
            }
        }
    }

    struct JournalDelta {
        upserts: Vec<Entry>,
        removals: Vec<String>,
        warnings: Vec<String>,
    }

    fn replay_journals(
        journals: &mut [VolumeJournal],
        roots: &[PathBuf],
        exclusions: &[PathBuf],
    ) -> Result<JournalDelta> {
        let mut delta = JournalDelta {
            upserts: Vec::new(),
            removals: Vec::new(),
            warnings: Vec::new(),
        };
        for journal in journals {
            let Some(cursor) = journal.cursor.as_mut() else {
                continue;
            };
            let changes = replay_usn_journal(&journal.root, cursor)
                .with_context(|| format!("replay USN journal for {}", journal.root.display()))?;
            for change in changes {
                apply_usn_change(journal, &change, roots, exclusions, &mut delta)?;
            }
            if !journal.pending_renames.is_empty() {
                delta.warnings.push(format!(
                    "{} NTFS rename records are waiting for their new names under {}",
                    journal.pending_renames.len(),
                    journal.root.display()
                ));
            }
        }
        Ok(delta)
    }

    fn apply_usn_change(
        journal: &mut VolumeJournal,
        change: &UsnChange,
        roots: &[PathBuf],
        exclusions: &[PathBuf],
        delta: &mut JournalDelta,
    ) -> Result<()> {
        let old = journal.by_id.get(&change.file_reference_number).cloned();
        let event_path = journal
            .by_id
            .get(&change.parent_file_reference_number)
            .map(|parent| parent.path.join(&change.name));
        let old_rename = change.reason & usn_reason::RENAME_OLD_NAME != 0;
        let new_rename = change.reason & usn_reason::RENAME_NEW_NAME != 0;
        let deleted = change.reason & usn_reason::FILE_DELETE != 0;

        if deleted {
            let path = old
                .as_ref()
                .map(|record| record.path.clone())
                .or(event_path);
            if let Some(path) = path {
                if is_index_path(&path, roots, exclusions) {
                    delta.removals.push(path.to_string_lossy().into_owned());
                }
                remove_mapping_subtree(&mut journal.by_id, &path);
            }
            journal
                .pending_renames
                .remove(&change.file_reference_number);
            return Ok(());
        }
        if old_rename && !new_rename {
            if let Some(record) = &old {
                if is_index_path(&record.path, roots, exclusions) {
                    delta
                        .removals
                        .push(record.path.to_string_lossy().into_owned());
                }
                journal.pending_renames.insert(change.file_reference_number);
            } else if let Some(path) = &event_path {
                if is_index_path(path, roots, exclusions) {
                    delta.removals.push(path.to_string_lossy().into_owned());
                }
            }
            return Ok(());
        }
        let path = if new_rename {
            event_path.or_else(|| old.as_ref().map(|record| record.path.clone()))
        } else {
            old.as_ref()
                .map(|record| record.path.clone())
                .or(event_path)
        };
        let Some(path) = path else {
            anyhow::bail!(
                "USN record {} references unknown parent ID {}",
                change.file_reference_number,
                change.parent_file_reference_number
            );
        };
        if let Some(previous) = &old {
            if previous.entry.is_dir && new_rename && previous.path != path {
                rebase_mapping(journal, &previous.path, &path, roots, exclusions, delta);
            }
            if !path_eq(&previous.path.to_string_lossy(), &path)
                && is_index_path(&previous.path, roots, exclusions)
            {
                delta
                    .removals
                    .push(previous.path.to_string_lossy().into_owned());
            }
        }
        journal
            .pending_renames
            .remove(&change.file_reference_number);
        match entry_from_path(&path, &change.name, change.file_attributes) {
            Ok(entry) => {
                if is_index_path(&path, roots, exclusions) {
                    delta.upserts.push(entry.clone());
                }
                journal
                    .by_id
                    .insert(change.file_reference_number, SeedRecord { entry, path });
            }
            Err(err) => {
                if is_index_path(&path, roots, exclusions) {
                    delta.removals.push(path.to_string_lossy().into_owned());
                    delta.warnings.push(format!(
                        "metadata unavailable for journal path {}: {err:#}",
                        path.display()
                    ));
                }
                if change.file_attributes & 0x10 != 0 {
                    remove_mapping_subtree(&mut journal.by_id, &path);
                } else {
                    journal.by_id.remove(&change.file_reference_number);
                }
            }
        }
        Ok(())
    }

    fn rebase_mapping(
        journal: &mut VolumeJournal,
        old: &std::path::Path,
        new: &std::path::Path,
        roots: &[PathBuf],
        exclusions: &[PathBuf],
        delta: &mut JournalDelta,
    ) {
        for record in journal.by_id.values_mut() {
            if let Ok(relative) = record.path.strip_prefix(old) {
                if relative.as_os_str().is_empty() {
                    continue;
                }
                record.path = new.join(relative);
                record.entry.path = record.path.to_string_lossy().into_owned();
                if is_index_path(&record.path, roots, exclusions) {
                    delta.upserts.push(record.entry.clone());
                }
            }
        }
    }

    fn entry_from_path(path: &std::path::Path, name: &str, attributes: u32) -> Result<Entry> {
        use std::os::windows::fs::MetadataExt;
        let metadata = std::fs::symlink_metadata(path)
            .with_context(|| format!("read metadata for {}", path.display()))?;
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

    fn remove_mapping_subtree(by_id: &mut HashMap<u64, SeedRecord>, root: &std::path::Path) {
        by_id.retain(|_, record| !path_is_under(&record.path.to_string_lossy(), root));
    }

    fn is_index_path(path: &std::path::Path, roots: &[PathBuf], exclusions: &[PathBuf]) -> bool {
        roots
            .iter()
            .any(|root| path_is_under(&path.to_string_lossy(), root))
            && !exclusions
                .iter()
                .any(|excluded| path_is_under(&path.to_string_lossy(), excluded))
    }

    fn path_key(path: &str) -> String {
        path.replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    }

    fn save_journal_cursors(
        data_directory: &std::path::Path,
        journals: &[VolumeJournal],
    ) -> Result<()> {
        let cursors = journals
            .iter()
            .filter_map(|journal| {
                journal.cursor.map(|cursor| SavedCursor {
                    volume: journal.root.to_string_lossy().into_owned(),
                    journal_id: cursor.journal_id,
                    next_usn: cursor.next_usn,
                })
            })
            .collect::<Vec<_>>();
        let bytes = serde_json::to_vec(&cursors).context("serialize USN cursors")?;
        let path = data_directory.join("usn-cursors.json");
        let temporary = data_directory.join("usn-cursors.json.tmp");
        std::fs::write(&temporary, bytes).context("write USN cursor file")?;
        std::fs::rename(&temporary, &path).context("replace USN cursor file")?;
        Ok(())
    }

    fn apply_journal_delta(
        shared: &SharedState,
        store: &mut Store,
        delta: JournalDelta,
        watch_setup_warnings: &[String],
    ) -> bool {
        let mut warnings = watch_setup_warnings.to_vec();
        warnings.extend(delta.warnings);
        if let Err(err) = store.apply_changes(&delta.upserts, &delta.removals) {
            warnings.push(format!("failed to persist journal update: {err:#}"));
            if let Ok(mut state) = shared.write() {
                state.warnings.extend(warnings);
                state.warnings = bounded_warnings(std::mem::take(&mut state.warnings));
                state.complete = false;
            }
            return false;
        }
        if let Ok(mut state) = shared.write() {
            state
                .search
                .apply_changes(delta.upserts.clone(), &delta.removals);
            let removals = delta
                .removals
                .iter()
                .map(|path| path_key(path))
                .collect::<HashSet<_>>();
            state.entries.retain(|entry| {
                !removals.iter().any(|root| {
                    let key = path_key(&entry.path);
                    key == *root || key.starts_with(&format!("{}\\", root))
                })
            });
            for entry in delta.upserts {
                let key = path_key(&entry.path);
                state.entries.retain(|old| path_key(&old.path) != key);
                state.entries.push(entry);
            }
            state.last_scan_unix = now_unix();
            if !warnings.is_empty() {
                state.warnings.extend(warnings);
                state.warnings = bounded_warnings(std::mem::take(&mut state.warnings));
                state.complete = false;
            }
        }
        true
    }

    fn incremental_scan(
        shared: &SharedState,
        store: &mut Store,
        changed_paths: &[PathBuf],
        roots: &[PathBuf],
        exclusions: &[PathBuf],
        watch_setup_warnings: &[String],
    ) {
        let mut paths = dedupe_paths(changed_paths, roots, exclusions);
        if paths.is_empty() {
            return;
        }
        if let Ok(mut state) = shared.write() {
            state.scan_in_progress = true;
        }
        let (mut entries, previous_warnings, was_complete) = match shared.read() {
            Ok(state) => (
                state.entries.clone(),
                state.warnings.clone(),
                state.complete,
            ),
            Err(_) => return,
        };
        let mut upserts = Vec::new();
        let mut removals = Vec::new();
        let mut warnings = watch_setup_warnings.to_vec();
        if !was_complete {
            warnings.extend(previous_warnings);
        }
        for path in paths.drain(..) {
            let path_text = path.to_string_lossy().to_string();
            let existing_is_dir = entries
                .iter()
                .any(|entry| path_eq(&entry.path, &path) && entry.is_dir);
            if !path.exists() {
                if existing_is_dir {
                    entries.retain(|entry| !path_is_under(&entry.path, &path));
                    removals.push(path_text);
                } else {
                    entries.retain(|entry| !path_eq(&entry.path, &path));
                    removals.push(path_text);
                }
                continue;
            }
            let is_dir = path.is_dir();
            match scan(std::slice::from_ref(&path), exclusions) {
                Ok(result) => {
                    if is_dir || existing_is_dir {
                        entries.retain(|entry| !path_is_under(&entry.path, &path));
                    } else {
                        entries.retain(|entry| !path_eq(&entry.path, &path));
                    }
                    removals.push(path_text);
                    upserts.extend(result.entries.iter().cloned());
                    entries.extend(result.entries);
                    warnings.extend(result.warnings);
                }
                Err(err) => warnings.push(format!("scan {} failed: {err:#}", path.display())),
            }
        }
        if let Err(err) = store.apply_changes(&upserts, &removals) {
            warnings.push(format!("failed to persist update: {err:#}"));
            if let Ok(mut state) = shared.write() {
                state.warnings = bounded_warnings(warnings);
                state.scan_in_progress = false;
                state.complete = false;
            }
            return;
        }
        if let Ok(mut state) = shared.write() {
            state.search.apply_changes(upserts, &removals);
            state.entries = entries;
            state.last_scan_unix = now_unix();
            state.warnings = bounded_warnings(warnings);
            state.scan_in_progress = false;
            state.complete = was_complete && state.warnings.is_empty();
        }
    }

    fn dedupe_paths(paths: &[PathBuf], roots: &[PathBuf], exclusions: &[PathBuf]) -> Vec<PathBuf> {
        let mut sorted: Vec<_> = paths
            .iter()
            .filter(|path| {
                !exclusions.iter().any(|excluded| path.starts_with(excluded))
                    && !roots
                        .iter()
                        .any(|root| path_eq(&path.to_string_lossy(), root))
            })
            .cloned()
            .collect();
        sorted.sort_by_key(|path| path.components().count());
        let mut result: Vec<PathBuf> = Vec::new();
        for path in sorted {
            if !result
                .iter()
                .any(|parent| path_is_under(&path.to_string_lossy(), parent))
            {
                result.push(path);
            }
        }
        result
    }

    fn path_eq(left: &str, right: &std::path::Path) -> bool {
        path_key(left) == path_key(&right.to_string_lossy())
    }

    fn path_is_under(value: &str, root: &std::path::Path) -> bool {
        let value = path_key(value);
        let root = path_key(&root.to_string_lossy());
        value == root || value.starts_with(&format!("{root}\\"))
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

    fn pipe_server(
        shared: SharedState,
        scan_tx: ScanSignal,
        stop: Arc<AtomicBool>,
        pipe_name: String,
    ) -> Result<()> {
        let mut first_instance = true;
        while !stop.load(Ordering::SeqCst) {
            let pipe = create_pipe(&pipe_name, first_instance)?;
            first_instance = false;
            let connected = unsafe { ConnectNamedPipe(pipe.0, null_mut()) } != 0
                || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
            if !connected {
                let err = std::io::Error::last_os_error();
                drop(pipe);
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                return Err(err).context("connect named pipe client");
            }
            let state = Arc::clone(&shared);
            let scan = scan_tx.clone();
            thread::Builder::new()
                .name("compass-pipe-client".into())
                .spawn(move || {
                    let _ = serve_client(pipe, state, scan);
                })
                .context("spawn pipe client handler")?;
        }
        Ok(())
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
                        complete: state.complete && !state.scan_in_progress,
                        warnings: state.warnings.clone(),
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

    fn protect_directory(dir: &std::path::Path, sddl: &str) -> Result<()> {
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
            launch_arguments: vec!["--service".into()],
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
    mod tests {
        use super::*;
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
            let Reply::Search(response) =
                read_reply_frames(&mut std::io::Cursor::new(bytes)).unwrap()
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
        fn directory_mapping_rebases_descendants_only() {
            let root = PathBuf::from("C:\\work");
            let mut journal = VolumeJournal {
                root: root.clone(),
                cursor: None,
                by_id: HashMap::new(),
                pending_renames: HashSet::new(),
            };
            for (id, path) in [
                (1, "C:\\work\\old\\child.txt"),
                (2, "C:\\work\\old-other\\keep.txt"),
            ] {
                journal.by_id.insert(
                    id,
                    SeedRecord {
                        entry: entry(path),
                        path: PathBuf::from(path),
                    },
                );
            }
            let mut delta = JournalDelta {
                upserts: vec![],
                removals: vec![],
                warnings: vec![],
            };
            rebase_mapping(
                &mut journal,
                PathBuf::from("C:\\work\\old").as_path(),
                PathBuf::from("C:\\work\\new").as_path(),
                &[root],
                &[],
                &mut delta,
            );
            assert_eq!(delta.upserts.len(), 1);
            assert_eq!(journal.by_id[&1].entry.path, "C:\\work\\new\\child.txt");
            assert_eq!(
                journal.by_id[&2].entry.path,
                "C:\\work\\old-other\\keep.txt"
            );
            remove_mapping_subtree(&mut journal.by_id, PathBuf::from("C:\\work\\new").as_path());
            assert!(!journal.by_id.contains_key(&1));
            assert!(journal.by_id.contains_key(&2));
        }
    }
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
