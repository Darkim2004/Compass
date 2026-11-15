# Developing Compass

This guide is for people working on Compass itself: setting up a machine,
the everyday build and test loop, running the indexer locally, testing the
installed service safely, and the checklists for common kinds of change.

Related documents:

| Document | Read it for |
| --- | --- |
| [README.md](README.md) | What Compass does and how to use it (the user-facing contract). |
| [ARCHITECTURE.md](docs/ARCHITECTURE.md) | How it works, crate by crate and module by module. |
| [BENCHMARKS.md](docs/BENCHMARKS.md) | The search benchmark, and measurements of scans, searches, restarts and memory on a real drive. |
| [AGENTS.md](AGENTS.md) | Rules to keep, open issues and environment lessons. Written for AI coding agents, but useful to anyone. |

## 1. Setting up a machine

Compass is developed on Windows 10/11 x64. You need:

- **Rust stable with the MSVC toolchain** (`rustup default stable-x86_64-pc-windows-msvc`),
  with the `rustfmt` and `clippy` components.
- **Visual Studio C++ Build Tools.** The SQLite library is compiled from its
  bundled C sources, so a working C compiler is required, not just Rust.
- **Git**.

Optional:

- **A workspace-local GNU toolchain.** If Rust is not installed system-wide,
  a toolchain can live in the ignored `.tools\` folder (`.tools\cargo`,
  `.tools\rustup`, and a 64-bit MinGW in `.tools\mingw64`). Select it for the
  current PowerShell session with `. .\scripts\dev-env.ps1`. The 64-bit MinGW
  must come first on `PATH`; a 32-bit `C:\MinGW` earlier on `PATH` causes
  `64-bit mode not compiled in` / `Invalid bfd target` link errors.
- **WSL Ubuntu with Rust and GCC**, to check that the portable crates still
  build and pass their tests on Linux (§7).
- **A disposable Windows VM or Windows Sandbox**, to test the installed
  service (§6).

## 2. Repository layout

```
Cargo.toml              workspace (edition 2021, release: thin LTO, 1 codegen unit, stripped)
crates/
  compass-core/         records, query parsing and matching, SearchIndex, SQLite Store (portable)
  compass-windows/      directory walker, drive discovery, raw NTFS APIs (Windows code behind cfg)
  compass-service/      service host, indexing worker, IPC, installation; compass-service.exe
  compass-cli/          the compass.exe command
  compass-ui/           the launcher (Tauri, Windows only): window shell, search, actions, icons; compass-ui.exe
ui/                     the launcher's page (Vite, React, TypeScript, Tailwind)
  scripts/              page checks (check-search.ts, check-icons.ts), the icon generator, and
                        window/ (start, check and measure scripts for the real window, §4)
scripts/
  dev-env.ps1           select the optional workspace-local toolchain
  smoke-test.ps1        end-to-end test of a foreground host through the real CLI
.github/workflows/ci.yml
```

`compass.exe` and `compass-service.exe` are always built, shipped and
installed together; mixing versions is not supported.
[ARCHITECTURE.md §5](docs/ARCHITECTURE.md#5-compass-service-the-host) maps every
module of the service crate.

## 3. The everyday loop

From the workspace root:

```powershell
cargo fmt --all                                     # format
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

While iterating, narrow it down: `cargo test -p compass-core`, or a filter such
as `cargo test -p compass-service journal`. Add `--offline` when dependencies
are already downloaded and the network is unavailable; a failed download is an
environment problem, not a code failure.

Before pushing, run what CI runs on Windows:

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --workspace --release
powershell -ExecutionPolicy Bypass -File scripts/smoke-test.ps1 -BuildDir target/release
```

CI also runs `cargo test -p compass-core` on Ubuntu. Keep `Cargo.lock`
committed. To keep pull requests quick, their CI smoke-tests debug binaries
and skips the release build, which runs after each merge to `main`: run the
release build and its smoke test yourself when a change could behave
differently there. Dependencies are cached by `Swatinem/rust-cache`, saved
only from `main`.

Work on a GitHub issue goes on a branch named `fix/<issue number>` (for
example `fix/6`) and reaches `main` through a pull request. Every commit
names the issue (`#6` in the subject, or a `Refs #6` line in the body). The
pull request says `Fixes #6` when it resolves the whole issue, which closes
it on merge, and `Refs #6` plus what remains otherwise.

