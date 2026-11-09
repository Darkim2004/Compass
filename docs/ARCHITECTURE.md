# Compass architecture

This document walks through Compass piece by piece: what each crate and module
is responsible for, the data structures behind it, and how the pieces
cooperate when you search, when files change, and when the service starts and
stops. It describes the code as of 2026-11-07. [DEVELOPMENT.md](../DEVELOPMENT.md)
covers setup, the build and test loop, and change checklists;
[AGENTS.md](../AGENTS.md) holds the development priorities, validation history
and known gaps. This file is the explanation.

## Contents

1. [The big picture](#1-the-big-picture)
2. [Following one search end to end](#2-following-one-search-end-to-end)
3. [`compass-core`: records, search and storage](#3-compass-core-records-search-and-storage)
4. [`compass-windows`: filesystem adapters](#4-compass-windows-filesystem-adapters)
5. [`compass-service`: the host](#5-compass-service-the-host)
6. [`compass-cli`: the `compass` command](#6-compass-cli-the-compass-command)
7. [Lifecycles: startup, full scans, live updates, shutdown](#7-lifecycles)
8. [Completeness: when results are trustworthy](#8-completeness-when-results-are-trustworthy)
9. [Threads and locking](#9-threads-and-locking)
10. [Security model](#10-security-model)
11. [Testing](#11-testing)
12. [Known limits and direction](#12-known-limits-and-direction)

---

## 1. The big picture

Compass is a file finder in two halves. A long-running **host** process keeps
an index of every file and directory name (plus size, timestamps and
attributes) in memory, and keeps it current as the filesystem changes. A short
**CLI** process sends one query to the host over a local named pipe and prints
the results. Searching never walks the disk: it only consults the in-memory
index, which is why a query over millions of files takes microseconds to
milliseconds.

The Cargo workspace has four crates and produces two executables:

```mermaid
graph TD
    cli["compass-cli<br/><i>compass.exe</i>"]
    service["compass-service<br/><i>compass-service.exe + library</i>"]
    windows["compass-windows<br/>filesystem adapters"]
    core["compass-core<br/>records, search, SQLite store"]

    cli -->|"Request / Reply types,<br/>request(), manage_service()"| service
    cli -->|"SearchRequest, local validation"| core
    service --> windows
    service --> core
    windows -->|"Entry"| core
```

| Crate | Depends on | Role |
| --- | --- | --- |
| `compass-core` | nothing Compass-specific | The data model (`Entry`, `SearchRequest`, `Response`), the in-memory `SearchIndex`, query parsing and matching, and the SQLite `Store`. No OS APIs, so it builds and tests on any platform. |
| `compass-windows` | core | Turns the filesystem into `Entry` records: a portable recursive walker, fixed-drive discovery, and the raw NTFS APIs (MFT enumeration, USN journal reads, open-by-file-ID). Windows-only code is behind `cfg(windows)`. |
| `compass-service` | core, windows | The host: Windows service (SCM) integration, the foreground development host, the indexing worker, change tracking, persistence, the named-pipe server and client, and installation. Also a library, so the CLI can reuse its IPC client. |
| `compass-cli` | core, service | The `compass` command: argument parsing, local query validation, sending requests, formatting output, exit codes. |

The host runs in one of two modes:

- **Installed service**: registered with the Windows Service Control Manager
  (SCM), running as LocalSystem, indexing the roots in `config.json` (every
  fixed drive by default). Because it is
  privileged it can read the NTFS Master File Table and USN change journal
  directly, which is much faster than walking directories.
- **Foreground**: started by hand with `compass-service --foreground` for
  development. It runs as the current user, indexes the current directory (or
  `COMPASS_ROOTS`), and uses a directory walk plus filesystem notifications
  instead of the privileged NTFS path.

---

## 2. Following one search end to end

Running `compass report --ext pdf` touches nearly every layer:

```mermaid
sequenceDiagram
    participant CLI as compass.exe
    participant Client as service::windows::client
    participant Server as service::windows::server
    participant State as State (RwLock)
    participant Index as core::SearchIndex

    CLI->>CLI: parse args into SearchRequest
    CLI->>Index: search() on an EMPTY index (validation only)
    CLI->>Client: request(Request::Search)
    Client->>Client: open pipe (identification-level), wait if busy
    Client->>Client: verify pipe owner is SYSTEM/Administrators
    Client->>Server: [len][JSON request]
    Server->>State: read lock
    State->>Index: search(request)
    Index-->>State: matching entries
    State-->>Server: Response {entries, complete, warnings}
    Server-->>Client: SearchStart, SearchChunk..., SearchEnd frames
    Client-->>CLI: Reply::Search(Response)
    CLI->>CLI: print paths, warnings to stderr, exit 0/1/3
```

1. **The CLI builds a `SearchRequest`** from its arguments (`--under` is made
   absolute here, because only the client knows its current directory).
2. **It validates locally** by running the query against an empty
   `SearchIndex`. Every parse error (a bad size like `>10XB`, a fuzzy query with
   wildcards) surfaces immediately without contacting the service.
3. **`compass_service::request`** opens the pipe, checks that it really belongs
   to the service, and writes the request as one length-prefixed JSON frame.
4. **The server thread** for that connection takes a *read* lock on the shared
   `State` and calls `State::query`, which runs `SearchIndex::search` and
   attaches the index's current completeness and warnings.
5. **The reply is streamed as frames**, so a huge result set never needs to fit
   in one 4 MiB message.
6. **The CLI prints** one path per line (or JSON, or NUL-separated), writes
   warnings to stderr, and exits with `0` (matches), `1` (no matches), `2`
   (error) or `3` (the index is incomplete, so results may be missing).

---

## 3. `compass-core`: records, search and storage

Everything here is in `crates/compass-core/src/lib.rs`.

### 3.1 The data model

**`Entry`** is one file or directory:

| Field | Meaning |
| --- | --- |
| `path`, `name` | Full path and final component, as Unicode `String`s. |
| `size` | `Option<u64>`; `None` for directories and whenever it is unknown. |
| `created`, `modified` | `Option<i64>` Unix seconds; `None` when unknown. |
| `is_dir` | Directory or not. |
| `attributes` | Windows attribute bits (`attribute::HIDDEN`, `READONLY`, `SYSTEM`, `DIRECTORY`, `ARCHIVE`, `REPARSE_POINT`). |

*Unknown is not zero.* A filter such as `--size '>0'` never matches an entry
whose size is `None`. This matters during an NTFS scan, where names are known
before metadata (see §7.2).

**`SearchRequest`** mirrors the CLI flags: an optional filename `query`, plus
`path`, `under`, `exact`, `case_sensitive`, `fuzzy`, `max_edits`,
`extensions`, `size`, `created`, `modified`, `kind`, `attributes` and `limit`.
Filters are carried as *strings* (`">10MiB"`, `">=2026-01-01"`) and parsed by
the index, so the CLI and service always agree on their meaning.

**`Response`** is `entries` plus `complete` and `warnings`.

### 3.2 Path identity

Two spellings of the same path must map to the same record.
`path_identity_key` produces that key: backslashes become `/`, trailing
separators are dropped, and the result is case-folded (Unicode lowercase, one
character at a time, with final sigma `ς` treated as `σ`, so that a single
component can be folded on its own). `C:\Work\` and `c:/work` are therefore
one record. The index applies the same rule component by component.

The key is also what makes subtree operations cheap in the store.
`descendant_key_range(key)` returns the half-open range `[key + "/", key +
"0")`. Since `0` is the code point right after `/`, every descendant key
(`c:/work/a`, `c:/work/b/c`) sorts inside the range and nothing else does. Note
that a sibling like `c:/work-old` sorts *between* `c:/work` and `c:/work/`,
which is why the root itself is looked up separately. SQLite deletes a subtree
as a primary-key range this way; the in-memory index uses its tree instead.

> Identity folds case unconditionally, even for `--case-sensitive` searches
> (that flag changes matching, not identity). This is fine on Windows, but must
> change before supporting case-sensitive filesystems such as Linux.

### 3.3 `SearchIndex` (`index.rs`, `postings.rs`)

The index stores records the way a file system stores names: as a tree of
path components, so each directory name is stored once however many entries
it holds, and full paths are rebuilt only for the records a search returns.
This is the design Everything uses. It replaced an earlier layout that kept
every full path twice (once as text, once as a folded `BTreeMap` key), every
name twice more, and uncompressed postings: about 850 bytes per entry, against
about 220 now.

| Field | Purpose |
| --- | --- |
| `nodes: Vec<Node>` | One per path component: parent node, name (offset and length in `names`), the record slot ending there (if any), live child count, flags (separator before it, trailing separator, directory, pruned). 24 bytes. Parents always have lower IDs than their children. |
| `names: String` | Every component name, end to end. |
| `slots: Vec<Slot>` | One per record: its node, size, created, modified and attributes, with sentinels for unknown values. 32 bytes. A slot's position (a `u32`) is the record's ID and gives insertion order. |
| `odd_names` | The few record names that differ from their last path component, such as a scan root `C:\` (named `C:\` by the walker). |
| `children: HashTable<u32>` | Finds a node from its parent and folded name, so a path resolves with one hash lookup per component (hashbrown's `HashTable`, a 4-byte bucket per node). |
| `trigrams: HashMap<trigram, Postings>` | Every distinct 3-character window of each folded name, packed into a `u64` (21 bits per character), mapped to the slots containing it. |
| `parent_cache` | The parent text and node of the last insertion. Scans insert directory by directory, so most insertions resolve only their last component. |

`Postings` stores increasing slot IDs as variable-length deltas, about 1.6
bytes per ID instead of 4, with a skip point every 64 IDs (byte offset and the
preceding ID) so an intersection can seek through a long list instead of
decoding it.

A directory that is only an ancestor of records (not a record itself) is a
node without a slot. Such a node takes the spelling of the latest path naming
it; a record's own name takes the spelling of its latest upsert. Returned paths
use the separators of the first insertion.

**Updates.** `apply_changes(upserts, removed_paths)` first removes each path
and its descendants, then inserts upserts. Removing a node without children
frees its slot and prunes it, and then each ancestor left with neither a slot
nor children. Removing nodes with children (directories) is batched: one pass
in ID order marks every descendant of every removed directory, since parents
precede children. Upserting an existing record whose folded name is unchanged
(a metadata refresh, the common journal case) overwrites its slot in place;
otherwise the old slot is freed and a new one appended. Freed slots stay listed
in the postings and are skipped at query time. When the garbage (freed slots
plus pruned nodes) is at least 256 and at least the number of live records,
`maybe_compact` renumbers the live nodes and slots in place and rebuilds the
lookups, without copying records out as `Entry` values.

`active_entries` builds each record (`Entry`) on demand; `Store::save_entries`
accepts that iterator directly, and `Store::load_index` streams rows into an
index, so neither saving nor loading needs a second copy of every record.

**Search** (`SearchIndex::search`) runs in four phases:

1. **Validate and parse.** `validate_query` rejects contradictory options
   (fuzzy without a query, fuzzy with wildcards or `--exact`, and so on). Size,
   date, kind, attribute, extension and path filters are parsed once. A
   case-insensitive `--under` is resolved to its node once (no node means no
   results).
2. **Pick candidates** (a superset of the answer):
   - *substring* and *exact* queries: intersect the postings of every query
     trigram, shortest list first (any missing trigram means no results),
     stopping once at most 32 candidates are left, because phase 3 checks
     each anyway. Queries shorter than three characters have no trigrams
     and fall back to all slots;
   - *fuzzy* queries: count, per slot, how many query trigrams it shares. An
     edit can destroy at most four distinct trigrams, so a slot sharing fewer
     than `grams - 4 × max_edits` cannot be within the edit limit and is
     skipped. When that bound is zero (short queries), every slot is a
     candidate;
   - *wildcard* queries, or no query: all slots.
3. **Verify** each live candidate with the real matcher (`matches_query`:
   substring, glob via `globset`, or bounded OSA edit distance, which counts
   insertions, deletions, substitutions and adjacent swaps), then apply the
   other filters in turn: type, size, created, modified, extensions (OR),
   attributes, `--under` (walking up from the record's node), and last
   `--path` (glob or substring on the rebuilt path) and a case-sensitive
   `--under`, the only ones that need the path text. All different filters
   are ANDed. Candidate selection only prunes; correctness always comes from
   this phase.
4. **Order and limit.** Non-fuzzy results keep slot order (insertion order),
   and matching stops once `limit` results are found. Fuzzy results are ranked
   by edit distance, then name, then path, and then truncated. Paths are built
   only for the returned records.

Fuzzy matching compares the filename *stem* unless the query contains a dot,
and defaults to 1 edit for queries of up to five characters, otherwise 2.

### 3.4 Filters

- **Sizes**: an optional operator (`<`, `<=`, `=`, `!=`, `>=`, `>`) and a number
  with units `B`, `KB`/`MB`/... (decimal) or `KiB`/`MiB`/... (binary).
- **Dates**: an ISO calendar date means that day in *local* time (so
  `=2026-01-01` matches the whole day, from local midnight to the next), or an
  RFC 3339 timestamp for an exact instant.
- **Attributes**: `hidden`, `system`, `readonly`, `archive`, `reparse`, `dir`
  (with short forms such as `h` and `ro`), negated with a `!` or `-` prefix.
  `hidden` also matches names starting with a dot.
- **Kind**: `file` (the default), `dir` or `any`.

### 3.5 `Store`: the SQLite cache

`Store` wraps a bundled SQLite database (`rusqlite`). There is one
`WITHOUT ROWID` table, `entries`, whose primary key is the identity key from
§3.2, plus the entry's columns.

- **It is a startup cache, not the source of truth.** On startup the host loads
  it so searches work immediately, while the first full scan rebuilds
  everything. The schema version is stored in `PRAGMA user_version` (currently
  2). An older version is dropped and recreated empty instead of migrated; a
  newer one is refused.
- `save_entries` replaces the whole table in one transaction (used after full
  scans). `apply_changes` deletes subtrees and upserts in one transaction (used
  for incremental updates). Subtree deletes are two statements: one by
  primary key and one primary-key range from `descendant_key_range`. Each costs
  in proportion to the subtree size, not the table size.
- WAL mode is not configured.

---

## 4. `compass-windows`: filesystem adapters

Everything here is in `crates/compass-windows/src/lib.rs`. The public functions
are portable signatures; the Win32 implementations live in an inner
`cfg(windows)` module that declares its own FFI bindings.

### 4.1 The portable walker

`scan_with_cancel(roots, exclusions, cancel) -> ScanResult` walks each root
with `walkdir`:

- **It does not follow symlinks or junctions**, and excluded subtrees are
  pruned before being entered (exclusions are compared as lexically absolute
  paths).
- **It reads metadata only** (`symlink_metadata`), never file contents, so it
  does not trigger downloads of cloud placeholder files.
- **Files that disappear mid-walk are silently skipped** (a normal race). A
  missing *root* is reported as a warning.
- **Names that are not valid Unicode are skipped** (a whole directory when the
  directory name is bad) and reported as *notices*, which are informational
  (see §8).
- **It checks the cancel flag between entries** and returns early with
  `cancelled = true`.

`ScanResult` carries `entries`, `warnings` (coverage gaps), `notices` (policy
skips) and `cancelled`. `discover_roots()` returns the fixed drives that have
drive letters.

### 4.2 The NTFS backend

These need a raw volume handle, which in practice means running as SYSTEM or
an elevated administrator:

| Function | Win32 mechanism | Used for |
| --- | --- | --- |
| `volume_root(path)` | Drive-letter parsing | Grouping roots by volume (`C:\`). |
| `enumerate_volume(path, cancel)` | `FSCTL_ENUM_USN_DATA` over the volume, in 1 MiB buffers | Reading every MFT record: `(file reference number, parent reference, name, attributes)` for the whole volume in seconds. Returned as a `VolumeSnapshot`. |
| `query_usn_cursor(path)` | `FSCTL_QUERY_USN_JOURNAL` | The journal's ID and next USN: a "you are here" bookmark. |
| `replay_usn_journal(path, &mut cursor)` | `FSCTL_READ_USN_JOURNAL` | One buffer of change records after the cursor, and the advanced cursor. Fails if the journal ID changed (the journal was deleted or recreated), which forces a rescan. |
| `path_from_file_reference(volume, id)` | `OpenFileById` + `GetFinalPathNameByHandleW` | Resolving a directory the in-memory tree does not know. |

USN record parsing (`parse_records`) bounds-checks every offset, and keeps
names that are not valid UTF-16 as a lossy string with
`name_is_unicode = false`. That way their IDs still help resolve paths, even
though the names themselves are never indexed.

Some exports (`scan`, `ChangeWatcher`, `enumerate_ntfs`,
`enumerate_ntfs_with_ids`) are only used by this crate's own tests. The service
uses `scan_with_cancel`, `enumerate_volume` and `notify` directly.

---

## 5. `compass-service`: the host

This crate is the largest and most stateful. Its source tree:

```
src/
├── lib.rs            public facade: re-exports + request/manage_service/run_*
├── main.rs           compass-service.exe: parse args, dispatch
├── launch.rs         Launch modes and argument parsing          (portable)
├── protocol.rs       Request/Reply/Status + wire framing         (portable)
├── log.rs            size-capped service log                     (portable)
├── unsupported.rs    non-Windows stubs                           (portable)
├── test_support.rs   shared test fixtures
└── windows/
    ├── mod.rs        module list, constants, Handle, wide()
    │   host lifecycle ─ host.rs  config.rs  install.rs  path_env.rs
    │   IPC ──────────── client.rs  server.rs  security.rs
    │   index state ──── state.rs  delta.rs  scope.rs  persistence.rs
    │   indexing ─────── scanner.rs  seed.rs  journal.rs  volume.rs
    │                    watch.rs  metadata.rs
    └── test_support.rs  temp dirs, test pipe server
```

### 5.1 Crate root and portable modules

- **`lib.rs`** exposes the whole public API: `Request`, `Reply`, `Status`,
  `Launch`, `ServiceCommand`, `parse_launch_args`, `parse_service_command`,
  `service_launch_arguments`, `SERVICE_LAUNCH_ARGUMENT`, `request`,
  `manage_service`, `run_foreground` and `run_service`. It picks the platform
  implementation with `use self::windows as platform` (or `unsupported`
  elsewhere), and each public function forwards to it.
- **`main.rs`** parses the arguments, then runs the service, runs in the
  foreground, or runs a management command and prints its messages.
- **`launch.rs`** owns both argument grammars:
  - `parse_launch_args` for `compass-service.exe`: `--service` or no arguments
    mean SCM mode (the installer registers `--service`, and a unit test ties
    the two together); `--foreground` runs the foreground host; `--install`,
    `--start`, `--stop` and `--uninstall` (with their options) manage the
    service.
  - `parse_service_command` turns `install [--no-start]`, `start`, `stop` or
    `uninstall [--purge]` into a `ServiceCommand`
    (`Install { start }`, `Start`, `Stop`, `Uninstall { purge }`). The CLI's
    `compass service ...` and the service binary's `--<action>` flags share
    it, and an option given to the wrong action is rejected.
- **`protocol.rs`** defines the messages and the framing both sides use:
  - `Request` is `Search(Box<SearchRequest>)`, `Status` or `Rebuild`.
  - `Reply` is `Search(Response)`, `Status(Status)`, `Ack` or `Error(String)`.
  - Every frame is a 4-byte little-endian length followed by JSON, at most
    `MAX_MESSAGE` (4 MiB) per frame. Search replies are sent as one
    `SearchStart` frame (completeness and warnings), as many `SearchChunk`
    frames as needed (each packed just under the limit), then `SearchEnd`; any
    other reply is one `Single` frame. `read_reply_frames` rejects
    out-of-order frames.
  - `read_request` turns an oversized or malformed request into the error
    reply to send back, and returns `Err` only for a broken stream.
  - Nothing here is pipe-specific, so a future Unix-socket transport can reuse
    it. Its tests run on Linux.
- **`log.rs`** writes timestamped `INFO`/`WARN`/`ERROR` lines to
  `<data dir>\logs\service.log`, rotating it to `service.log.1` at about
  1 MiB. Foreground hosts also mirror to stderr. Before `log::init`, or if the
  file cannot be written, lines go to stderr.
- **`unsupported.rs`** makes every entry point return "supported only on
  Windows", so the crate still compiles (and its portable tests run) on Linux.

### 5.2 Host lifecycle: `host.rs`, `config.rs`, `install.rs`, `path_env.rs`

**`host.rs`** owns process start to process exit.

- `run_service` hands control to the SCM dispatcher, which calls
  `service_main` on a new thread. `run_foreground` skips the SCM.
- `run_host` registers the stop source: an SCM control handler (Stop/Shutdown)
  or a Ctrl+C handler. It reports `StartPending`, runs `host`, and finally
  reports `Stopped` with exit code 0, or a *service-specific* code 1 on failure
  so that Windows applies the configured restart actions.
- `host` performs the startup sequence in §7.1, waits for a stop, and shuts
  down cleanly (§7.5).

**`config.rs`** decides where data lives and what gets indexed.

- `data_dir`: `%ProgramData%\Compass` for the service; in the foreground,
  `COMPASS_DATA_DIR` or `.\.compass-dev`.
- `configured_scopes` reads `config.json` (`roots`, `exclusions`). In the
  foreground it also applies `COMPASS_ROOTS` (replaces the roots) and
  `COMPASS_EXCLUSIONS` (adds to them); both are `;`-separated. Every path is
  made absolute once, so later comparisons are simple. With no configured
  roots, the foreground uses the current directory and the service uses
  `discover_roots()`.
- The host always adds its own data directory to the exclusions, so it never
  indexes its own database and log.

**`install.rs`** implements `manage_service(ServiceCommand)`, which returns
messages for the caller to print.

- **Install** requires that the service does not exist yet. It creates
  `C:\Program Files\Compass` with an ACL (SYSTEM and Administrators full
  control; Users read and execute), and copies `compass-service.exe` and,
  when present, `compass.exe` next to it (`distribution_executable` finds
  them). It then registers an auto-start LocalSystem service launched with
  `--service`, and configures recovery (restart after 5 s, then after 30 s,
  failure count reset daily, also on non-crash failures). It creates and
  protects the data directory, and adds the install directory to the
  machine `PATH` (`path_env.rs`, below). Finally it starts the service, unless
  `--no-start` was given. In that case it returns a message naming
  `config.json`, so the roots can be set before anything is indexed. An
  existing `config.json` is left alone.
- **Stop** sends a stop and polls for up to 30 s.
- **Uninstall** stops and deletes the service if it exists (so it succeeds
  when the service is already gone), keeping the install and data
  directories.
- **Uninstall `--purge`** then deletes both directories (`purge_directory`)
  and the `PATH` entry; a plain uninstall keeps the entry, since it keeps the
  programs.
  Deletion never follows junctions or symlinks out of them, and retries for
  about 3 s while the stopping service still holds its files. A running
  executable cannot be deleted, so when the CLI doing the purge is the
  installed copy, it is renamed into `%TEMP%` (renaming a running image is
  allowed) and scheduled for deletion at the next restart with
  `MoveFileExW(MOVEFILE_DELAY_UNTIL_REBOOT)`. The install directory is then
  removed at once, so an immediate reinstall is unaffected. Only if that
  rename fails are the executable and directory scheduled in place.

**`path_env.rs`** edits the machine `PATH` value under
`HKLM\SYSTEM\CurrentControlSet\Control\Session Manager\Environment`. It
reads and writes the raw value, keeping its type (`REG_EXPAND_SZ`) and
unexpanded entries such as `%SystemRoot%`; refuses to rewrite a value that is
not valid Unicode; and compares entries after expanding `%NAME%` references,
ignoring case, quotes and trailing separators, so an existing
`%ProgramFiles%\Compass` counts and nothing is added twice. Removal keeps every
other entry, empty ones included. A change is announced with a
`WM_SETTINGCHANGE` broadcast, so Explorer, and terminals started from it
afterwards, pick it up. Terminals already open, and services (including an
SSH server and its sessions), keep the environment they started with, until
they restart or the machine reboots. A failure to edit `PATH` is reported as a
message and does not fail the install or purge.

### 5.3 IPC: `client.rs`, `server.rs`, `security.rs`

**`client.rs`**:

- `request` uses `pipe_name_from_env()`, which is the fixed
  `\\.\pipe\Compass.Index.v1` unless `COMPASS_PIPE_NAME` overrides it.
- `open_pipe_client` opens the pipe with `SECURITY_SQOS_PRESENT |
  SECURITY_IDENTIFICATION`: the server may learn *who* the client is, but can
  never act as the client. When every pipe instance is busy it waits with
  `WaitNamedPipeW`, up to 5 s.
- `request_on` verifies the server's identity (`verify_server_owner`), writes
  the request and reads the reply frames.

**`server.rs`**:

- `pipe_server` loops: create a pipe instance, wait for a client, hand the
  connection to a new `compass-pipe-client` thread, repeat. The *first*
  instance is created with `FILE_FLAG_FIRST_PIPE_INSTANCE`. If another process
  already owns the name, that call fails and the host stops: this is the
  protection against pipe-name squatting. Later failures (including
  `ERROR_NO_DATA`, a client that left before the wait started) are retried with
  backoff (50 ms doubling up to about 1.6 s), so one bad connection never ends
  IPC for the life of the process.
- `create_pipe` builds the instance with an explicit ACL (§10), byte mode,
  64 KiB buffers and `PIPE_REJECT_REMOTE_CLIENTS`.
- `serve_client` reads one request and answers it:
  - `Search` and `Status` take the state read lock;
  - `Rebuild` first checks that the caller is an administrator, then sends
    `ScanTrigger::Full` to the scanner and replies `Ack`.

**`security.rs`**:

- `LocalMemory<T>` frees Windows-allocated memory on drop, and
  `security_descriptor(sddl)` turns an SDDL string into a descriptor.
- `ObjectOwner` reads a kernel object's owner SID; `verify_server_owner`
  accepts only SYSTEM or Administrators (or, with a pipe-name override, the
  current user, because foreground hosts run as that user).
- `client_is_administrator` briefly identifies as the pipe client, checks
  Administrators membership with `CheckTokenMembership`, and reverts.
- `protect_directory` applies a protected (non-inherited) DACL to a directory.

### 5.4 Index state: `state.rs`, `delta.rs`, `scope.rs`, `persistence.rs`

None of these four call Windows APIs; they model the index and its health.

**`state.rs`: `State`**, shared as `SharedState = Arc<RwLock<State>>`, holds:

- `search`: the `SearchIndex`;
- the last full scan's outcome: `scan_complete`, `scan_in_progress`,
  `scan_warnings`, `scan_notices`, `last_full_scan_unix`, `last_rescan_reason`;
- `last_update_unix`, the time of the last change of any kind (a full scan, a
  partial NTFS publish, or an incremental delta);
- four condition maps, which together decide completeness (§8): `path_issues`
  and `path_notices` keyed by path identity, and `issues` and `notices` keyed
  by category (`watch:<root>`, `journal:<volume>`, `persist`, `cursors`,
  `non-unicode:<volume>`).

The fields are private: every change goes through a method that owns that
transition (`begin_full_scan`, `publish_partial`, `finish_full_scan`,
`apply_delta`, `set_issue`, `set_notice`, `replace_watch_issues`).
`set_condition` logs only real changes, both new problems and `resolved: …`.
Warnings returned to clients are capped at 32, the last one replaced by
"N additional warnings omitted".

**`delta.rs`: `Delta`** accumulates removals, upserts, and per-path issues and
notices in the order they were observed. The index and the store apply *all
removals before all upserts*, so `Delta::remove` drops any earlier pending
upsert beneath the removed path. That makes the batch equal to sequential
application: a file created and deleted within one batch is not resurrected.
`finish` converts it into `DeltaParts` for application. `rescan_into(path)`
walks a subtree and upserts everything in it, recording warnings as a
summarized path issue.

**`scope.rs`**: `Scope` is a borrowed view of what is indexed (roots,
exclusions) plus the stop flag.

- `contains(path)` is the in-scope test; `walk(roots)` is the scoped,
  cancellable directory walk.
- `OwnedScope` is the worker's owned copy that lends out `Scope`s.
- The path helpers `identity`, `path_eq`, `path_is_under` and
  `remove_key_subtree` all compare by identity key, so they agree with the
  index and the store.

**`persistence.rs`: `Persistence`** wraps the `Store` and a `dirty` flag.

- `commit_delta` writes a delta to the store and then applies it to the live
  index. If the store write fails, the live index is still updated, the store
  is marked dirty, and a `persist` issue is raised. While dirty, incremental
  writes are skipped (the store no longer mirrors memory). Instead,
  `retry_snapshot` rewrites the whole store from the live index, at most once
  a minute, until it succeeds.

### 5.5 Indexing: `scanner.rs`, `seed.rs`, `journal.rs`, `volume.rs`, `watch.rs`, `metadata.rs`

**`scanner.rs`** is the single indexing worker thread (`compass-scanner`).
`start_scanner` creates the `WatchSet`, watches the roots that will not have a
journal *before* the first scan (so nothing is missed during it), and spawns
`scanner_loop`. Each iteration of the loop, every 200 ms or sooner:

1. stops if the stop flag is set;
2. collects triggers: `ScanTrigger::Full` (startup or rebuild), watcher paths,
   and watcher rescan requests;
3. runs a **full scan** if one was requested or 15 minutes have passed;
4. **drains the USN journals** every 2 s (up to 64 buffers per poll,
   committing each). A journal read error means the cursor is no longer valid,
   so it triggers a full scan with that reason;
5. applies **watcher changes** as an incremental scan: deduplicate to the
   topmost changed paths, remove each, and re-walk it (or just remove it if it
   no longer exists);
6. retries a dirty store.

**`seed.rs`** performs full scans (§7.2). `scan_all` marks the scan in
progress, builds a `Seed` (the new index itself, plus warnings, notices,
journals and incompleteness) via `seed_ntfs` or a plain walk, persists it
straight from the index (`publish_seed`), swaps it in with `finish_full_scan`,
and saves the journal cursors. Walk results go directly into the seed's index;
there is no intermediate map of every record.

**`volume.rs`: `VolumeTree`** is a compact namespace for one NTFS volume:
`file reference number → (parent ID, name)`. A node is 16 bytes; its name
lives in a shared arena rather than its own allocation, and the arena is
compacted once at least 1 MiB and half of it belongs to removed or renamed
nodes.

- Paths are not stored; they are derived by walking parents up to the root
  (`known_path`). Renaming a directory is therefore one map update, and every
  descendant's derived path follows automatically.
- A file with hard links has several names (`Link`s). The first known one is
  the node itself; the others live in a separate `extra_links` map, which
  stays empty for the vast majority of files, so they cost nothing.
  `add_link`, `remove_link` (which promotes another name when the first
  goes) and `link_path` manage them. Directories always have exactly one name
  (`insert`). MFT enumeration reports one name per file, so other names are
  learned from journal records as they appear.
- `from_snapshot` builds the tree from the MFT snapshot, and emits name-only
  `Entry`s for in-scope records. It memoizes directory paths, skips records
  under non-Unicode names (counting them), and rejects orphans and cycles
  (depth limit 1024).
- `resolve` falls back to `path_from_file_reference` for an unknown ancestor
  (for example, a system directory missing from the enumeration) and caches it
  as an *anchor*.
- Nodes stay in the tree until a delete record arrives, even if their metadata
  cannot be read, so later records beneath short-lived or renamed directories
  still resolve.

**`journal.rs`: `VolumeJournal`** is one volume's cursor, tree, the sets of
IDs that could not be placed (`unresolved`) or were skipped for their names
(`non_unicode`), and the name each in-progress rename started from
(`renaming`). `replay_journals` reads one buffer per volume, and
`apply_usn_change` translates each record:

- the *old-name* half of a rename is remembered in `renaming`; the
  *new-name* half carries the destination, and until it arrives the tree
  keeps the source path;
- a *delete* (the file's last name is gone) removes every known name and the
  record's own name from the index, and forgets the node;
- a **directory** record has exactly one name, so (`apply_directory_change`)
  it replaces the node's name and resolves its path:
  - *unresolved*: count it and remove its previous path if there was one;
  - *moved* (the path changed, including a case-only rename): remove the old
    path and re-walk the destination;
  - *out of scope*: ignore it, and never stat it;
  - otherwise stat it and upsert the entry. If it is gone it is removed; any
    other error is recorded as a path issue.
- a **file** record (`apply_file_change`) is read with hard links in mind. A
  record carries only one of the file's names, and NTFS may journal a change
  under *any* of them, so:
  - a *new-name* record renames exactly the name from the matching old-name
    record, removing that old path even if the tree never knew it. Without
    an old-name record, a file with one known name is moved from it;
  - a `HARD_LINK_CHANGE` record adds its name, then every known in-scope name
    is checked on disk: missing ones are removed from the index and the tree
    (never the last name);
  - any other record naming an unknown name *adds* it. It is never a move,
    because moves always come with rename records;
  - every in-scope name is then stat-ed and upserted (`refresh_links`),
    because all names share one size and timestamps. A missing name is
    removed from the index but stays in the tree, because a parent
    directory may have been renamed since the record was written.
- Within one buffer, a file is stat-ed once, however many records it has
  (`stat_cache`), unless its names changed: every record in the buffer was
  written before the buffer was read, so one read reflects them all.

`record_journal_counts` turns the two ID sets into the `journal:` issue and the
`non-unicode:` notice. `save_journal_cursors` writes `usn-cursors.json`
atomically (temporary file, then rename). That file is a checkpoint for
diagnostics; restarts do not replay from it (§12).

**`watch.rs`: `WatchSet`** owns the `notify` watcher.

- Its callback forwards changed paths (except under the data directory) as
  `WatchSignal::Paths`, and turns watcher errors or possible event loss into
  `WatchSignal::Rescan`.
- `sync(targets)` watches and unwatches roots to match `targets`, and records a
  `watch:` issue for any root it cannot watch.
- `watch_targets` decides which roots need watching: all of them without the
  NTFS backend, otherwise only those on volumes without an active journal.

**`metadata.rs`**: `entry_from_path` stats a single path into an `Entry`
(attributes from the journal record when known, otherwise from metadata).

---

## 6. `compass-cli`: the `compass` command

`crates/compass-cli/src/main.rs` handles a few reserved first words before
Clap parsing:

| Command | Action |
| --- | --- |
| `compass service install [--no-start]\|start\|stop\|uninstall [--purge]` | `parse_service_command`, then `compass_service::manage_service`, printing any messages it returns (needs an administrator terminal). |
| `compass status` | `Request::Status`, printed as pretty JSON. |
| `compass index rebuild` | `Request::Rebuild` (the service checks for administrator rights). |
| `compass search <query> …` | Search for a name that collides with a reserved word, such as `status`. |
| anything else | A search. |

Output is one path per line, with `\n`, `\r` and ESC escaped so a hostile
filename cannot inject terminal control sequences. With `--print0`, paths are
NUL-separated and unescaped; with `--json`, the whole `Response` is printed.
A closed stdout (for example `| Select-Object -First 5`) is not an error.
Warnings go to stderr. The exit code is `3` whenever the response is
incomplete, even if there are matches, because the results may be missing
entries.

---

## 7. Lifecycles

### 7.1 Startup

```mermaid
sequenceDiagram
    participant Host as host()
    participant Store as SQLite store
    participant Scanner as scanner thread
    participant Pipe as pipe thread

    Host->>Host: data dir, protect ACL (service), log::init
    Host->>Store: open + load_entries (cached index)
    Host->>Host: State::new(cached entries)
    Host->>Host: configured_scopes + exclude data dir
    Host->>Scanner: start_scanner (watch non-journaled roots)
    Host->>Scanner: ScanTrigger::Full
    Host->>Pipe: spawn pipe_server
    Host->>Host: report Running to SCM, wait for stop
```

Searches work right away against the cached index, but report
`complete = false` until the first full scan finishes, so the CLI exits with
`3` instead of pretending the results are current.

### 7.2 Full scans

**Foreground (portable path).** One cancellable walk of all roots. Entries keep
walk order, so results list in a stable order.

**Service (NTFS path), per volume** (roots are grouped so each volume is
enumerated once):

1. **Bookmark the journal first.** `query_usn_cursor` runs *before*
   enumeration, so any change that happens during the scan is replayed
   afterwards and none is lost.
2. **Enumerate the MFT** and build the `VolumeTree`, which yields name-only
   entries.
3. **Publish names early.** `publish_partial_volume` builds a new index from
   these names plus everything already known on other volumes. It is built
   outside the lock and only swapped in under it. Files on a large drive become
   findable by name in seconds, while the scan is still marked in progress.
4. **Index from the metadata walk** (`seed_volume`). The scoped walk of the
   volume's roots goes straight into the new index; it is authoritative for
   what it reaches, including second hard-link names the MFT omits. Then the
   names in the partial publish that the walk did not reach (in directories it
   cannot list, say) are stat-ed individually; files that vanished are
   dropped; files whose metadata is still unknown keep their MFT record and
   make the scan incomplete. The early publish takes ownership of the MFT
   names, so they are never held twice.
5. Keep the `VolumeJournal` for live replay.

If a volume has no usable journal or enumeration fails, Compass falls back to
the portable walk for those roots, uses notifications for them, and adds a
warning.

**After either path:** the new index is written to the store and then
replaces the old one, the scan's warnings, notices and
completeness are recorded, and every per-path, journal and notice condition is
cleared, since the fresh scan reconciles them. Watch issues are re-evaluated by
the following `WatchSet::sync`. A full scan is cancelled (publishing nothing)
if a stop arrives.

### 7.3 Live updates

| Source | Covers | Granularity |
| --- | --- | --- |
| USN journal | Roots on journaled NTFS volumes (service mode) | Exact per-record changes, every 2 s |
| `notify` watcher | Every other root (all roots in foreground mode) | Changed paths, re-walked as subtrees |
| Periodic full scan | Everything, every 15 min | Full reconciliation |

Both incremental sources produce a `Delta`, committed through `commit_delta`
(store first, then index). Watcher overflow or errors, and journal read
failures, escalate to a full scan.

### 7.4 Persistence failures

If writing the store fails, the live index is updated anyway, the store is
marked dirty, and a `persist` issue makes the index incomplete. About once a
minute the scanner rewrites the store from the live index. When that succeeds,
the issue clears.

### 7.5 Shutdown

When a stop arrives (SCM Stop/Shutdown or Ctrl+C):

1. The host reports `StopPending` (checkpoint 1, 30 s wait hint) and sets the
   shared stop flag. Walks, MFT enumeration and journal draining all check it
   and return promptly.
2. A throwaway client connects to the pipe, waking the listener from
   `ConnectNamedPipe` so it notices the flag.
3. The pipe thread is joined (checkpoint 2), then the scanner thread.
   Per-client threads hold nothing the shutdown waits for.
4. The SCM is told `Stopped`, with a failure exit code if the listener had
   failed.

---

## 8. Completeness: when results are trustworthy

`State::complete()` is true only when **all** of these hold:

- the last full scan finished with full coverage (`scan_complete`);
- no scan is currently running;
- there are no unresolved `path_issues` (for example "metadata unavailable for
  …");
- there are no category `issues` (`watch:`, `journal:`, `persist`,
  `cursors`).

How conditions clear:

- **Per-path issues** clear when that path is later indexed or removed.
- **Category issues** clear when their cause succeeds: the watch is
  established, the journal places every record, the store write succeeds, the
  cursor file is saved.
- **A full scan** reconciles everything except watch issues.

*Notices* (non-Unicode names skipped by policy) are reported with the warnings
but never affect completeness: they describe a deliberate choice, not a gap.
Files that vanish before they can be read are silent removals, not warnings.

---

## 9. Threads and locking

| Thread | Created by | Does |
| --- | --- | --- |
| Main / `service_main` | process start / SCM | Startup, then waits for the stop signal and coordinates shutdown. |
| `compass-scanner` | `start_scanner` | **The only writer of the index.** Full scans, journal replay, watcher updates, store writes. |
| `compass-pipe` | `host` | Accept loop. |
| `compass-pipe-client` (one per connection) | `pipe_server` | Reads one request, takes the state **read** lock, writes the reply. |
| notify's internal thread | `WatchSet::new` | Sends `WatchSignal`s to the scanner through a channel. |

Everything shares one `RwLock<State>`. Readers (searches, status) run in
parallel. Write locks are held briefly: index construction (full scans,
partial publishes) happens *outside* the lock, and only the swap happens under
it. This is safe because only the scanner thread modifies the index, so a
snapshot it read earlier is still current when it swaps.

Incremental `apply_delta` runs under the write lock; its cost is proportional
to the size of the change. Full scans still rebuild the whole index, so they
are not constant-time.

---

## 10. Security model

The service runs as LocalSystem and can see every file, so its IPC surface is
kept deliberately small:

- **Pipe ACL** `D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;0x0012008b;;;AU)`:
  SYSTEM, Administrators and the owner have full control; Authenticated Users
  may only read and write pipe data. Ordinary clients cannot create pipe
  instances. Remote clients are rejected.
- **Visibility.** Every local user can search every indexed filename and its
  metadata, including names in folders they could not open. This was an
  explicit product decision. Opening files is still governed by Windows
  permissions, and the IPC offers no content reads and no command execution.
- **Rebuild** requires Administrators membership, checked against the caller's
  identification-level token.
- **Anti-impersonation, both ways.** The client connects at identification
  level, so the server cannot act as it. The client refuses a pipe not owned by
  SYSTEM or Administrators, so a program that grabbed the pipe name first
  cannot pose as Compass. The server refuses to start if it cannot create the
  *first* pipe instance, so it cannot be silently shadowed either.
- **Data and install directories** get protected DACLs: the data directory is
  SYSTEM and Administrators only (it holds the full filename database and the
  log); the install directory is also readable and executable by Users.
- **Hostile names.** The CLI escapes control characters in paths it prints.

---

## 11. Testing

Unit tests sit next to the code they cover (`#[cfg(test)] mod tests` in each
module):

| Area | What is covered |
| --- | --- |
| core | Substring/trigram/case behavior, wildcard and filter composition, fuzzy ranking and the completeness of trigram pruning, unknown metadata, local-date semantics, incremental updates and subtree edge cases, exact path rebuilding (separators, `C:\` and `/` roots, UNC), component identity (case, separators, final sigma), in-place metadata refreshes, pruning and compaction, batched directory removal and re-creation, tree-based and case-sensitive `--under`, early stop at the limit, posting-list encoding, seeking and intersection, SQLite round trips, identity-keyed upserts, range deletes, schema replacement. Plus an ignored one-million-entry benchmark ([BENCHMARKS.md](BENCHMARKS.md)). |
| windows | USN record parsing (including malformed and unpaired-surrogate records), the `FSCTL_*` codes against the Windows SDK, file-ID resolution, walker exclusions, symlinks and junctions, missing roots, cancellation, non-Unicode names. Plus an ignored live NTFS test that needs elevation. |
| service | Frame round trips and malformed sequences, request framing, delta ordering, completeness rules, warning limits, tree derivation, hard-link bookkeeping and name-arena compaction, journal replay against real temporary directories (short-lived and renamed directories, unknown parents, scope, stat caching, non-Unicode names, and real hard links: added, written through either name, renamed, removed under a record naming another name, last name deleted), partial publishes, indexing a volume from its walk (vanished MFT names dropped, walk-only hard-link names added), watch targets, prompt scanner shutdown, and live pipe tests (early disconnects, concurrent clients, rebuild authorization, owner verification). |
| launch | Both argument grammars, the options each management action accepts, and the installer/launcher contract. |
| install | Purging a data or install directory: full removal, idempotence, keeping only the running executable, and never following junctions out of the directory. The `PATH` entry: added once however an existing entry is spelled (case, quotes, trailing separator, `%VAR%` references), removed without touching other entries, and the raw registry value's type and unexpanded entries kept (against a scratch key of the current user). |

`scripts/smoke-test.ps1` uses already-built binaries (`-BuildDir`, by default
`target\debug`). It starts an isolated, hidden
foreground host on a private pipe and data directory, then drives the real CLI
through search, fuzzy matching and filters, file creation, a directory rename,
deletion, and reconciliation after the host was down while files changed.

CI (`.github/workflows/ci.yml`) runs formatting, Clippy with warnings denied,
the tests, a release build and the smoke test on Windows, and the core tests
on Ubuntu.

The installed service (install, NTFS journal replay, stop and restart,
crash recovery, rebuild, uninstall and purge) is checked by hand on a
disposable VM, as described in [DEVELOPMENT.md §6](../DEVELOPMENT.md#6-testing-the-installed-service).

---

## 12. Known limits and direction

- **Hard-link names the tree has not seen yet can go stale.** MFT
  enumeration reports one name per file, so a second name that only the
  metadata walk found (most System32 files have one in WinSxS) is in the
  index but not in the tree. When the file changes through another name, that
  second name's size and timestamps are not refreshed until a journal record
  mentions it or the next full scan runs. For the same reason, the early name
  publish (§7.2) lacks those names until the metadata walk finishes.
- **The installed service is validated by hand, not automatically.** A
  whole-drive run on a VM (392k entries; see [BENCHMARKS.md](BENCHMARKS.md))
  covered install, NTFS replay, update bursts, restarts, crashes, a reboot,
  standard-user access, journal replacement and purge. The smoke test covers
  foreground mode only. Journal truncation and multiple volumes are untested.
- **Live updates wait for a running full scan** to finish (about 36 s for a
  400k-entry drive), and every start re-enumerates the MFT.
- **Persistence stores paths, not file identity.** The NTFS `VolumeTree` is
  rebuilt from a fresh enumeration at every start, and `usn-cursors.json` is
  not used to replay changes made while the service was down; the startup
  full scan reconciles them instead.
- **Path identity is case-folded** for every path, which is correct on
  Windows only.
- **Names that are not valid Unicode are skipped** rather than stored
  losslessly.
- **Clients collect all results in memory** before printing; framing streams
  the reply, but the CLI does not.
- **Memory.** The index costs about 220 bytes per entry and the `VolumeTree`
  about 70 more per MFT record (measurements in [BENCHMARKS.md](BENCHMARKS.md)).
  What remains is mostly the trigram postings (about a third of the index),
  names, and the tree duplicating the names of indexed files. Merging the tree
  into the index (Everything keeps one structure keyed by file reference
  number) would remove that duplicate, at the cost of NTFS identity inside the
  portable core. During a full scan the metadata walk is still collected as a
  list of `Entry` values before indexing; streaming it would lower the scan
  peak further.
- **Toward Linux:** `protocol`, `launch` and `log` are already portable;
  `state`, `delta`, `scope` and `persistence` have no Windows dependencies and
  are the next to move out of `windows/`. A Linux backend would add an
  inotify-based watcher, a Unix-socket transport and a user-level daemon. There
  is no NTFS-style journal to rely on there.
- **Content search** (local embeddings) is a later, separate pipeline. Its
  authorization must not inherit the "everyone sees every filename" decision.

See [AGENTS.md](../AGENTS.md) for the full list of priorities.
