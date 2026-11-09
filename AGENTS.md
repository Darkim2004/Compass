# Compass: guide for future development sessions

## Purpose and source of truth

Compass is a Rust terminal file finder. Windows filename/path/metadata indexing
comes first; Linux and local embedding-based content search are future goals.
Performance and correct incremental updates are central requirements.

Read `README.md` for usage, `docs/ARCHITECTURE.md` for a module-by-module
explanation, `DEVELOPMENT.md` for the human contributor workflow (setup, test
loop, installed-service testing, change checklists), and `docs/BENCHMARKS.md` for
measured workloads. Keep them in sync when the design changes. Inspect the
code before assuming a feature from the original plan is implemented. This
guide describes the implementation inspected on 2026-11-07, not a claim that
every planned capability is complete. Update it when architecture changes.

## Current architecture

Cargo workspace, edition 2021, four crates:

| Component | Responsibilities |
| --- | --- |
| `compass-core` | Serializable records, query validation/matching, in-memory index, SQLite store. No Windows API dependencies. |
| `compass-windows` | Fixed-drive discovery, portable recursive scan, metadata collection, NTFS enumeration/journal APIs, notification wrapper. Windows code is gated with `cfg(windows)`. |
| `compass-service` | Windows SCM integration, foreground host, indexing worker, recovery, configuration, named-pipe client/server and installation. Non-Windows service functions currently return unsupported errors. |
| `compass-cli` | `compass` binary: Clap arguments, local query validation, IPC requests, path/JSON/NUL output and exit codes. It delegates management to the service crate. |

The other binary is `compass-service`. Both must be built and kept together for
installation. Release settings use thin LTO, one codegen unit, and stripping.
There is no separate filesystem-provider trait or Linux daemon yet.

### Service crate layout

`lib.rs` is only the public facade (re-exports plus `request`,
`manage_service`, `run_foreground`, `run_service`) and picks a platform module.
Portable modules: `launch` (argument parsing), `protocol` (IPC types and the
length-prefixed framing for both requests and replies; its tests run on Linux),
`log`, and `unsupported` (non-Windows stubs). Everything else lives in
`windows/`, one file per responsibility:

- host lifecycle: `host` (SCM/foreground startup and shutdown), `config`
  (data directory, `config.json`, environment overrides), `install` (SCM
  commands), `path_env` (the machine `PATH` entry);
- IPC: `client`, `server`, `security` (pipe-owner checks, client
  authorization, ACLs, `LocalMemory`/`security_descriptor` helpers);
- index state: `state` (`State` and its conditions; fields are private and
  every transition is a method), `delta`, `scope` (path identity, `Scope`,
  `OwnedScope`), `persistence`;
- indexing: `scanner` (worker loop), `seed` (full scans), `journal` (USN
  replay), `volume` (`VolumeTree`), `watch` (notify watcher and watch issues),
  `metadata`.

Unit tests live in each module's `#[cfg(test)] mod tests`. Shared fixtures are
in `test_support.rs` and `windows/test_support.rs`. `state`, `delta`, `scope`
and `persistence` have no Windows API dependencies, but they still sit under
`windows/` until a second platform needs them.

### Records, search, and persistence

- `Entry` contains Unicode `String` path/name, optional size and creation/
  modification timestamps (Unix seconds), directory kind, and Windows-style
  attribute bits. Unknown metadata is distinct from zero and fails metadata
  predicates. Non-Unicode native filenames are skipped and reported as
  *notices* (shown with warnings, but they never make the index incomplete);
  journal/MFT records keep a lossy name plus `name_is_unicode` so their IDs
  still resolve paths. Lossless native-name storage remains future work.
- `SearchRequest` and `Response` are shared by CLI and service; responses carry
  completeness and warnings. Preserve documented CLI behavior and exit codes.
  Plain queries are case-insensitive filename substrings; fuzzy search is opt-in.