## 4. Running the indexer locally

You never need to install the service for ordinary development. Foreground
mode runs the same host in your terminal, as your user, with no SCM and no
privileges:

```powershell
cargo build --workspace
$env:COMPASS_ROOTS     = 'C:\TestFiles'                  # ';'-separated; default: current directory
$env:COMPASS_DATA_DIR  = "$PWD\.compass-dev"             # default: .\.compass-dev
$env:COMPASS_PIPE_NAME = '\\.\pipe\Compass.Development'  # keeps clear of an installed service
.\target\debug\compass-service.exe --foreground          # Ctrl+C stops it
```

In a second terminal, set the **same** `COMPASS_PIPE_NAME` and use the CLI:

```powershell
$env:COMPASS_PIPE_NAME = '\\.\pipe\Compass.Development'
.\target\debug\compass.exe status
.\target\debug\compass.exe report --kind any
```

`COMPASS_EXCLUSIONS` (also `;`-separated) adds excluded subtrees. Logs go to
`<data dir>\logs\service.log` and are mirrored to the terminal. The data
directory is always excluded from indexing.

Foreground mode uses a directory walk plus filesystem notifications, **not**
the NTFS MFT and USN journal path the installed service uses. A working
foreground host therefore says nothing about the NTFS backend; see §6. It
also never resumes from the saved index: it loads the cached index and then
runs a full scan on every start, and repeats it every 15 minutes because its
roots are followed only by notifications.

### Running the launcher

The launcher (`compass-ui`, with its page in `ui/`) is a Tauri 2 application:
the hotkey window, which searches through the service pipe as an ordinary
client (the same `request_with_timeout` the CLI's client offers, with a 2 s
total deadline) and can open, reveal or copy a result. It needs a host to talk
to: the installed service, or a foreground host started as in the section
above (set the same `COMPASS_PIPE_NAME` for the launcher).

Prerequisites, besides the Rust toolchain: Node.js (LTS) with npm, and the
WebView2 runtime (part of Windows 11). There is no global Tauri CLI to install:
it is a devDependency of `ui/`. Install the frontend once:

```powershell
cd ui
npm ci
cd ..
```

Run the Tauri CLI **from the repository root**, not from `ui/` (from there it
does not find `crates/compass-ui`):

```powershell
ui\node_modules\.bin\tauri dev                 # dev build; starts Vite itself
ui\node_modules\.bin\tauri build --no-bundle   # release exe with ui/dist embedded
```

The release build is `target\release\compass-ui.exe`. A plain
`cargo build -p compass-ui` gives a dev build that loads
`http://localhost:1420`, so Vite (`npm run dev` in `ui/`, port 1420, strict)
must already be running. `npm run build` in `ui/` only type-checks and builds
the page. `npm run dev`, `build` and `typecheck` first run `npm run gen-icons`
(`scripts/gen-icons.ts`), which writes the icon lookup
(`ui/src/icons/manifest.json`) and copies the icon SVGs it can return from the
`material-icon-theme` package into `ui/public/material-icons/`. Both outputs are
ignored by git, so a fresh checkout needs `npm ci` and one of those commands
(or `npm run gen-icons`) before the page type-checks.

Notes:

- With the GNU toolchain the executable needs `WebView2Loader.dll` beside it.
  Cargo puts it in `target\<profile>\`; copying the exe elsewhere without it
  fails to start. The linker also prints `.rsrc merge failure: multiple
  non-default manifests`, which is only a warning (the exe keeps Tauri's
  manifest; MinGW's default one is dropped).
- Settings are in `%APPDATA%\Compass\ui-settings.json` (see the
  [README](README.md#launcher-preview)); the tray menu's "Open settings file"
  opens it, recreating it from the settings in effect if it was deleted. Changes apply at the next start. A copy run from `target` never
  registers itself for autostart.
- Write `tauri.conf.json` without a BOM. PowerShell 5.1's
  `Set-Content -Encoding utf8` adds one and `tauri-build` then fails.
- The Tauri dependencies are `cfg(windows)`, so on Linux the crate is meant to
  build without WebKitGTK, with a binary that only says it needs Windows. This
  has not been run on Linux yet.
- `cargo test --workspace` and Clippy compile Tauri too; the first build takes
  about 2 minutes.
- Do not inject keystrokes (`keybd_event`, `SendInput`, `SendKeys`) to test
  the hotkey on your own desktop. If the launcher is not in the foreground,
  Alt+Space goes to whatever is (it un-maximised a terminal) and Esc can
  interrupt the program you are working in. Press the keys yourself, or test on
  the VM.

#### Checking the page

From `ui/` (the scripts run TypeScript directly, so they need a Node.js that
does; the checks import nothing from Tauri):

```powershell
npx tsc --noEmit                  # types (npm run typecheck also regenerates the icons)
node scripts/check-search.ts      # the search state machine (src/search.ts), 20 scenarios
npm run check-icons               # the icon lookup and the type labels; runs after gen-icons
```

`check-search.ts` drives the pure `step(state, event)` function of
`src/search.ts` and the row path helpers: stale replies, the deferred Enter,
the selection rules, the retry. `check-icons.ts` needs the generated files
(`npm run gen-icons`). The Rust side has its own unit tests in `compass-ui`
(`cargo test -p compass-ui`); one, the clipboard round trip, is ignored
because it would overwrite the clipboard.

#### Checking the real window, without keystrokes

`ui/scripts/window/` drives the release launcher's page through WebView2's
DevTools port, so nothing is typed at the desktop. The launcher is started
with `COMPASS_UI_STAY_OPEN` set (any value), which keeps the window open when it
loses focus, and with `COMPASS_UI_DEVTOOLS_PORT=9333`, which makes the
launcher pass `--remote-debugging-port=9333` to WebView2 (the WebView2
runtime no longer applies `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` on top of
the arguments wry passes, issue #9). The scripts send keys and text to the page
through DevTools (`Input.dispatchKeyEvent`, never to the operating system),
set the query through the page's own change handler and read its state through
`window.__compass` (`ui/src/measure.ts`); the window is shown by starting a
second copy of the launcher, which the single-instance rule turns into a show.
From the repository root:

```powershell
ui\node_modules\.bin\tauri build --no-bundle
cargo build --release -p compass-service -p compass-cli
powershell -ExecutionPolicy Bypass -File ui\scripts\window\start.ps1
node ui\scripts\window\check-window.mjs
node ui\scripts\window\check-service.mjs
node ui\scripts\window\check-actions.mjs
powershell -ExecutionPolicy Bypass -File ui\scripts\window\stop.ps1
```

- `start.ps1` builds a small fixture tree under `.tools\ui-test` (a hidden
  file, an application with a Start Menu shortcut, some 60 notes, a
  `node_modules` folder), starts a foreground host on it with its own pipe
  (`\\.\pipe\Compass.UiTest`) and data directory, and starts a copy of the
  release launcher on that pipe. `-Pipe <name>` uses a host that is already
  running instead (a real index, for `bench.mjs`); `-Port` changes the DevTools
  port (9333 by default; the scripts read `COMPASS_UI_DEVTOOLS_PORT`).
  `stop.ps1` ends both (`start.ps1` runs it first, so a rerun starts clean).
- `check-window.mjs` checks sizes, focus, the ranked rows, keys, mouse,
  the states of the results area, failed actions, Esc and reopening.
- `check-service.mjs` stops and restarts the fixture host, and runs a fake
  server that accepts and never replies, to check the "not running" and "not
  responding" rows and the recovery by the retry.
- `check-actions.mjs` runs the real actions on a fixture file. **It opens the
  file's program and an Explorer window on your desktop and closes them
  again**, and uses the clipboard only if it holds plain text (which it puts
  back). Do not run it while the desktop matters.
- `bench.mjs` replays typing traces for keystroke-to-paint times, and
  `memory.ps1 [-Label name]` sums the memory of the launcher and the WebView2
  processes below it; see
  [BENCHMARKS.md](docs/BENCHMARKS.md#launcher-window-keystroke-to-paint-and-memory-2026-11-15).
  Start the launcher against a host with a real index (`start.ps1 -Pipe`) for
  numbers worth keeping.

The window cannot be driven this way over an SSH session, so these scripts run
on the development machine, not the VM. The real hotkey, real typing, the light
theme, other monitors and scaling are checked by hand.

## 5. Tests

### Where tests live

Unit tests sit next to the code, in each module's `#[cfg(test)] mod tests`.
Shared fixtures:

- `compass-service/src/test_support.rs`: `entry(path)` builds a test `Entry`.
- `compass-service/src/windows/test_support.rs`: `TempDir` (a unique
  temporary directory removed on drop), unique test pipe names, and a test
  pipe server.

Tests create everything they touch under the temporary directory and clean it
up. Several use real filesystem features: junctions (via `mklink /J`, which
does not need elevation), renames and deletes. Tests must not depend on the
machine's time zone, locale, or existing files. Date filters mean *local*
midnight; build expected timestamps with the same local-time helpers instead
of hard-coding UTC values.

### Ignored (manual) tests

| Command | Needs | Checks |
| --- | --- | --- |
| `cargo test -p compass-core --release benchmark_one_million_entries -- --ignored --nocapture` | Release mode, a few hundred MiB of RAM | Search latency and index size on one million generated records; see [BENCHMARKS.md](docs/BENCHMARKS.md). |
| `cargo test -p compass-windows live_ntfs -- --ignored --nocapture` | An **elevated** terminal, NTFS `%TEMP%` | Real MFT enumeration and USN journal replay of a create, rename and delete. It only reads the volume and journal, and removes its own files. |
| `cargo test -p compass-service live_hard_links -- --ignored --nocapture` | An **elevated** terminal, NTFS `%TEMP%` | Nine hard-link steps replayed from the real journal, each checked against the disk. |
| `cargo test -p compass-service live_resume -- --ignored --nocapture` | An **elevated** terminal; enumerates the whole volume of `%TEMP%` (NTFS) | The restart path against the real journal (`live_resume_replays_what_changed_while_nothing_was_running`): a scan is saved, files change while nothing runs, and a second run resumes from the store and replays the journal. The index must then equal the disk, and a third run must start from the end of the replay. |
| `cargo test -p compass-service --release live_memory_breakdown -- --ignored --nocapture --test-threads=1` | An **elevated** terminal; reads a whole volume (`COMPASS_MEASURE_VOLUME`, default `C:\`) | Exact live heap after each step of the NTFS full-scan pipeline (the early index of enumerated names, the index the metadata walk builds, the names adopted from the early one, the open store), and where the index memory goes, file-ID tables included. |
| `cargo test -p compass-service --release scan_pipeline_memory_peak -- --ignored --nocapture --test-threads=1` | No elevation; walks a tree twice (`COMPASS_MEASURE_ROOT`, default `C:\Windows`) | Peak heap of a full scan after enumeration, and the final index breakdown, on real paths. |

The memory tests use a counting global allocator that exists only in the
service crate's test build. Run them alone (`--test-threads=1`), so nothing
else allocates meanwhile.

### The smoke test

`scripts/smoke-test.ps1 [-BuildDir target\release]` starts a hidden foreground
host on a private pipe and data directory, then drives the real CLI through
search, fuzzy matching, filters, file creation, a directory rename, deletion,
and reconciliation after the host was down while files changed. It cleans up
the process and leaves its fixture and logs under `.tools\smoke-*` for
inspection. It needs local named-pipe access, which some sandboxes block.

## 6. Testing the installed service

The installed service runs as LocalSystem, starts automatically, reads raw
volumes, and lets every local user search every indexed name. Test it on a
**disposable machine**: a VM or Windows Sandbox (NTFS, administrator rights,
and everything is discarded when it closes). Do not install it on your
development machine just to run tests.

A typical run, from an **elevated** terminal in the folder holding both
release binaries:

```powershell
.\compass.exe service install --no-start            # register, but index nothing yet
@{ roots = @('C:\CompassTest') } | ConvertTo-Json |
    Set-Content -Encoding ascii "$env:ProgramData\Compass\config.json"
.\compass.exe service start
& "$env:ProgramFiles\Compass\compass.exe" status     # wait for "complete": true
Get-Content "$env:ProgramData\Compass\logs\service.log"
# ... exercise it ...
.\compass.exe service uninstall --purge             # remove the service, binaries and data
```

Notes:

- **Without `--no-start`, install starts the service at once**, and with no
  `config.json` it indexes every fixed drive. Use `--no-start` (or write
  `config.json` first) whenever the roots must be limited. The service is
  still registered for automatic start, so it also starts at the next boot.
- **Check which backend ran.** A `compass status` warning like
  `USN unavailable for C:\; using watcher and periodic scans: ...` means the
  NTFS path failed and the service fell back to walking and notifications.
  No such warning, and live changes appearing within about 2 s, means the
  journal is in use.
- **Check whether a start scanned or resumed.** `service.log` says
  `resumed from the saved index in ...; replaying the changes since` when the
  saved index was used, or `not resuming from the saved index: <reason>`
  before a full scan (changed roots or exclusions, a replaced journal, and so
  on). A first start has nothing to resume and scans. A healthy installed
  service scans once; later starts resume and are complete again in about
  1.4 s on 510k entries (see [BENCHMARKS.md](docs/BENCHMARKS.md)), and a
  periodic scan runs only when one is due.
- **Corrupt or newer-version `index.db`** is renamed to `index.db.bad`, with a
  warning, and rebuilt. `index.db-wal` and `index.db-shm` sit beside the
  database (WAL mode) and are normal.
- **`compass status`** shows `last_full_scan_unix` (the last full scan) and
  `last_update_unix` (the last change of any kind). Watching the second one
  move is a quick way to see that live updates arrive.
- **Crash recovery** can be checked by killing the process
  (`Stop-Process -Id (Get-CimInstance Win32_Service -Filter "Name='CompassIndexService'").ProcessId -Force`).
  The SCM restarts it after 5 s, then after 30 s on a second failure.
- **`uninstall` without `--purge`** deliberately keeps
  `%ProgramFiles%\Compass` and `%ProgramData%\Compass` (the index database
  with its journal positions, configuration, logs). `--purge` removes both.
  When the running CLI is the installed copy, it is moved to `%TEMP%` and
  deleted at the next restart.

### Driving a VM over SSH

Windows' OpenSSH server works well for scripted VM tests. Two things to know:
the remote default shell is `cmd`, and `cmd` limits a command line to 8191
characters. Instead of passing long scripts inline, copy a `.ps1` file over
with `scp` and run
`ssh user@vm "powershell -NoProfile -ExecutionPolicy Bypass -File C:\path\script.ps1"`.
An administrator's SSH session runs with a full (High integrity) token, so the
live NTFS test and service management work without a UAC prompt. Keep VM
credentials out of the repository.

## 7. Checking Linux

The service is Windows-only for now, but `compass-core` and the portable
service modules (`launch`, `protocol`, `log`) must keep building and passing
their tests on Linux. In WSL, use a separate target directory so Linux and
Windows artifacts do not mix, and the Linux Rust toolchain rather than the
Windows `.tools` one:

```bash
cd /mnt/c/path/to/compass
CARGO_TARGET_DIR=target/linux cargo test -p compass-core
CARGO_TARGET_DIR=target/linux cargo clippy -p compass-service --all-targets -- -D warnings
CARGO_TARGET_DIR=target/linux cargo test -p compass-service
```

## 8. Checklists for common changes

**A new search option or filter**

1. Add the field to `SearchRequest` in `compass-core`. The struct is
   `#[serde(default)]`, so the field's `Default` value must mean "no filter".
   Parse and validate it in the index, so the CLI's local validation and the
   service agree.
2. Add the Clap argument in `compass-cli/src/main.rs` and map it into the
   request.
3. Cover parsing, matching, and the "unknown metadata never matches" rule with
   core tests.
4. Document it in the README's filter section and option table.

**A new IPC request**

1. Add the `Request` and `Reply` variants in `compass-service/src/protocol.rs`,
   handle them in `windows/server.rs`, and add a pipe test.
2. Decide who may call it. Searches and status are open to every local user;
   anything that changes state checks `client_is_administrator`. Never add
   file-content reads or command execution to this privileged surface.

**A new service management command or option**

1. Extend `ServiceCommand` and `parse_service_command` in
   `compass-service/src/launch.rs` (the CLI and `compass-service.exe --<action>`
   share it) and its tests.
2. Implement it in `windows/install.rs`.
3. Update the CLI's `after_help` text (a literal, so it does not pick up the
   change automatically) and the README's management table.

