# Compass: guide for future development sessions

Compass is a Rust file finder for Windows: an indexing service (LocalSystem,
NTFS MFT and USN journal, named pipe), the `compass` CLI, and a Tauri
launcher in progress. Linux and local content search are future goals.
Performance and correct incremental updates are central requirements.

This guide holds the rules to keep and the lessons learned. For the rest:
`README.md` (usage), `docs/ARCHITECTURE.md` (module by module),
`DEVELOPMENT.md` (contributor workflow), `docs/BENCHMARKS.md` (measurements),
and, for planned work, the GitHub issues gathered in the project "Compass'
features" (the old untracked `plan.md` is gone; its open steps became
issues). Inspect the code before assuming a planned feature exists, and keep
these documents in sync when the design changes.

## Architecture

Cargo workspace, edition 2021:

| Crate | Responsibilities |
| --- | --- |
| `compass-core` | Records, query validation and matching, in-memory index, ranking, SQLite store. No Windows API. |
| `compass-windows` | Drive discovery, portable scan, metadata, NTFS enumeration and journal APIs, notifications (`cfg(windows)`). |
| `compass-service` | SCM and foreground host, indexing worker, recovery, configuration, pipe client and server, installation. Non-Windows stubs return "unsupported". |
| `compass-cli` | `compass`: Clap arguments, local validation, requests, path/JSON/NUL output, exit codes. |
| `compass-ui` | `compass-ui`: the Tauri launcher (window, search flow, actions, shell icons); its page is `ui/`. A pipe client like the CLI. |

`compass` and `compass-service` are built and installed together. Release:
thin LTO, one codegen unit, stripped.

**Service crate.** `lib.rs` is only the facade (`request`,
`request_with_timeout`, `manage_service`, `run_foreground`, `run_service`).
Portable: `launch`, `protocol` (IPC types and framing; tests run on Linux),
`log`, `unsupported`. The rest is in `windows/`, one file per
responsibility: host lifecycle (`host`, `config`, `install`, `path_env`),
IPC (`client`, `server`, `security`), index state (`state`, `delta`,
`scope`, `persistence`, portable but not yet moved out), indexing
(`scanner`, `seed`, `journal`, `volume`, `watch`, `metadata`). Tests live in
each module; fixtures in `test_support.rs` and `windows/test_support.rs`.

## Rules to keep: records, search, persistence

- `Entry`: Unicode path and name, optional size and times (Unix seconds),
  directory flag, attribute bits. Unknown metadata is not zero and fails
  metadata predicates. Non-Unicode names are skipped as *notices* (never
  incomplete); journal/MFT records keep a lossy name with `name_is_unicode`.
- `SearchRequest`/`Response` are shared by CLI and service; preserve the
  documented CLI behaviour and exit codes. Plain queries are case-insensitive
  filename substrings; fuzzy and ranking (`rank`, `#[serde(default)]`) are
  opt-in. CLI: `--type` takes extensions (`--ext` alias), `--kind` takes
  `file|dir|any` (renamed 2026-11-14; wire fields `extensions`/`kind`
  unchanged; old kind values given to `--type` are refused with a hint).
- **`SearchIndex` is a tree of path components** (32-byte `Node`s in a
  hashbrown table keyed by parent and folded name, 32-byte `Slot`s, a stem
  signature per slot, delta-compressed trigram postings with skip points).
  Paths are rebuilt only for returned records. Vectors grow by an eighth.
- **The index is also each volume's namespace** (file ID → node; hard links
  are a ring of nodes through `Node::next_name`). Read the comment on the
  "Files known by ID" `impl` block before changing it. Keep:
  - a directory named only as a parent is an `UNPLACED` node until its name
    arrives or `place_file` places it;
  - a node naming a file lives as long as the file is known, record or not;
  - `set_name` moves a directory with everything below it; records where no
    path leads (parent known only by ID, non-Unicode name) are dropped;
  - names are identified without regard to case; a case-only twin is
    reported by `take_displaced`.
- **Every case-insensitive match folds with `fold`**, the folding behind the
  trigram index (wildcards included). A matcher that folds differently makes
  the candidate filter drop real matches. Candidates are always verified.