- `SearchIndex` (`index.rs`) stores a tree of path components: `Node`s
  (parent, name in a shared arena, flags) found through a hashbrown
  `HashTable` keyed by parent and folded name, plus 32-byte metadata `Slot`s
  and delta-compressed trigram postings with skip points (`postings.rs`).
  Paths are rebuilt only for returned records, so `active_entries()` yields
  owned `Entry` values built on demand. Candidates are verified by the real
  matcher. Fuzzy matching uses OSA edit distance, with length/gram pruning.
  A metadata refresh reuses its slot; removals prune nodes; compaction
  renumbers in place once garbage reaches the live count. A returned path
  uses the latest spelling of ancestors known only as ancestors.
- The index's path identity currently replaces backslashes with `/` and folds
  case unconditionally. Search case sensitivity does NOT change this identity
  rule. This must change before supporting case-sensitive Linux filesystems or
  Windows directories containing distinct names differing only in case.
- `Store` uses bundled SQLite through `rusqlite`, schema version 2 guarded by
  `PRAGMA user_version`. Its `entries` table is keyed by `path_identity_key`
  (the same identity as the in-memory index), so subtree deletes are primary-key
  range scans via `descendant_key_range`. The store is a startup cache: older
  schemas are discarded and rebuilt by the first scan, not migrated.
  Snapshot replacement and delta updates are transactional. WAL is **not**
  currently configured; do not assume the planned WAL behavior already exists.

### Indexing and request flow

1. CLI builds/validates a request, connects to the local pipe, and formats results.
2. Service loads persisted entries into `Arc<RwLock<State>>`, serves cached results
   as incomplete during initialization, and starts the indexing worker.
3. Installed service mode attempts NTFS enumeration with file/parent references,
   publishes names before the metadata walk, then enriches size/timestamps.
   USN timestamps describe journal events; never use them as file modification
   times. Querying the in-memory index does not stat each returned file.
4. The worker polls USN changes per volume (one enumeration/journal per volume,
   however many roots it holds) and applies ordered deltas (`Delta`: a removal
   discards earlier pending upserts beneath it) to the store, then the index.
   Each volume keeps a compact whole-volume `VolumeTree` (ID → parent, name);
   paths are derived on demand and metadata lives in the search index. Nodes
   stay mapped until a delete record, even if stat fails, so records beneath
   short-lived or renamed directories still resolve. Unknown ancestors are
   resolved with `OpenFileById`; failures are counted as a journal issue, not
   a rescan. Out-of-scope records are never stat-ed. A moved directory is
   rescanned at its destination. Only journal read failures force a rescan.
   Each poll drains up to 64 journal buffers (1 MiB each), committing per
   buffer; repeated records for an unmoved file within one buffer share one
   metadata read.
5. Notifications cover only roots without an active journal (all roots in
   foreground mode); the watch set is re-synced after each full scan. Watcher
   overflow/errors request reconciliation. A full scan also runs every 15 minutes.
6. Foreground mode intentionally uses scan/watch rather than the privileged NTFS
   path. Its smoke test does not validate the NTFS service backend.

Completeness (`State::complete`) = last full scan complete, no scan in progress,
and no unresolved conditions. Per-path issues clear when that path is later
indexed or removed; category issues (`watch:`, `journal:`, `persist`,
`cursors`) clear when their cause succeeds; a full scan reconciles all but watch
issues. Files that vanish before they are read are silent removals, not
warnings. A failed store write leaves the live index updated and rewrites the
store from it later (at most once a minute). `Status` reports two times:
`last_full_scan_unix` (set only when a full scan finishes) and
`last_update_unix` (any index change: full scan, partial NTFS publish, or
delta). They replaced `last_scan_unix`, which deltas also refreshed despite
its name.