**Changing the `Status` or search JSON**

These are printed to users and parsed by scripts. Update the README tables
alongside the change. Missing optional fields deserialize as `None`, so
additions are compatible.

**Changing the SQLite schema**

Raise `SCHEMA_VERSION` in `compass-core` (and the `PRAGMA user_version` in the
table-creation script beside it). The store is a startup cache: an older
schema is discarded and rebuilt by the next full scan, and a file that is
corrupt or from a newer version is set aside as `index.db.bad`, so no
migration is needed, but cover the replacement in a test.

**Changing journal replay, persistence, the index's file-ID operations or what an index contains**

A healthy volume is never rescanned, so a replay error would stay unnoticed.
The file-ID operations of `SearchIndex` (`add_name`, `set_name`,
`remove_name`, `place_file`, `insert_identified`, `add_names`,
`clear_records_under` and the rest of the "Files known by ID" block in
`index.rs`) are the namespace journal replay runs on, so a change to them is a
change to replay.

1. After a change to journal replay, persistence or those operations, compare a resumed index
   with a rebuilt one on a real NTFS volume: change files while the service is
   stopped, start it, list the index (all paths, files over 1 MiB, files
   modified this month), run `compass index rebuild` and list again. The
   listings must be identical. `live_resume` and `live_hard_links` (§5)
   cover part of this on the temporary directory's volume.