- Path identity replaces `\` with `/` and folds case, regardless of search
  case sensitivity. This must change before case-sensitive file systems.
- **Ranking (`rank.rs`).** All weights are the constants at its top. Exact
  top `limit` in a bounded heap; the ancestor walk (`ancestor_names`) gives
  depth, Start Menu and noisy folders without a path string, and pruning is
  exact (a match not walked could not have entered). Match class dominates
  (1000 each, const-asserted): exact name or exact stem (one tier, user
  decision; for an application also a stem that *ends* with the query at a
  word start, `Google Chrome.lnk` for `chrome`, user decision 2026-11-15) >
  prefix > word start > one edit > substring > two edits. Then application
  bonus (+100, +160 under `Start Menu\Programs`), exact-name bonus (+40),
  recency (up to 60), penalties for depth, hidden/system and noisy ancestors
  (`NOISY`, including `Windows\ServiceProfiles`, `Windows\SysWOW64`,
  `System32\config\systemprofile`, `Windows\SoftwareDistribution`,
  `Users\Default`, a profile's `Microsoft\Windows\Recent` and `WinX`).
  **Folders get no exact-name or recency bonus** (their times follow their
  contents; issue #6: folders outranked the application). Ties: shorter name,
  shallower path, lower slot (user decision). `rank && fuzzy` uses
  `NameMatcher::Tolerant` (contains OR stem within the edit budget). **A
  ranked query is fuzzy only from 3 characters** (`RANKED_FUZZY_MIN_CHARS`,
  user decision). Edit distances are skipped once no typo can enter
  (`typos_can_enter`). The differential test compares ranked results with a
  full score-and-sort; keep it passing.
- **Store**: bundled SQLite, schema 3 (`user_version`), WAL,
  `synchronous = NORMAL`. `entries` keyed by `path_identity_key` (subtree
  deletes are key-range scans); `volumes` (journal positions), `names` (each
  volume's file IDs), `meta`. A full scan saves with `Store::save_index`,
  which writes only what differs (full rewrite above 100,000 stale rows).
  Each journal batch commits entries, names and position together. The store
  is a cache: old schemas are rebuilt, not migrated; a corrupt or newer file
  is set aside as `index.db.bad`. Raise `RESUME_FORMAT` (`scanner.rs`) when a
  change makes a saved index unfit to resume from.

## Rules to keep: indexing

- Start: the pipe and `Running` come first, with an empty, incomplete state;
  the worker loads the store, then **resumes** (saved state resumable, same
  roots, exclusions and backend, journal continues from the saved position:
  saved names are added to the loaded index and the journal is replayed;
  about 1.4 s for 510k entries) or does a full scan.
- Full scan (installed service): NTFS enumeration publishes names first; the
  batched directory walk (`FileIdBothDirectoryInfo`) builds the final index
  with file IDs; `adopt_names` keeps names the walk did not reach; files with
  several names are read once by ID. Old journals are dropped before a scan.
  Never use USN timestamps as file times.
- Journal replay: one journal per volume, ordered `Delta`s (a removal discards
  earlier upserts beneath it), store then index. Each `VolumeTree` call takes
  the index lock briefly, so searches continue. A moved directory's records
  are dropped (`Delta::moved`, `clear_records_under`) and it is rescanned at
  its destination; where it moved *from* comes from the rename's old-name
  record, never from its ID. `\$Extend\$Deleted` is never indexed. Only
  journal read failures force a rescan. Up to 64 buffers per poll.
- Hard links: every name is kept; an unknown name without a rename record is
  an additional name, not a move; `RENAME_OLD_NAME` is remembered for
  `RENAME_NEW_NAME`; `HARD_LINK_CHANGE` checks every in-scope name;
  `FILE_DELETE` removes all names. Directories keep single-name moves.
- Notifications cover only roots without a journal (all roots in foreground
  mode). A periodic full scan (every 15 min) runs only *if due*
  (`State::needs_reconciliation`); a healthy service scans once.
- **Nothing rescans a healthy index, so replay must be right.** After any
  change to replay or persistence, compare a resumed index with a rebuilt one
  on a real volume: list all paths, large files and recent files from each
  and compare the listings.
- Completeness = last full scan complete, no scan running, no unresolved
  conditions. Per-path issues clear when the path is indexed or removed;
  category issues (`watch:`, `journal:`, `persist`, `cache`, `replay`) when
  their cause succeeds. Vanished files are silent removals. A failed store
  write is retried within a minute. `Status` has `last_full_scan_unix` and
  `last_update_unix`.
- Locks: `State` then the index (`IndexCell`), never the other way round.
  Shutdown uses a stop flag; scans, enumeration and draining are
  cancellable; failures exit with a service-specific code for SCM recovery.
  Log: `logs\service.log` (about 1 MiB, one rotated copy).

## Rules to keep: host, IPC, permissions

- Installed service `CompassIndexService` (LocalSystem, auto start, failure
  recovery); binaries in Program Files, data in `%ProgramData%\Compass`. Do
  not install it just to run ordinary tests. Commands: `compass service
  install [--no-start] | start | stop | uninstall [--purge]` (shared with
  `compass-service --<action>`). Install adds `%ProgramFiles%\Compass` to the
  machine `PATH` (services see it only after a reboot). `--purge` removes both
  directories and the `PATH` entry without following junctions; a purging
  installed CLI parks itself in `%TEMP%` for deletion at restart.
- `config.json` gives roots and exclusions (default: fixed drives with
  letters). Foreground overrides: `COMPASS_ROOTS`, `COMPASS_DATA_DIR`,
  `COMPASS_EXCLUSIONS`, `COMPASS_PIPE_NAME` (the client must use the same).
- Pipe `\\.\pipe\Compass.Index.v1`, local only, 4-byte little-endian length
  + JSON; search replies are start/chunk/end frames, 4 MiB per frame.
- **Every local account may search all indexed names and metadata**,
  restricted paths included (user decision, also for the launcher). File
  reads stay with the OS. Rebuild and installation need administrator
  rights. **Never add content-read or command-execution operations to the
  pipe.** Content search must not expose privileged text to every user.
- Keep the explicit pipe ACLs and first-instance protection; clients never
  get instance-creation rights. Do not call `SetNamedPipeHandleState` (it
  caused `Access is denied` on every query).
- The listener creates the next instance **before** handing over or dropping
  the current one (otherwise the name briefly vanished: "cannot find the
  file specified"). Only a failure on the first instance stops it; others
  back off and retry.
- Clients connect at identification level and refuse a pipe not owned by
  SYSTEM or Administrators (the current user too with `COMPASS_PIPE_NAME`).
  They wait up to 5 s for a busy pipe. **Every request has a deadline**
  (`TimedPipe`, overlapped I/O, `CancelIoEx` then wait): `request` lets each
  operation stall 30 s; `request_with_timeout` (the launcher, about 2 s) is
  one total deadline, connection wait included. Past it nothing more is read
  or written, even data already buffered, and a reply completed after it is
  rejected: the budget is a promise to the caller.

## Rules to keep: launcher (`compass-ui`, `ui/`)

- Tauri dependencies are `cfg(windows)` and `build.rs` runs `tauri_build`
  only for Windows targets: the workspace must build on Linux without
  WebKitGTK. `build.rs` also watches `icons/` (tauri-build does not).
- One resident window, created hidden, never destroyed (Alt+F4 only hides;
  tray Quit exits). Hides on Esc (after clearing a non-empty query), focus
  loss and actions. Single instance. Hotkey: setting, then `Win+Alt+Space`,
  then `Ctrl+Alt+Space`, with a notification on fallback.
- **`resizable: true` on purpose**: a non-resizable undecorated window keeps
  an 8 px frame where the Acrylic shows untinted. `set_fixed_size` sets equal
  min and max sizes instead, and `forbid_resizing` makes no edge a resize
  handle: it destroys the drag strip Tauri adds to resizable undecorated
  windows (`TAURI_DRAG_RESIZE_WINDOW`) and subclasses the window so sizing
  hit tests answer `HTBORDER` (dragging an edge used to shrink the window).
  `remove_border` clears the DWM border *and* caption colours (the accent
  showed on the edges and a 1 px top line).
- Placement (`window_position`) keeps the window plus an 8 px margin inside
  the work area of the monitor under the cursor (22 % down, raised if needed).
- Settings: `%APPDATA%\Compass\ui-settings.json`, written by the launcher,
  never the service; invalid fields fall back and are reported; `limit` is at
  most 200 (plain DOM list). "Open settings file" recreates a deleted file
  from the settings in effect. Report problems with `notify` (a
  notification): a release build has no console, so stderr is invisible.
  Autostart is synced only for a copy under `%ProgramFiles%` or
  `%LOCALAPPDATA%\Programs`.
- Capability `core:default` only, a CSP, and no new pipe operation.
- **Sizes** live in `layout.rs` and, for the page, in `ui/src/theme.css` and
  `App.tsx`: bar 56, rows 40, list padding 8, footer 40, so 432 px expanded
  with 8 rows. The window is placed from the *fitted expanded* height
  (`fitted_rows`) and sized for its state, so the bar never moves and the
  expanded window fits the work area.
- **Search flow** (`search.rs`): one worker thread, one request in flight
  and only the newest waiting (an overtaken one is never answered). Every
  request is validated locally and sent with `request_with_timeout` (2 s).
  The answer is the event `compass://results` with the page's `seq` and a
  status (`ok`, `empty`, `invalid`, `not_running`, `not_responding`,
  `failed`). Requests are `rank`, `kind: any`, the settings' `limit`; fuzzy
  from the settings, off for a wildcard query (the core refuses it).