Current persistence stores paths, not a durable volume/file-ID graph. In-memory
NTFS mappings are rebuilt at startup. `usn-cursors.json` is a checkpoint artifact,
not sufficient for restart replay without enumeration. Full scans and the
partial NTFS seed still rebuild the whole index; do not describe all updates as
constant-time. The partial NTFS seed of each volume is built outside the lock
and keeps every other volume's cached results until that volume is seeded.

Shutdown uses an explicit stop flag (not channel disconnection): scans, MFT
enumeration and journal draining are cancellable, the SCM sees `StopPending`
with checkpoints, and failures end with a service-specific exit code so
recovery actions apply. Pipe client threads hold nothing shutdown waits for.
Host messages go to `logs\service.log` in the data directory (about 1 MiB, one
rotated copy; foreground also mirrors to stderr). Configured roots,
exclusions and `COMPASS_DATA_DIR` are made absolute once at startup.

### Host, IPC, and permissions

- Installed service: `CompassIndexService`, LocalSystem, automatic startup and
  failure recovery. Binaries go under Program Files; database/configuration under
  `%ProgramData%\Compass`. Do not install/start it merely to run ordinary tests.
- Management grammar: `compass service install [--no-start] | start | stop |
  uninstall [--purge]`, parsed by `launch::parse_service_command` into a
  `ServiceCommand` and shared with `compass-service --<action> [option]`.
  `manage_service` returns messages for the caller to print.
  - `install` starts the service at once; with no `config.json` it indexes
    every fixed drive. `--no-start` registers without starting and prints the
    `config.json` path. Both add `%ProgramFiles%\Compass` to the machine
    `PATH` (`path_env`; raw `REG_EXPAND_SZ` value kept, no duplicates,
    `WM_SETTINGCHANGE` broadcast). Services, including the VM's SSH server,
    only see the new `PATH` after a reboot, so `where compass` in a new SSH
    session fails until then. The service is still auto-start, so it starts at the
    next boot regardless.
  - `uninstall` stops and deletes the service (and succeeds when it is
    absent), keeping `%ProgramFiles%\Compass` and the data directory.
    `--purge` deletes both and the `PATH` entry, never following junctions
    out of them. If the
    purging CLI is the installed copy, it is renamed into `%TEMP%` and
    scheduled for deletion at restart (`MoveFileExW`), so the install
    directory is removed at once and an immediate reinstall is unaffected.
- `config.json` specifies roots/exclusions. Default discovery covers fixed drives
  with drive letters, not every mount-point-only volume or network share.
- Foreground defaults: current directory and `.compass-dev` data. Overrides:
  `COMPASS_ROOTS`, `COMPASS_DATA_DIR`, `COMPASS_EXCLUSIONS`, `COMPASS_PIPE_NAME`.
  Root/exclusion lists use semicolons. The client must use the same pipe override.
- Pipe `\\.\pipe\Compass.Index.v1` is local-only. Four-byte little-endian lengths
  frame JSON messages. Search replies use start/chunk/end frames; 4 MiB is a
  per-frame/request limit, not a total result limit. Clients currently assemble
  all returned entries in memory before formatting; end-to-end streaming is future work.
- Every local account may search indexed filenames/metadata, including restricted
  paths. This was an explicit user decision. File reads remain governed by the
  OS. Rebuild/installation require administrative rights. Do not add content-read
  or arbitrary command-execution operations to this privileged IPC surface.
- Keep explicit pipe ACLs and first-instance protection. Ordinary clients must
  not receive pipe-instance creation rights. Owner rights support foreground
  hosts. Byte pipes already use byte read mode: do not reintroduce
  `SetNamedPipeHandleState` without the required rights; it previously caused
  `Access is denied` on every query.
- Only a failure to create the *first* pipe instance stops the listener (that is
  the squatting protection). `ERROR_NO_DATA` from `ConnectNamedPipe` (a client
  left before the wait) and other per-instance failures are retried with backoff.
  Clients wait (up to 5 s, `WaitNamedPipeW`) on `ERROR_PIPE_BUSY`.