2. If a change makes an index saved by the old version unfit to continue from,
   and the schema does not change, raise `RESUME_FORMAT` in
   `compass-service/src/windows/scanner.rs`. A start then scans instead of
   resuming.

**Win32 FFI**

Prefer `windows-sys` definitions. Where a constant has to be written by hand,
check it against the Windows SDK headers and pin the value in a unit test.
For example, `fsctl_codes_match_the_windows_sdk` exists because a wrong
transfer-method bit made `FSCTL_QUERY_USN_JOURNAL` fail with Win32 error 1,
which silently pushed the service onto its slower fallback.

## 9. Conventions

- Clippy runs with warnings denied, and code is formatted with `rustfmt`.
- Gate Windows-only code with `cfg(windows)`. The non-Windows build must still
  compile; `unsupported.rs` provides the stubs.
- In the service, `State` fields are private and every transition is a method.
  Build large structures (new indexes) *outside* the write lock and only swap
  them in under it. The index has a lock of its own (`IndexCell`): take it
  after the state's lock, never before, and never hold it while reading the
  file system.
- Unknown metadata is `None`, never zero, and fails metadata filters.
- USN timestamps describe journal events. Never use them as file times.
- Files that vanish mid-scan are silent removals, not warnings.
- When behaviour or structure changes, update [ARCHITECTURE.md](docs/ARCHITECTURE.md),
  the README (for anything user-visible), and [AGENTS.md](AGENTS.md).

## 10. Troubleshooting

| Symptom | Meaning and fix |
| --- | --- |
| `An Application Control policy has blocked this file` / OS error **4551** | A machine policy blocks running freshly built binaries (build scripts, proc-macro DLLs, tests). It is not a compiler error, and reinstalling Rust does not help. Fix the policy, or build where it allows local binaries. |
| Win32 error **5** opening `\\.\C:` or managing the service | The terminal is not elevated. Raw volume access and SCM changes need a real administrator token. `fsutil usn queryjournal C:` working does not prove the raw handle can be opened. |
| Win32 error **1** from an `FSCTL_*` call | NTFS did not recognize the control code; check it against the SDK (§8). |
| `64-bit mode not compiled in` / `Invalid bfd target` | A 32-bit MinGW is first on `PATH`; put `.tools\mingw64\bin` first. |
| CLI exit code **3** | Not an error: the index is incomplete (scan in progress, or an unresolved warning), so results may be missing entries. `compass status` lists why. |
| `compass status` warns about the cached index, or searches return nothing right after a start | The pipe answers before the cache is loaded; results are flagged incomplete (exit code 3) until the load finishes and, after a restart, the journal replay catches up. |
| CLI cannot connect to a foreground host | The CLI and the host must use the same `COMPASS_PIPE_NAME`. |
