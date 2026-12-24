# `compass-service`: the host

This crate is the largest and most stateful. Its source tree:

```
src/
├── lib.rs            public facade: re-exports + request/manage_service/run_*
├── main.rs           compass-service.exe: parse args, dispatch
├── launch.rs         Launch modes and argument parsing
├── protocol.rs       Request/Reply/Status + wire framing
├── exchange.rs       a client's side of a request, over any stream
├── serving.rs        the server's side, over any stream
├── release.rs        where releases are published
├── known_drives.rs   what a client takes out of a reply
├── bounded.rs        a look that may hang, for a client
│   host lifecycle ─── host.rs  config.rs
│   index state ────── state.rs  changes.rs  delta.rs  scope.rs
│                      persistence.rs
│   indexing ───────── units.rs  scanner.rs  scanner/  seed.rs  journal.rs
│                      volume.rs  journal_creation.rs  metadata.rs
│   drives, watches ── drives.rs  parked.rs  watch.rs  root_cell.rs
├── test_support.rs   shared test fixtures
├── linux/            the platform module outside Windows
│   ├── mod.rs        module list, what is still refused or empty there
│   │   IPC ──────────── endpoint.rs  client.rs  server.rs  stream.rs
│   │   watched roots ── inotify.rs  budget.rs  pin.rs  mounts.rs
│   └── test_support.rs  test sockets
└── windows/          the platform module on Windows: what needs Win32
    ├── mod.rs        module list, constants, Handle, wide()
    │   host lifecycle ─ service_manager.rs  install.rs  path_env.rs
    │                    startup.rs  running.rs
    │   IPC ──────────── client.rs  server.rs  security.rs
    │                    known_drives.rs
    │   watched roots ── watcher.rs  removal.rs
    └── test_support.rs  test pipes
```

## The platform module

Everything outside `windows/` and `linux/` builds and is tested on Windows and
Linux. It reaches walks, volumes and journals through
[`compass-windows`](../compass-windows.md), which has its own non-Windows
stubs, and what the service itself keeps per system through
`crate::platform`, which `lib.rs` sets to `windows` or, elsewhere, to `linux`:

| Item | `windows/` | `linux/` |
| --- | --- | --- |
| `request`, `request_with_timeout` | over the named pipe | over the Unix socket |
| `run_foreground` | `host::run_foreground` | the same |
| `run_service`, `manage_service` | the service and its installation | an error: there is no service yet |
| `Listener` (`open`, `serve`, `wake`) | the pipe's server | the socket's ([IPC](ipc.md)) |
| `CHANNEL`, `REBUILDER` | "pipe", and who may ask for a rebuild, for messages | "socket", likewise |
| `test_support` | test pipes, for the tests that run on both | test sockets |
| `protect_data_directory` | its ACL | an error |
| `Guard` | a watched root's device notification (`removal.rs`) | guards nothing: no drive announces its removal |
| `TreeWatcher` (`arm`, `close`) | `notify` (`watcher.rs`) | a watch on every folder ([inotify](inotify.md)) |
| `WatchLimits` | nothing to limit | the roots' exclusions, how many folders may be watched, the stop flag |
| `Pin` | a handle on a watched root and its final path (`removal.rs`) | the root's device and inode (`pin.rs`) |
| `final_path` | where a root really is, for journal creation | unknown |
| `mounts_below` | none: a mounted folder below a root is walked | what is mounted below a root, or an error ([mounts](#mounts-below-a-root-on-linux)) |
| `google_drives` | which drives are Google Drive's own, for a client (`known_drives.rs`) | none |

Outside Windows `compass-windows` finds no volume and no drive, so there every
root is a unit of its own, as a share is on Windows: walked and watched
([indexing](indexing.md)), by the same scanner.

`linux/` is compiled wherever Windows is not, so there is no third stub that
nobody builds. It is named after Linux because it relies on what only Linux
does (`SO_PEERCRED`, `shutdown` on a listening socket); other Unix systems do
not compile, and none is a target.

Only the foreground host runs there. What nothing uses there for now carries an
`allow(dead_code)` outside Windows, with its reason: the exit code and the
stopping step, which only the service control manager is told; the two
operations of `ListenerReports` that create pipe instances; `Report::Missed`,
since a lost event ends the watch there ([inotify](inotify.md)); and `root_cell`,
part of which only serves a drive that announces its removal.

A test that only Windows can run is `#[cfg(windows)]`. Its name or its module
(`journal`, `drives`, `volume`) says why, or a few words beside the attribute.
The other tests of these modules run on both systems. Where it matters how two
paths relate, they use `/` paths in one spelling, which mean the same under the
rule of either ([path identity](../compass-core.md#path-identity)); a path that
is only data may be a Windows one.

### Mounts below a root on Linux

Another file system mounted below a root is not entered unless it is listed as
a root itself: it may be a network share, a removable disk or a virtual one.
`mounts_below(root)` (`linux/mounts.rs`) reads the mount points strictly below a
root from `/proc/self/mountinfo` (its octal escapes decoded), compares them with
the root as the system resolves it, and returns them under the root as it is
spelled. `UnitScope::as_mounted` adds them to the unit's exclusions, so the
scan, the changes its watch reports and the paths read again all leave them out.

- **Not by device number:** a bind mount has its parent's, a btrfs subvolume has
  one of its own, and reading it touches the mount.
- **A table that cannot be read is an error, never "no mounts":** the scan of the
  unit fails (`scan.failed`), and a watched change has the unit scanned again.
- **The table is read for each scan and each batch of changes** (56 µs with 38
  mounts). Known limits: the mount point itself has no row, and a folder mounted
  over while Compass runs keeps its old rows until the next scan.

## Crate root and portable modules

- **`lib.rs`** exposes the whole public API: `Request`, `Reply`, `Status`,
  `Launch`, `ServiceCommand`, `parse_launch_args`, `parse_service_command`,
  `service_launch_arguments`, `SERVICE_LAUNCH_ARGUMENT`, `request`,
  `manage_service`, `run_foreground` and `run_service`. Each public function
  forwards to the platform module (above).
  - `request` sends one request to the local pipe or socket and decodes one
    reply; each read or write may stall up to 30 s and connecting may take up
    to 5 s, with no bound on the whole. `request_with_timeout` is
    one total budget instead: connecting, sending and reading
    the whole reply all happen within `timeout` of the call, or it fails with
    "the Compass service did not reply within N s". Nothing is read or
    written once the budget is spent, and a reply completed after it is
    rejected. A client that needs a deadline, such as the launcher, uses it
    ([IPC](ipc.md)).
  - `settle_search` and `settle_status` take out of a reply the drives this
    account can tell are outside what Compass indexes ([drives](drives.md)).
    `compass` calls them; the launcher's searches do not, since nothing in
    its window says that the index is incomplete.
  - `manage_service` returns the messages for the user, such as the next step
    after `install --no-start`. `run_foreground` runs the host as an ordinary
    process, for diagnostics, with no Service Control Manager.
  - Windows only: `startup` (the launcher's start-at-login entry, which the
    launcher writes and the installation removes), `installed_by_setup` and
    `setup_versions`/`SetupVersions` (whether an executable belongs to the
    setup program's installation, which only a newer setup may upgrade, and
    the versions its Installed apps entry records: [host lifecycle](host.md)).
    `SETUP_PRODUCT_NAME` is the setup's product name (`productName` in the
    launcher's `tauri.conf.json`), after which that entry is named.
  - `release` holds where releases are published: the repository, the update
    feed (`latest.json` of the newest release that is not a pre-release,
    which `release.yml` writes: the version, the setup's URL and its updater
    signature) and `release_page(version)`. The feed's URL is built into
    every installed copy, so it can never move. `COMPASS_UPDATE_FEED` reads
    another feed (`feed_url`), to test an upgrade against test builds; only
    where the feed is read changes, and the setup it names must still carry
    an updater signature made with the key built into the launcher, for a
    version newer than the running one.
- **`main.rs`** parses the arguments, then runs the service, runs in the
  foreground, or runs a management command and prints its messages.
- **`launch.rs`** owns both argument grammars:
  - `parse_launch_args` for `compass-service.exe`: `--service` or no arguments
    mean SCM mode (the installer registers `--service`, and a unit test ties
    the two together); `--foreground` runs the foreground host; `--install`,
    `--start`, `--stop` and `--uninstall` (with their options) manage the
    service. `--installer-prepare`, `--installer-setup` and
    `--installer-remove [--purge]` (`ServiceCommand::InstallerPrepare`,
    `InstallerSetup`, `InstallerRemove { purge }`) are the setup program's
    contract ([host lifecycle](host.md)), left out of the usage text and never accepted by
    `compass service`. A newer setup calls `--installer-prepare` on the
    installed, older binary (setups before 1.0.0 called `--stop`), so it and
    its exit codes must keep working.
  - `parse_service_command` turns `install [--no-start]`, `start`, `stop` or
    `uninstall [--purge]` into a `ServiceCommand`
    (`Install { start }`, `Start`, `Stop`, `Uninstall { purge }`). The CLI's
    `compass service ...` and the service binary's `--<action>` flags share
    it, and an option given to the wrong action is rejected.
- **`protocol.rs`** defines the messages and the framing both sides use:
  - `Request` is `Search(Box<SearchRequest>)`, `Status` or `Rebuild`.
  - `Reply` is `Search(Response)`, `Status(Status)`, `Ack` or `Error(String)`.
    `Status` carries the same `indexing` and `conditions` as a search reply
    (both `#[serde(default)]`, so a status from an older service still
    parses), and so does `last_rescan_reason`. `warnings` repeats the messages
    of `conditions` for clients that predate them.
    `last_full_scan_unix` is when the last full scan finished, whatever its
    coverage; `last_update_unix` is when the index last changed (a full scan,
    an early NTFS name publish, or a journal or watcher update); the
    root README's status table is the user-facing statement.
    `volumes` (`VolumeStatus`, issue #41) breaks the status down by unit
    ([index state](state.md)). It is in `Status` alone, not in a search
    reply, which a client reads at every keystroke. Every field of it has a
    default and the two enums read a value they do not know as `Unknown`, so
    either side may be the newer one; a client that finds `volumes` empty
    beside a non-zero `indexed_entries` is talking to a service that predates
    it. A status is one frame, which holds thousands of volumes.
  - Every frame is a 4-byte little-endian length followed by JSON, at most
    `MAX_MESSAGE` (4 MiB) per frame. Search replies are sent as one
    `SearchStart` frame (completeness, warnings, `indexing` and `conditions`), as many `SearchChunk`
    frames as needed (each entry serialized once, straight into the frame being
    filled, which is closed just under the limit), then `SearchEnd`; any
    other reply is one `Single` frame. `read_reply_frames` rejects
    out-of-order frames.
  - `Response.also` (the entries a request's `also` names that it admits) goes
    in `SearchChunk` frames of its own after the entry chunks, with `entries`
    empty (`{"SearchChunk":{"entries":[],"also":[...]}}`), filled and closed
    by the same logic (`write_search_chunks` takes the frame's prefix), and
    none at all when it is empty; the reader extends `response.also` with each
    chunk's. `SearchChunk.also` is `#[serde(default)]` and left out when
    empty, so an older client reads such a chunk as one with no entries, and a
    newer one reads an older chunk with no `also`: an older service ignores
    the request's `also`, and an older client never sees the reply's. The
    entry chunks themselves are unchanged. `State::query` fills it from
    `SearchIndex::find`, in the same read lock and over the same index as the
    ranked entries.
  - `Unreachable` (`NotRunning`: the pipe or socket does not exist, or nobody
    listens on the socket; `NotResponding`: no answer within the deadline;
    `Refused`: something that is not the Compass service holds the pipe or
    socket) tells clients why a request reached no service, without reading the
    error's text. `unreachable(&error)` finds the marker types `NoReply` and
    `Refused`, or an `io::Error` of kind `TimedOut`, `NotFound` or
    `ConnectionRefused` (which a pipe never gives), at any depth of the error's
    context chain.
  - `read_request` turns an oversized or malformed request into the error
    reply to send back, and returns `Err` only for a broken stream.
  - Nothing here is specific to the pipe or the socket, which both use it. Its
    tests run on both systems.
- **The log** is the `compass-log` crate (below); the service uses it as
  `log` and writes `<data dir>\logs\service.log`.
- **`exchange.rs`** and **`serving.rs`** are the halves of a request that the
  pipe and the socket share ([IPC](ipc.md)).
- **`test_support.rs`** (tests only) holds the fixtures shared on both systems
  (`TempDir`, `entry`, `directory_link`: a junction on Windows, a symbolic link
  elsewhere; `TestServer`, a listener of the platform's on an address of its
  own, whose `TestAddress` is in the platform's `test_support.rs`) and installs a counting allocator, the system
  allocator plus live and peak bytes and blocks, for two atomic updates per
  allocation, so the memory tests measure exactly what a structure holds.
- **`examples/typing_bench.rs`** replays 23 typing traces (typos and three
  wildcards included) keystroke by keystroke, each prefix one search as the
  launcher sends it (`rank`, `kind: any`, limit 50, and fuzzy as
  `input::fuzzy_by_default` decides), after one uncounted round, and reports
  percentiles by query length (wildcards in a row of their own) and overall,
  the slowest queries and the best results of each full query. Run it with
  `cargo run --release -p compass-service --example typing_bench -- [--db PATH] [--pipe] [--rounds N] [--limit N] [--dump FILE] [--also N]`:
  `--db PATH` loads a saved index in process and times `SearchIndex::find`
  alone (use a *copy* of the service's `index.db`: opening a store may write
  to it); `--pipe` times the whole round trip to the running service (the
  default pipe, or `COMPASS_PIPE_NAME`), one connection per search; `--dump`
  writes every result of every query, to compare two builds run back to back
  (the recency bonus moves with the clock); `--also N` (with `--db`) names N
  paths spread over the index in every request's `also`, as the launcher's
  remembered items. Results:
  [BENCHMARKS.md](../../BENCHMARKS.md).
- **`examples/walk_save.rs`** `NEW_DB ROOT...` walks the roots with `std::fs` and
  saves what it finds as entries of a new store (it refuses a file that exists,
  since saving entries replaces a store's contents), for a large `--db` on a
  machine without the installed service (a foreground host stores no
  entries).

**`compass-log`** (`crates/compass-log`, portable) is the log writer the
service and the launcher share. `init(dir, file_name, mirror_stderr)` opens
`<dir>\<file_name>` (the service passes `<data dir>\logs` and `service.log`,
which inherits the data directory's SYSTEM and Administrators ACL; the
launcher writes `compass-ui.log` in `%LOCALAPPDATA%\Compass\logs`) and rotates it to
`<file_name>.1` at about 1 MiB, keeping one old copy. Foreground hosts also
mirror to stderr. Before `init`, or if the file cannot be written, lines go to
stderr.

A line is `<local time> <LEVEL> <code> <message>`, without the code for a
bare message: the level is the severity's label (`INFO`, `WARN`, `ERROR`,
`FATAL`, padded to five characters) and a line about a condition carries its
code, so the log says what a client is told, for example
`WARN  scan.access_denied cannot read C:\x: Access is denied`. `info`,
`warn` and `error` write a bare message; `condition` logs a `Condition` at its
severity with its code; `fatal(code, message)` is for the process that cannot
go on. The state logs a condition once, when it appears or changes, and
`resolved: <key>` when it clears; a scan or a delta logs the transition of
the conditions it replaces, with evidence for what it calls resolved
([index state](state.md)). `Recurring` is for a failure that repeats in a
loop: `failed(message)` says whether the message is new or changed (the
caller then logs it) and `recovered()` whether one was outstanding, so a
lasting failure is logged once, when it starts or changes, and again only
after a success (the listener's operations, the launcher's window and
history failures).

## Subsystems

- [Host lifecycle](host.md): `host.rs`, `config.rs`, `service_manager.rs`, `install.rs`, `path_env.rs`, `startup.rs`, `running.rs`, the setup program.
- [IPC](ipc.md): `exchange.rs`, `serving.rs`; `client.rs`, `server.rs`, `security.rs` of `windows/`; `endpoint.rs`, `client.rs`, `server.rs`, `stream.rs` of `linux/`.
- [Index state](state.md): `state.rs`, `changes.rs`, `delta.rs`, `scope.rs`, `persistence.rs`.
- [Indexing](indexing.md): `units.rs`, `scanner.rs`, `seed.rs`, `journal_creation.rs`, `volume.rs`, `journal.rs`, `metadata.rs`.
- [Drives and watched roots](drives.md): `drives.rs`, `parked.rs`, `watch.rs`, `root_cell.rs`; `watcher.rs`, `removal.rs` of `windows/`.
- [Watching a tree on Linux](inotify.md): `inotify.rs`, `budget.rs`, `pin.rs` of `linux/`.

Back to the overview: [ARCHITECTURE.md](../../ARCHITECTURE.md)