- Clients open the pipe with `SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION`
  (the server can identify, never impersonate, callers; the rebuild admin
  check works at that level) and refuse a pipe whose owner is not SYSTEM or
  Administrators. With a `COMPASS_PIPE_NAME` override the current user is also
  accepted, because foreground hosts run as that user.

## Development priorities

### 1. Stabilize the Windows index and installation

- The installer and `main.rs` share `parse_launch_args`/`service_launch_arguments`
  (`--service` or no arguments select SCM mode), covered by a unit test. This
  does not by itself validate installed startup.
- The installed service passed a whole-drive test on a disposable VM
  (2026-11-07; numbers in `BENCHMARKS.md`, details under "Build and
  validation"). Still untested: journal *truncation* (a cursor older than the
  journal's first USN), a sustained journal-less volume (Windows recreated a
  deleted C: journal within a second), multiple volumes, and drives well
  beyond 400k entries.
- **Hard links (fixed 2026-11-07).** `VolumeTree` used to keep one name per
  file ID, so a journal record naming a file's other name looked like a move
  and dropped the previous name from the index until the next full scan.
  396 of 400 sampled System32 DLLs have a second name in WinSxS. Now:
  - files keep every known name (`Link`s; extra names live in a separate,
    rarely populated map);
  - an unknown name without a rename record is an *additional* name, never
    a move;
  - `RENAME_OLD_NAME` is remembered so `RENAME_NEW_NAME` renames exactly
    that name;
  - `HARD_LINK_CHANGE` checks every known in-scope name against the disk,
    because NTFS may journal it under any of the file's names (as the
    Everything developer also reports);
  - every write refreshes all names, and `FILE_DELETE` removes all of them.

  Directories keep the single-name move logic. `live_hard_links_survive_journal_replay`
  (ignored, elevated) checks nine steps against the real journal. Remaining
  gap: MFT enumeration reports one name per file, so a second name found only
  by the metadata walk is unknown to the tree. Its size and timestamps go
  stale when the file is changed through another name, until that name
  appears in a record or the next full scan. Registering those names at seed
  time would need about 42k extra file-ID lookups on a Windows install.
- Changes during a full scan are applied only when it finishes (about 36 s on
  the VM), and every start re-enumerates the MFT (about 25 s). Searches fail
  for the first seconds after a cold boot while the cached index loads (the
  pipe starts after `load_entries`; about 6 s for 392k entries).
- Non-admin `compass service ...` fails with a raw "connect to Service Control
  Manager ... os error 5"; a hint to use an administrator terminal would help.
- Persist volume identity, file identity, directory entries/hard links, parent
  relationships, and change revisions. Commit checkpoints with indexed changes
  and define migrations/rebuild behavior. Cover journal replacement/truncation,
  initial-scan races, directory moves, ID reuse, disconnected drives and crashes.
- Make readiness distinguish name coverage, metadata enrichment, update lag,
  and inaccessible scopes. Recovery should clear resolved transient conditions.