- **The page's behaviour is `ui/src/search.ts`**, a pure function from
  (state, event) to (state, effects); `store.ts` runs the effects and the
  retry timer. Keep it free of React, Tauri and DOM imports:
  `ui/scripts/check-search.ts` runs it under Node. Rules it holds: a reply with a stale `seq` is ignored; rows carry the query
  revision they answer and stay while a newer query is pending; a new
  revision selects the first row, a refresh keeps the selected entry by
  path; Enter acts only on current rows, else it is deferred, bound to the
  revision and the window session, and dropped by a query change, Esc, hide,
  a selection move or a failed request; the query is rerun on show, and
  retried once a second while the reply is `indexing` (`Response.indexing`:
  scan, cache load or replay; also `apps_alone`) or the service is
  unreachable; under a lasting warning (incomplete, not indexing) each
  unchanged refresh doubles the wait up to 30 s, and any change, query change
  or show starts over (#5).
- **WebView2 memory** (#4): hiding sets the memory target to low and showing
  back to normal (the page keeps running: never suspend it at the cost of the
  instant show); WebView2 runs with `--disable-gpu` (`browser_arguments`, which
  also keeps wry's default arguments). Measure any change with `memory.ps1`,
  shown and hidden, back to back with the build before it.
- **Hover selects only on a real pointer move**: against a known earlier
  position, forgotten when the pointer leaves and when the window is shown
  (`ResultRow.tsx`). A window that opens or grows under a still pointer also
  raises a mouse move, which once selected the row beneath it.
- A row shows applications and shortcuts without `.exe`, `.lnk`, `.url`,
  `.appref-ms` (`displayName`, `HIDDEN_EXTENSIONS` in `fileTypes.ts`); paths,
  matching and actions keep the real name.
- **Application catalog** (`catalog/`, #16, which holds its plan): the
  Start menu's apps from
  `shell:AppsFolder`, built on its own thread at startup and when stale on
  show, never per keystroke. Identity is an AUMID or a target plus
  arguments, **never a name**. A raw file is an app's duplicate only on
  evidence:
  - a shortcut (Start Menus, Quick Launch/taskbar, desktops) with the same
    target and arguments, or recording the app's AUMID;
  - the program of an app started without arguments;
  - a package's executable;
  - an alias whose reparse data names the AUMID;
  - for Squirrel, `Update.exe --processStart X.exe` is the stub `X.exe`, and
    `app-*\X.exe` is its program.

  Read each shortcut with a fresh `IShellLinkW`: a reused one leaked the
  previous AUMID. The index, the service and the CLI do
  not know about it. `search::merge` scores apps and rows with
  `compass_core::Scorer` (one scale: an app scores as its Start Menu
  shortcut, by its name, a key, or failing those a single word of its name
  for typos, and at least as its duplicates among the rows), drops a row only
  when it verifiably is an app shown, and leaves file searches (a wildcard,
  a name with an extension) alone. An app row is `app: true` with the path
  `shell:AppsFolder\<launch name>`; `actions::is_app` routes it, and the icon
  comes from that shell item. `catalog/watch.rs` rebuilds the catalog when
  apps come or go; without the service, the apps that match still answer
  (`apps_alone`, an incomplete `ok` with a warning). "Show alternatives" was
  dropped (user decision, 2026-11-15).
- **Actions** (`actions.rs`) run on blocking threads, report a vanished
  path before asking the shell, and return sentences for the window's error
  row; a success hides the window. **Shell icons** (`shell_icon.rs`) must
  never delay or break the rows: `handle` never blocks or touches the disk,
  the extraction is on an STA worker with `SIIGBF_ICONONLY`, under a
  supervisor with a time limit, bounded queue and caches, and a cap on
  abandoned workers. The policy is generic over the extractor so the tests
  need no shell. Tests of either module must not open programs, Explorer
  windows or the clipboard (the clipboard test is `#[ignore]`).
- Theme icons and their lookup (`ui/src/icons/manifest.json`,
  `ui/public/material-icons/`) are generated by `npm run gen-icons`, which
  `dev`, `build` and `typecheck` run first; they are not in git.
- **Testing the real window**: `ui/scripts/window/start.ps1` starts a
  fixture host on its own pipe and the release launcher with
  `COMPASS_UI_STAY_OPEN` (stay open without focus) and WebView2's DevTools
  port; `check-window.mjs`, `check-service.mjs`, `check-actions.mjs` (opens
  and closes a program and an Explorer window), `bench.mjs` and `memory.ps1`
  then drive the page through `window.__compass` (`measure.ts`), with no
  injected keystrokes. `stop.ps1` ends both. The window does take the focus
  when it shows.
- Icons: app icon from `icons-source.svg` via `npx tauri icon` (then delete
  the mobile and macOS outputs). Tray icon from `icons-tray-source.svg` via
  `npm run tray-icon` in `ui/` (16x supersampled and box-averaged; a direct
  small render was lopsided). Search-bar icon: `ui/src/assets/compass.svg`.
- Run from the repository root: `ui\node_modules\.bin\tauri dev` or
  `... tauri build --no-bundle` (after `npm ci` in `ui/`). From `ui/` the CLI
  does not find the crate. A plain `cargo build -p compass-ui` loads
  `http://localhost:1420`, so Vite must be running.

## Open issues

- `\$Extend` files reach the index only through the journal, so a resumed
  index can hold one a rebuild lacks; applying `awaits_deletion` to all of
  `\$Extend` would fix it, and needs a resume-against-rebuild check across a
  reboot.
- A hard link whose other names are all outside the roots is not recognized.
  Files held open while growing show their size at the last close.
- Volumes are identified by drive letter, root file ID and journal ID (not a
  volume GUID). Untested: journal truncation, a long journal-less volume,
  several volumes, ID reuse, disconnected drives, more than about 510k
  entries.
- Readiness does not yet distinguish name coverage, metadata, update lag and
  inaccessible scopes. Non-admin `compass service ...` shows a raw error 5.
- Memory: about 180 bytes per entry; 109 MiB idle and a 203 MiB first-scan
  peak for 510k entries. Ideas: smaller postings, less whole-index work under
  write locks.
- Launcher: the first character typed right after the first hotkey press was
  lost once (not diagnosed). Not yet checked in the real window: the
  taken-hotkey notification (#32); also, untracked, copy path, "Open with",
  the tray menu, several monitors and other scalings, the light theme and
  Windows 10.
- Launcher, deferred on 2026-11-15: 1-2 character and wildcard queries miss
  the 100 ms keystroke-to-paint target on a 1.17M-entry index (#3, the
  search itself, with the options considered); the resident WebView2 tree
  holds about 110 MB of private bytes while hidden (55 MB working set; #4,
  browser, network and storage processes are about 50 MB of it); the
  catalog (#16) does not see a shortcut
  edited in place until the window is shown 10 minutes later, nor apps from
  App Paths or `PATH`. Inline flags, chips and completion (#22) are not
  started; nor are logging and errors (#20) and errors in the window (#21).
- Linux: move `state`, `delta`, `scope`, `persistence` out of `windows/`;
  define lossless native names and per-platform path identity; inotify with
  overflow recovery; Unix socket transport. Do not copy the machine-wide
  Windows defaults.
- Content search: an independent, versioned extraction and embedding
  pipeline keyed by file identity, optional and separate from filename
  ranking, with access checked against the caller.

## Working on a GitHub issue

- Work on a branch named `fix/<issue number>` (`fix/6`), created from an
  up-to-date `main`, and merge it through a pull request; never commit the
  fix to `main` directly.
- Link every commit to the issue: put `#<n>` in the subject or a
  `Refs #<n>` line in the body.
- The pull request says `Fixes #<n>` only when it resolves the whole issue,
  so that merging closes it. Otherwise it says `Refs #<n>` and lists what is
  left.

## Build and validation

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --workspace --release
powershell -ExecutionPolicy Bypass -File scripts/smoke-test.ps1 -BuildDir target/release
```

The page, from `ui/` (after `npm ci`): `npx tsc --noEmit`,
`node scripts/check-search.ts`, `npm run check-icons`, `npm run build`.

`--offline` works when dependencies are cached; a failed download is not a
code failure. Keep `Cargo.lock`. The smoke test runs an isolated foreground
host (fixtures under `.tools/smoke-*`) and needs local pipe access. Manual:
`cargo test -p compass-core --release benchmark_one_million_entries --
--ignored --nocapture`; elevated `live_*` tests in `compass-windows` and
`compass-service`. A documentation-only change needs no rebuild.

## Environment lessons

- Toolchain: local GNU Rust in `.tools/cargo` and `.tools/rustup`, 64-bit
  MinGW in `.tools/mingw64` (put it first; `C:\MinGW` is 32-bit and breaks
  linking). If dot-sourcing `scripts/dev-env.ps1` is blocked:

  ```powershell
  $env:CARGO_HOME = "$PWD\.tools\cargo"
  $env:RUSTUP_HOME = "$PWD\.tools\rustup"
  $env:PATH = "$PWD\.tools\cargo\bin;$PWD\.tools\mingw64\bin;$env:PATH"
  ```

- OS error **4551** ("An Application Control policy has blocked this file")
  is an execution policy, not a compiler error; report the blocked artifact,
  never disable security settings. Error **5** may need real UAC elevation.
  Error **1** from an `FSCTL_*` means a wrong control code
  (`fsctl_codes_match_the_windows_sdk` pins them).
- Date filters use local midnight; tests must not assume a time zone.
- The test VM: ask the user whether it is available and for its address
  (it changes); never store credentials in the repository. Remote shell is
  `cmd` (8191-character limit, mangled quotes): upload a `.ps1` with `scp` and
  run it with `powershell -NoProfile -ExecutionPolicy Bypass -File`. Copy the
  sources to a scratch folder rather than dirtying the VM's checkout. In
  PowerShell 5.1, redirect cargo through `cmd /c "... > log 2>&1"`; `Diff` is
  an alias. Compare timings back to back (file cache).
- Files were damaged by re-encoding: use `\u{...}` escapes in Rust literals
  and check edits for `Ã`, `Â`, `â€`. PowerShell 5.1's `Set-Content -Encoding
  utf8` writes a BOM, which breaks `tauri.conf.json`. A shell heredoc ate
  the backslashes of a TypeScript file (`'\\'` became `'\'`): write source
  files with the editor tools, not heredocs.
- Git Bash rewrites a `\\.\pipe\...` value on its way into a program's
  environment ("cannot find the path specified"): set `COMPASS_PIPE_NAME`
  from PowerShell, or from Node's `spawn` environment.
- A running `compass-ui.exe` cannot be relinked: run a copy when testing
  (`start.ps1` does), and a second launch only shows the first instance.
- GNU builds of `compass-ui.exe` need `WebView2Loader.dll` beside them; the
  linker's "multiple non-default manifests" is only a warning: Tauri's
  manifest (Common Controls v6) and MinGW's `default-manifest.o` (long
  paths, asInvoker, linked by GCC's specs) are both language 0x0409; the
  exe keeps Tauri's as manifest 1, which is the one that matters. Explorer caches
  icons: extract them (`[System.Drawing.Icon]::ExtractAssociatedIcon`) to
  check, `ie4uinit.exe -show` to refresh.
- **Never inject keystrokes** (`keybd_event`, `SendInput`) on the developer's
  desktop: Alt+Space reached the terminal and Esc could interrupt the
  session. Test hotkeys by hand or on the VM.
- Sandbox, UAC, firewall, script policy and Application Control fail
  differently; read the error. Do not work around a refused approval with
  another tool. WSL Ubuntu can run the core tests
  (`CARGO_TARGET_DIR=target/linux`, its own toolchain).