- **Memory (reduced 2026-11-09).** The index used to keep every path twice
  and every name three times (about 850 bytes per entry; the service sat at
  about 500 MiB private for 464k entries and peaked near 900 MiB during its
  first scan). Now the index is a component tree (see "Records, search, and
  persistence"), about 166 bytes per entry; the `VolumeTree` keeps its names
  in an arena; scans stream the MFT names and the metadata walk into the
  indexes being built; the store loads into and saves from the index without
  copying it. On the VM (468k entries): first scan 21 s with a 214 MiB
  private peak, then 184 MiB private idle (index plus tree is 108 MiB of
  live heap; the rest is SQLite and heap the allocator kept after the scan).
  Breakdown and history in `docs/BENCHMARKS.md`. Remaining ideas: merge the
  `VolumeTree` into the index (Everything keeps one structure keyed by file
  reference number), smaller trigram postings, and less whole-index work
  under write locks (each partial publish and full scan still builds a new
  index while the old one is live).

### 2. Build Linux support through explicit platform boundaries

- The service is split into per-responsibility modules (see "Service crate
  layout"), and `protocol` is already portable. Next, move the platform-neutral
  index modules (`state`, `delta`, `scope`, `persistence`) out of `windows/`
  into shared orchestration, keeping host/transport code per platform. Move the
  portable scanner out of the Windows-named crate when it gains a second consumer.
  Introduce small snapshot/change-provider interfaces where concrete reuse needs
  them; keep raw OS handles and journal structures in platform adapters.
- Define lossless native-name storage, display/search keys, and platform-specific
  path identity. Unix names can contain non-UTF-8 bytes and literal backslashes;
  Windows names can contain unpaired UTF-16. Case folding is matching policy,
  not a universal file identity. Include volume/device identity and file-ID reuse
  semantics; do not identify files solely by inode or drive letter.
- Start a Linux backend with bounded walking plus inotify-backed notifications,
  explicit overflow recovery and restart reconciliation. Do not assume Linux has
  a generally available NTFS-equivalent persistent journal or instant whole-disk
  enumeration. Begin with user-configured roots and ordinary user permissions.
- Add Unix-domain-socket transport and a foreground/user-daemon host; add systemd
  integration separately. Make socket access and any metadata sharing explicit
  rather than copying LocalSystem/machine-wide Windows defaults automatically.
- Preserve the CLI contract, extend Linux CI beyond core tests, and cover native
  names, case-distinct paths, hard links, symlinks, mount boundaries, exclusions,
  overflow, restart recovery, and permission failures.

### 3. Add content indexing after ordinary indexing is reliable

- Create an independent extraction/chunking/embedding pipeline keyed by stable
  file identity and content revision. File events enqueue bounded background
  work; expensive extraction/inference must not block filename search.
- Version extractors, chunking, embedding models and vector dimensions; define
  invalidation, deletion, retries, unsupported formats, and model migration.
  Benchmark a small local model before selecting a permanent vector backend.
- Keep semantic queries optional and separate from ordinary filename matching.
  Do not silently change default search ranking or require model downloads to
  search filenames. Add lexical/content/vector retrieval composition deliberately.
- Revisit authorization: machine-wide filename visibility is authorized, but does
  **not** authorize exposing privileged document text, chunks, or embeddings to
  every local user. Prefer extraction outside the privileged indexer and enforce
  content access with the caller's permissions.

## Build and validation

From the workspace root, with a working native Rust toolchain:

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --workspace --release
powershell -ExecutionPolicy Bypass -File scripts/smoke-test.ps1 -BuildDir target/release
```

Use `--offline` when dependencies are already cached and network is restricted.
Do not treat a failed dependency download as a code failure. Keep `Cargo.lock`.
The smoke test starts a hidden, isolated foreground process, cleans it up, and
leaves fixture/logs under `.tools/smoke-*`. It tests search/fuzzy/filters,
create/rename/delete and reconciliation after downtime. It needs local pipe
access, which a restricted tool sandbox may block.

Manual tests:

```powershell
cargo test -p compass-core --release benchmark_one_million_entries -- --ignored --nocapture
cargo test -p compass-windows live_ntfs -- --ignored --nocapture
```

The live NTFS test requires an administrator token and NTFS temporary directory;
it creates/removes its own files and does not modify journal configuration.
Last verified on 2026-11-07. On a disposable Windows 11 VM (elevated SSH
session, Pacific time zone):

- `cargo test --workspace` passed (55 tests at the time).
- The live NTFS test passed, the first successful live run.
- Installed service against one small fixture root:
  - install registered LocalSystem, auto-start and both restart actions;
  - the first scan completed with no "USN unavailable" warning;
  - journal-only updates (create, rename, resize, delete, directory moves
    within, out of and back into the root) appeared within about 2 s;
  - exclusions and changes outside the root stayed out of results;
  - stop took about 0.2 s, and changes made while stopped were reconciled
    on the next start;
  - after the process was killed, the SCM restarted it after 5 s;
  - the admin rebuild ran, and uninstall removed the service and pipe;
  - `install --no-start` left the service stopped until `config.json` was
    written and `service start` ran; `status` showed `last_update_unix`
    advancing past `last_full_scan_unix` after a live change;
  - `uninstall --purge` removed both directories, both from the
    distribution folder and when run by the installed CLI itself (its
    executable was parked in `%TEMP%` with a pending restart deletion), and
    a reinstall straight afterwards was unaffected.

Whole-drive test on the same VM (commit `d8d8396`, default configuration, all
of C:, 392k entries; measurements in `BENCHMARKS.md`):

- the first scan completed in 32 s with no warnings; searches took 5–100 ms
  for typical queries;
- bursts of 10,000 creates, a rename of their parent, 1,000 resizes and
  10,000 deletes were each reflected within about 2 s;
- stop/start, two consecutive crashes (restarts after 5 s, then 30 s),
  a clean stop at reboot and automatic start after it all worked, and the
  file parked by a self-purge was deleted at boot;
- a standard user (Medium integrity) could search, including names in
  another user's profile that it cannot list. Rebuild, service management,
  reading `index.db` or the log, and writing to the install directory were
  all refused;
- a deleted and recreated C: journal was detected ("USN journal changed"),
  rescanned, and followed afterwards;
- memory did not grow across repeated full scans;
- hard links failed at first. After the fix, the same scenario through the
  installed service (add a link, write through each name, rename one, remove
  them one by one) matched the disk at every step, and System32 files are
  found under both of their names.

Memory breakdown (`live_memory_breakdown`, ignored, elevated): see
`docs/BENCHMARKS.md`.

Memory pipeline (`scan_pipeline_memory_peak`, ignored, no elevation needed):
see `docs/BENCHMARKS.md`.

Locally on Windows (2026-11-09): `cargo test --workspace` (83 tests, plus 5
ignored live, memory or benchmark tests), formatting and Clippy passed. In
WSL: `cargo clippy -p compass-core -p compass-service --all-targets -- -D
warnings`, the core tests and the portable service tests passed. On the VM
the same day: the release tests, `live_ntfs`, `live_hard_links`, both memory
tests on the whole of C:, the release smoke test, and the installed service
(first scan, searches, hard links, bursts, restart, rebuild, purge).

Earlier results (2026-11-04): release build and release smoke passed; the
smoke test has not been rerun since. Revalidate after changes
instead of relying on these historical results.

## Environment lessons for a new session

- Initial workspace was empty and was not a Git checkout. Check current state
  before assuming Git metadata, a remote, or an installed service exists.
- Rust/Cargo were initially absent from PATH. This machine now has a local GNU
  toolchain in `.tools/cargo` and `.tools/rustup`, and a portable 64-bit compiler
  in `.tools/mingw64`. These are ignored local artifacts, not clone prerequisites.
  `scripts/dev-env.ps1` selects them without permanently changing the system.
  Fresh machines can instead use stable Rust MSVC plus C++ Build Tools.
- If PowerShell script policy prevents dot-sourcing, set variables directly:

  ```powershell
  $env:CARGO_HOME = "$PWD\.tools\cargo"
  $env:RUSTUP_HOME = "$PWD\.tools\rustup"
  $env:PATH = "$PWD\.tools\cargo\bin;$PWD\.tools\mingw64\bin;$env:PATH"
  ```

  Put 64-bit MinGW first. The pre-existing `C:\MinGW` compiler was 32-bit and
  caused `64-bit mode not compiled in` / `Invalid bfd target` linker errors.
  Bundled SQLite needs a functioning native C compiler as well as Rust.
- `An Application Control policy has blocked this file` / OS error **4551** is
  an execution/load restriction, not a compiler diagnostic or a Defender-only
  issue. It affected generated build scripts, procedural-macro DLLs, tests and
  Compass binaries. Defender folder exclusion and antivirus deactivation alone
  initially did not resolve it. The user later changed the machine policy and
  native tests/build/smoke succeeded. Check the current state; do not assume it
  remains blocked, repeatedly reinstall Rust, or disable security settings.
  Report the exact blocked artifact if it recurs. Cached-artifact cleaning once
  helped a dependency rebuild, but did not generally resolve policy restrictions.
- Win32 error **5** is distinct: raw volume access/SCM may require genuine UAC
  elevation. Tool `require_escalated` means outside the sandbox, not necessarily
  an administrator token. `fsutil usn queryjournal C:` succeeding did not prove
  the NTFS backend could open its required raw-volume handle.
- Win32 error **1** (`ERROR_INVALID_FUNCTION`) from an `FSCTL_*` call means NTFS
  did not recognize the control code. The transfer method is part of each code:
  `FSCTL_QUERY_USN_JOURNAL` is `METHOD_BUFFERED` (`0x000900F4`), while the
  enumerate/read codes are `METHOD_NEITHER`. A wrong method silently pushed the
  installed service onto watch/rescan until 2026-11-07;
  `fsctl_codes_match_the_windows_sdk` now pins all three codes to SDK values.
- Date filters (`--created`, `--modified`) use local midnight. Test fixtures
  must not assume a particular time zone. A test written against UTC timestamps
  passed in Italy (UTC+1) and failed on a Pacific-time VM.
- Privileged and installed-service tests have been run on a disposable Windows
  VM over SSH. Ask the user whether it is still available, and for its address
  and credentials; never store credentials in the repository. The remote
  default shell is `cmd`, which mangles nested quotes and limits a command
  line to 8191 characters (a longer `-EncodedCommand` silently produced no
  output). Upload a `.ps1` with `scp` and run it with
  `powershell -NoProfile -ExecutionPolicy Bypass -File`. An administrator's
  SSH session there has a full (High integrity) token. A temporary standard
  account can SSH in too, but files it should run must grant it read access
  explicitly: `C:\Users\Public` only grants interactive logons, and SSH is a
  network logon. Its profile stays loaded until a reboot. To test uncommitted
  changes without dirtying the VM's checkout, copy it (excluding `target` and
  `.git`) to a scratch folder and `scp` the changed files on top. Install with
  `--no-start`, and finish with `uninstall --purge`.
- Text files have been damaged by repeated re-encoding (UTF-8 read as a
  legacy code page and saved again). It produced `â†’` in this file, and turned
  a `"\u{FFFD}"` literal in two `compass-windows` tests into multi-character
  garbage, so those assertions silently passed without checking anything. Use
  `\u{...}` escapes for non-ASCII characters in Rust literals, and check
  edited files for sequences like `Ã`, `Â` or `â€`.
- Network downloads and named-pipe/WSL access sometimes failed in the sandbox
  and worked through the normal tool approval mechanism. Inspect the error;
  don't conflate sandbox, UAC, firewall/network, script policy, and Application
  Control. Do not work around an approval rejection through another tool.
- Existing WSL Ubuntu has Rust and GCC and successfully ran core tests/benchmarks.
  It is an optional fallback, not evidence that the Linux service is implemented.
  Some sessions required outside-sandbox permission to access WSL. Example:

  ```powershell
  wsl -d Ubuntu -- bash -lc 'cd /mnt/c/Universita/compass && CARGO_TARGET_DIR=target/linux cargo test -p compass-core'
  ```

  Keep Linux build artifacts separate and let Linux use its own Cargo/Rustup;
  do not point it at the Windows `.tools/cargo` executable installation.
- A documentation-only change does not require recompiling the entire workspace.
  Run targeted checks for code changes, then the relevant acceptance checks.
