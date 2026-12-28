# Developing Compass

This guide is for people working on Compass itself: setting up a machine,
the everyday build and test loop, running the indexer locally, testing the
installed service safely, the checklists for common kinds of change, and
troubleshooting.

Related documents:

| Document | Read it for |
| --- | --- |
| [README.md](README.md) | What Compass does and how to get started. |
| [CLI reference](docs/CLI.md), [installation guide](docs/INSTALLATION.md), [launcher guide](docs/LAUNCHER.md) | The user-facing contract for search, service management and the launcher. |
| [CONTRIBUTING.md](CONTRIBUTING.md) | Issues, branches, commits and pull requests. |
| [CODING_STANDARDS.md](docs/CODING_STANDARDS.md) | How code is written: Rust, TypeScript, tests, comments. |
| [ARCHITECTURE.md](docs/ARCHITECTURE.md) | The overview of the design; each crate and service subsystem is described under `docs/architecture/`, with the invariants to keep. |
| [BENCHMARKS.md](docs/BENCHMARKS.md) | The search benchmark, and measurements of scans, searches, restarts and memory on a real drive. |
| [decisions.md](docs/architecture/decisions.md) | What was decided about behaviour and design, with dates; not to be reversed without asking. |
| [AGENTS.md](AGENTS.md) | Instructions for AI coding agents. |

## 1. Setting up a machine

Compass is developed on Windows 11 x64. You need:

- **Rust stable with the MSVC toolchain** (`rustup default stable-x86_64-pc-windows-msvc`),
  with the `rustfmt` and `clippy` components.
- **Visual Studio C++ Build Tools.** The SQLite library is compiled from its
  bundled C sources, so a working C compiler is required, not just Rust.
- **Git**.
- **Node.js 24** with npm, for the launcher's page (CI uses 24; the page's
  check scripts run `.ts` files directly, which older versions cannot).

Optional:

- **A workspace-local GNU toolchain.** If Rust is not installed system-wide,
  a toolchain can live in the ignored `.tools\` folder (`.tools\cargo`,
  `.tools\rustup`, and a 64-bit MinGW in `.tools\mingw64`). Select it for the
  current PowerShell session with `. .\scripts\dev-env.ps1`. The 64-bit MinGW
  must come first on `PATH`; a 32-bit `C:\MinGW` earlier on `PATH` causes
  `64-bit mode not compiled in` / `Invalid bfd target` link errors. If the
  script policy blocks dot-sourcing, set the same variables by hand:

  ```powershell
  $env:CARGO_HOME = "$PWD\.tools\cargo"
  $env:RUSTUP_HOME = "$PWD\.tools\rustup"
  $env:PATH = "$PWD\.tools\cargo\bin;$PWD\.tools\mingw64\bin;$env:PATH"
  ```
- **WSL Ubuntu with Rust and GCC**, to check that every crate but the
  launcher still builds and passes its tests on Linux (§7).
- **A disposable Windows VM or Windows Sandbox**, to test the installed
  service (§6).

## 2. Repository layout

```
Cargo.toml              workspace (edition 2021, release: thin LTO, 1 codegen unit (16 for compass-ui), stripped)
crates/
  compass-core/         records, query parsing and matching, SearchIndex, SQLite Store, conditions (portable)
  compass-log/          size-capped rotating log file shared by the service and the launcher (portable)
  compass-windows/      directory walker, drive discovery, raw NTFS APIs (Windows code behind cfg)
  compass-service/      service host, indexing worker, IPC, installation; compass-service.exe
  compass-cli/          the compass.exe command
  compass-ui/           the launcher (Tauri; on Linux with the feature `launcher`): window shell, search, actions, icons
    tauri.installer.conf.json, installer/hooks.nsh
                        the setup program's configuration and NSIS hooks (§6)
ui/                     the launcher's page (Vite, React, TypeScript, Tailwind)
  scripts/              page checks (check-search.ts, check-settings.ts, check-surface.ts, check-index.ts, check-icons.ts, check-artwork.ts), the icon
                        generators, and window/ (start, check and measure scripts for the real window, §4)
packaging/linux/        the systemd unit of the Linux service, its account and group, and the packages (nfpm.yaml and
                        their scripts)
scripts/
  dev-env.ps1           select the optional workspace-local toolchain
  smoke-test.ps1        end-to-end test of a foreground host through the real CLI
  smoke-test.sh         the same on Linux
  service-test.sh       install, check and remove the Linux service (CI runner or container only, §7)
  build-packages.sh     build the .deb and the .rpm (Docker, §7)
  package-test.sh       install, upgrade and remove a package (CI runner or container only, §7)
  package-launcher-test.sh  run launcher-test.sh on the launcher of a package (container only, §7)
  build-installer.ps1   build the setup program (NSIS) with the three programs
  setup-test.ps1        install, check and uninstall the setup (CI runner or VM only, §6)
  upgrade-test.ps1      upgrade the latest release with the setup (CI runner or VM only, §6)
  previous-release.ps1  download the latest release's setup and fetch its tag, for upgrade-test.ps1
  setup-common.ps1      what both setup tests share
  vm/                   vm.sh and remote.ps1: scripts and jobs on the test VM over SSH (§6)
.github/workflows/      ci.yml (checks), packages.yml (the Linux packages, for both), release.yml (setup and packages, on a
                        version tag)
.github/ci/             changes.mjs: which CI jobs a change needs, with its tests
```

`compass.exe`, `compass-service.exe` and `compass-ui.exe` are always built,
shipped and installed together, with the workspace's one version; mixing
versions is not supported.
[docs/architecture/compass-service/README.md](docs/architecture/compass-service/README.md) maps every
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

Before pushing, run what a pull request's CI runs on Windows:

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build -p compass-cli -p compass-service
powershell -ExecutionPolicy Bypass -File scripts/smoke-test.ps1 -BuildDir target/debug
```

and, after a change to `ui/`, the page's checks (from `ui/`, see
[Checking the page](#checking-the-page)): `npm run build`,
`node scripts/check-search.ts`, `node scripts/check-settings.ts`, `node scripts/check-surface.ts`,
`node scripts/check-index.ts`,
`npm run check-icons`, and `npm run check-artwork` after a change to the
icons.

### What CI runs

[`.github/workflows/ci.yml`](.github/workflows/ci.yml) starts on every pull
request and push to `main`, but runs only the jobs the change needs. The
`changes` job decides, with
[`.github/ci/changes.mjs`](.github/ci/changes.mjs): each changed file selects
workspace crates, other checks, or nothing, and the crates are closed over
their reverse dependencies, read from `cargo metadata` (a `compass-core`
change selects every crate, a `compass-cli` change the CLI alone). On a pull
request the changed files are the merge commit's diff against the base, a
rename counting as both of its paths.

| Job | Runner | Runs when | Checks |
| --- | --- | --- | --- |
| `changes` | Ubuntu | always | the classifier's tests, then the selection (listed in the run's summary) |
| `rustfmt` | Ubuntu | any crate is selected | `cargo fmt --all -- --check` |
| `windows` | Windows | any crate is selected | Clippy and `cargo test` on the selected crates (`--workspace` when all are); on a pull request that selects the CLI or the service, a debug build of both and the smoke test on `target/debug` |
| `linux` | Ubuntu | any crate is selected | Clippy and `cargo test` on the selected crates, the launcher without its window; when the CLI or the service is selected, the tests that need root (`as_root_`) on ext4 and on btrfs, a debug build of both, `scripts/smoke-test.sh` and `scripts/service-test.sh` |
| `launcher-page` | Ubuntu, Node 24 | the page, its dependencies or the icons changed | `npm ci`, `npm run build` (icons, types, bundle), `check-search.ts`, `check-settings.ts`, `check-surface.ts`, `check-index.ts`, `check-icons`, `check-artwork` |
| `launcher-linux` | Ubuntu, Node 24 | `compass-ui` is selected, or the page or `scripts/launcher-test.sh` or its portal or tray changed | with WebKitGTK installed: the page, Clippy and `cargo test` on `compass-ui` with the feature `launcher`, then a debug build and `scripts/launcher-test.sh` |
| `installer` | Windows | packaging changed (`build-installer.ps1`, `release-tag*.ps1`, `setup-*.ps1`, `upgrade-test.ps1`, `previous-release.ps1`, `update-feed.ps1`, `tauri*.conf.json`, `installer/`, `release.yml`, the root `Cargo.toml`, either lockfile), or the service code the setup's hooks run (`launch.rs`, `install.rs`, `path_env.rs`, `running.rs`, `startup.rs`) | `scripts/release-tag-test.ps1`, `scripts/build-installer.ps1 -TargetDir target-release`, the smoke test on `target-release/release`, then `scripts/upgrade-test.ps1` from the latest release and `scripts/setup-test.ps1` on the setup |
| `packages` | Ubuntu | the Linux packages changed (`packaging/linux/`, `build-packages.sh`, `package-test.sh`, `package-launcher-test.sh`, `packages.yml`, `release.yml`, the root `Cargo.toml` or `Cargo.lock`) | [`packages.yml`](.github/workflows/packages.yml): `scripts/build-packages.sh`, `scripts/package-test.sh` for the `.deb` on the runner and for the `.rpm` in a Fedora container, the `.rpm` installed in an image, `scripts/package-launcher-test.sh` in containers of Ubuntu, Debian and Fedora, and the `.rpm` on AlmaLinux 9, where the launcher cannot run |
| `actionlint` | Ubuntu | a workflow changed | a pinned actionlint |
| `ci-gate` | Ubuntu | always | fails when `changes` failed or a selected job failed or was cancelled |

Some paths select nothing: the root documents and `docs/` (but
`docs/ARCHITECTURE.md` selects `compass-core`, whose tests read its
conditions table), the issue and pull request templates, `.gitignore`,
`scripts/dev-env.ps1`, the VM scripts (`scripts/vm/`) and the manual window
scripts (`ui/scripts/window/`). A documentation-only change runs `changes`
and the gate only.
`ui/src/bindings.ts`, generated from the launcher's Rust types, selects
`compass-ui` as well as the page, so a change to it runs the test that checks
it.

Everything runs on a push to `main`, on the weekly scheduled run, on a manual
run (Actions, CI, "Run workflow", on any branch), and when a pull request
changes `ci.yml` or `.github/ci/`, or a path no rule knows. The runs on `main`
keep the dependency caches warm: `Swatinem/rust-cache` saves them only from
`main`, pull requests restore them, and GitHub evicts a cache unused for 7
days. `windows` and `installer` each have their own (debug in `target`,
release in `target-release`); the cache holds the dependencies, not the
workspace crates. The release workflow restores no Rust build cache, since
what it compiles is signed for the updater. `ci-gate` is the check to require:
GitHub counts a job skipped by its `if:` as passed, even when the selection
failed.

A new push to a pull request cancels its earlier run; runs on `main`, the
scheduled and the manual ones are never cancelled.

Every job, the release workflow's included, has a `timeout-minutes` above its
slowest normal run (20 for `windows`, 30 for `installer` and the release, 10
to 20 on Ubuntu), so a hung test fails the run in minutes; without one GitHub
waits 6 hours (issue #109). The steps that run `upgrade-test.ps1` and
`setup-test.ps1` have their own, 15 and 10 minutes. The scripts limit most of
their waits one by one, not their total, so whichever limit expires first ends
the step. While the runner responds, a step ended this way leaves its log. A
runner that stopped responding is ended only by the job's limit plus up to 5
minutes of cancellation, and may leave no log. Raise a limit when a normal run
grows towards it.

Pull requests build release binaries only when packaging changes (thin LTO,
and one codegen unit for every crate but the launcher's, make it slow). When a
change could behave differently in release, run it yourself:

```powershell
cargo build --workspace --release
powershell -ExecutionPolicy Bypass -File scripts/smoke-test.ps1 -BuildDir target/release
```

To see what a change would run: `node .github/ci/changes.mjs <paths>`, or
`node .github/ci/changes.mjs $(git diff --name-only --no-renames main...)`
from Git Bash. After a change to the classifier, run its tests with
`node --test .github/ci/changes.test.mjs`. Keep `Cargo.lock` committed.

Branches, commits and pull requests follow
[CONTRIBUTING.md](CONTRIBUTING.md#branches).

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

`COMPASS_EXCLUSIONS` (also `;`-separated) adds excluded subtrees. On Linux both
are `:`-separated, and the default is the home folder; without
`COMPASS_DATA_DIR` the data is in `~/.local/share/compass` there, and
`config.json` in `~/.config/compass`. Logs go to
`<data dir>\logs\service.log` (written by `compass-log`) and are mirrored to
the terminal. The data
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

Prerequisites, besides the Rust toolchain: Node.js 24 with npm, and the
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
  non-default manifests`, which is only a warning: Tauri's manifest (Common
  Controls v6) and MinGW's `default-manifest.o` (long paths, asInvoker,
  linked by GCC's specs) are both language 0x0409, and the exe keeps Tauri's
  as manifest 1, the one that matters.
- A running `compass-ui.exe` cannot be relinked, and a second launch only
  shows the first instance. Test with a copy (`start.ps1` does) so the build
  output stays free.
- `COMPASS_PIPE_NAME` must reach the launcher unchanged. Git Bash rewrites a
  `\\.\pipe\...` value on its way into a program's environment ("cannot find
  the path specified"): set it from PowerShell, or from Node's `spawn`
  environment.
- Icons: the app icon is generated from `crates/compass-ui/icons-source.svg`
  with `npx tauri icon` (then delete the mobile and macOS outputs); the tray
  icon from `icons-tray-source.svg` with `npm run tray-icon` in `ui/`
  (supersampled 16x and box-averaged, because a direct small render was
  lopsided); the search bar's icon is `ui/src/assets/compass.svg`.
  `npm run check-artwork` fails when the tray icons no longer match their
  source, or when the app icons are not the RGBA PNGs and ICO sizes Tauri's
  build takes (a deliberate change of the ICO's sizes updates it). Explorer
  caches icons: to check one, extract it
  (`[System.Drawing.Icon]::ExtractAssociatedIcon`), and refresh the cache
  with `ie4uinit.exe -show`.
- Settings are in `%APPDATA%\Compass\ui-settings.json` (see the
  [launcher guide](docs/LAUNCHER.md#settings)); the tray menu's "Open settings file"
  opens it, recreating it from the settings in effect if it was deleted. A
  saved hand edit applies on its own while Settings is closed, and when the
  page is left while it is open. A copy run from `target` never
  registers itself for autostart.
- Write `tauri.conf.json` without a BOM. PowerShell 5.1's
  `Set-Content -Encoding utf8` adds one and `tauri-build` then fails.
- On Linux the launcher needs a feature and system libraries
  ([§7](#the-launcher-on-linux)).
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
node scripts/check-search.ts      # the search state machine (src/search.ts)
node scripts/check-settings.ts    # the settings view's state machine (src/settings.ts)
node scripts/check-surface.ts     # Linux's changes of height (src/surface.ts)
node scripts/check-index.ts       # the Index status page: its machine, texts, bar and needle
npm run check-icons               # the icon lookup and the type labels; runs after gen-icons
npm run check-artwork             # the tray icons match their source; the app icons' format and sizes
```

`check-search.ts` drives the pure `step(state, event)` function of
`src/search.ts` and the row path helpers: stale replies, the deferred Enter,
the selection rules, the retry. `check-settings.ts` does the same for
`stepSettings` in `src/settings.ts`: sessions and revisions, leaving a page,
the hotkey recorder and how a chord is read. `check-index.ts` does it for
`stepIndex` in `src/indexPage.ts`, and checks what `src/indexStatus.ts` says
of an answer and how `src/needle.ts` turns. `check-icons.ts` needs the generated files
(`npm run gen-icons`). The Rust side has its own unit tests in `compass-ui`
(`cargo test -p compass-ui`); one of them checks that `src/bindings.ts`, the
payload types generated from Rust, is up to date
([checklist](#8-checklists-for-common-changes)). They never open programs, Explorer windows or
the clipboard: the clipboard round trip is ignored because it would overwrite
the clipboard, and two catalog tests are ignored because they read this
machine's Start menu (`cargo test -p compass-ui live_ -- --ignored
--nocapture` runs them).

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
node ui\scripts\window\settings.mjs
node ui\scripts\window\index-status.mjs
node ui\scripts\window\check-service.mjs
node ui\scripts\window\check-actions.mjs
node ui\scripts\window\keys.mjs
powershell -ExecutionPolicy Bypass -File ui\scripts\window\stop.ps1
```

`festive.mjs` needs launchers of its own, one per mode (below):

| `COMPASS_UI_TODAY` | `start.ps1` | `FESTIVE_EXPECT` | Checks |
| --- | --- | --- | --- |
| `2026-12-24` | | (unset) | the look in the bar, results, Settings and the switch |
| `2026-12-24` | `-Pipe \\.\pipe\Compass.FestiveNoHost` | `alert` | the fatal screen's look, with no host |
| `2026-12-29` | | `none` | nothing festive outside the season |
| `2026-12-24` | `-Hidden` | `hidden` | nothing runs in a launcher started hidden |

```powershell
$env:COMPASS_UI_TODAY = '2026-12-24'
powershell -ExecutionPolicy Bypass -File ui\scripts\window\start.ps1
node ui\scripts\window\festive.mjs
powershell -ExecutionPolicy Bypass -File ui\scripts\window\stop.ps1
Remove-Item Env:COMPASS_UI_TODAY
```

- `start.ps1` builds a small fixture tree under `.tools\ui-test` (a hidden
  file, an application with a Start Menu shortcut, some 60 notes, a
  `node_modules` folder), starts a foreground host on it with its own pipe
  (`\\.\pipe\Compass.UiTest`) and data directory, and starts a copy of the
  release launcher on that pipe. Its app catalog is the fixture's
  `Start Menu\Programs` alone (`COMPASS_UI_CATALOG_FOLDER`), so the checks
  give the same rows on any machine: the fixture's shortcut is the app
  "Notepad Copy", and a small catalogue there gives two Windows settings, with
  no Control Panel. `-RealCatalog` keeps this machine's catalog instead, with
  its Windows settings and Control Panel.
  In every mode the launcher keeps its history of flag values in
  `.tools\ui-test\ui-history.json` (`COMPASS_UI_HISTORY_FILE`, set for the
  launcher only) and its opened items in `ui-history.json.opened.json`
  beside it, both emptied at each start, so the launcher never reads or
  writes your own (the checks read them only to see that they are unchanged).
  It refuses, before starting anything, a release launcher built before
  that variable existed: such a launcher would use your history, and
  `settings.mjs` would clear it. Your settings
  (`%APPDATA%\Compass\ui-settings.json`) are still read.
  `-Pipe <name>` uses a host that is already running instead (a real index,
  for `bench.mjs`), with this machine's catalog; `-Port` changes the DevTools
  port (9333 by default; the scripts read `COMPASS_UI_DEVTOOLS_PORT`).
  `stop.ps1` ends both and waits up to 10 s for each to exit (`start.ps1`
  runs it first, so a rerun starts clean). `start.ps1` returns once the
  launcher it started serves its page on the DevTools port, and fails within
  about 30 s otherwise, stopping what it started (never a `-Pipe` host): when
  the port is still taken 10 s after the stop (it names the process; a
  launcher's WebView2 processes close a moment after it), when the launcher
  exits at once (another launcher holds the single-instance rule, such as an
  installed one started at login: quit it first), when a process other than
  the new launcher's WebView2 serves the port, or when no page appears within
  20 s.
- Every step of the three checks fails with a message within a bounded
  time (issue #71; the limits are constants at the top of `lib.mjs`):
  connecting to DevTools 10 s, each DevTools request 30 s or what is left of
  the wait it is part of, showing the window 10 s (with no launcher running
  the copy started to show it would stay as the launcher: it is stopped and
  the step fails), the PowerShell helpers 20 s. A lost DevTools connection
  fails every request at once. Waits for a state (`until`) and for a height
  (`settled`, 2 s, then the check reports the last height read in time) end
  at their own deadline. A reply that arrives after its deadline counts as
  none, even when it is handled before the timer runs. `node ui/scripts/window/lib.mjs`
  checks these limits against fake DevTools servers and programs that do not
  answer, end or stay connected. `resize.mjs` and `opening.mjs`
  share these steps, but not the bound: waiting for FFmpeg to finish a
  capture and the analysis after it are not limited.
- `check-window.mjs` checks sizes, focus, the ranked rows, keys, mouse,
  the states of the results area, failed actions, Esc and reopening, and
  that a lone Alt press does not put the window in menu mode (#44): its
  helper `keymenu.ps1` posts the `WM_SYSCOMMAND` that press produces to the
  window, a window message rather than a keystroke.
- `settings.mjs [shots folder]` opens Settings from the gear and checks the
  height, the categories and their keys, edits saved when a page is left
  (read back from `%APPDATA%\Compass\ui-settings.json`), a new limit applying
  to the next search, the theme preview, the hotkey recorder (a chord sent
  through DevTools, and Backspace), Ctrl+, from the search, Clear history's
  two clicks and its result on the row, Check now's spinner and its outcome
  on the row (whatever the feed answers), gone once the page is left, and
  Esc back to the search. It changes the current account's settings file and
  puts it back at the end. Clear history deletes the launcher's history, the
  one `start.ps1` gives it, and the check makes sure your own
  `ui-history.json` is left as it was (and `ui-opened.json` with it). With a folder it also saves a
  screenshot of each page.
- `windows-settings.mjs [shots folder]` checks the rows of the fixture's
  Windows settings: their order, names and symbols (that the Settings app's
  font is served and loaded), a hidden search word, what Open folder and Copy
  path answer, and the switch, by editing the current account's settings file,
  which it puts back. It opens nothing.
- `index-status.mjs [shots folder]` opens Index status and checks the count and
  the facts against the fixture host, Esc, and the page while the host is
  stopped and once it is back.
- `check-service.mjs` stops and restarts the fixture host, and runs a fake
  server that accepts and never replies, to check the fatal screen (service
  not running, an application query, an empty query, the bar alone first, as
  the page records its first frame after the show, and the screen after its
  200 ms gate when the window is shown again, service not
  responding), the needle of the mark turning while the screen is up and back
  in its place after it, and the recovery by the retry.
- `check-actions.mjs` runs the real actions on a fixture file. **It opens the
  file's program and an Explorer window on your desktop and closes them
  again**, and uses the clipboard only if it holds plain text (which it puts
  back). Do not run it while the desktop matters. Its reveal runs on a search
  with `:type txt` and checks the round trip of the history: the action
  records the value, which then comes first in the completion of `:type t`,
  and the file with the plain query it was chosen for, and your own
  `ui-history.json` and `ui-opened.json` are left as they were. It skips that part when
  the history is off in your `ui-settings.json`.
- `keys.mjs` checks that the footer names the default window keys when the
  settings file has none, that the three longest keys still fit the footer,
  then sets other keys in the file by hand (Shift+Enter, Alt+Down, Ctrl+Tab)
  and checks that the footer names them, that plain
  Enter no longer opens, that Alt+Down opens the folder instead of moving,
  that on a focused chip Enter still removes it while Shift+Enter opens, and
  that Ctrl+Tab copies the path; then it puts your file back and checks
  that the footer names your keys again. Like
  `check-actions.mjs`, **it opens a program and an Explorer window on your
  desktop**, and uses the clipboard only if it holds plain text. The keys
  are DevTools events, which never reach WebView2's own browser keys, so
  whether a key is taken before the page (F5, Ctrl+P) is checked natively on
  the test VM, not here (none was, 2026-12-13; docs/architecture/ui.md).
- `festive.mjs [shots folder]` checks the Christmas look (issues #204,
  #248). The launcher must be started with `COMPASS_UI_TODAY=YYYY-MM-DD` (read
  once at start) set to a date from 22 to 28 December, as above. It checks
  that nothing moves while the window is hidden, the twelve bulbs coming on
  and then changing, the pointer swinging them and their coming to rest, the
  falling snow on the empty bar and none with a chip, results or Settings,
  the bulbs' bottom against the capitals' top and the text painting over the
  lights, the footer's boxes with the longest keys and a 28 px stand-in for
  the update button with and without the season, reduced motion, forced
  colors, and the switch turned off and on by a hand edit of the settings
  file while Settings is closed; like `keys.mjs` and
  `settings.mjs`, it edits `%APPDATA%\Compass\ui-settings.json` and puts it
  back. With `FESTIVE_EXPECT=alert`, against a launcher started on a pipe
  nobody serves, it checks the fatal screen's look; with
  `FESTIVE_EXPECT=none`, against a launcher started with a date outside the
  season, that nothing festive shows. These two only read. With a folder it
  saves screenshots (bar, long query, results, Settings, light and dark, the
  fatal screen).
- `bench.mjs` replays typing traces for keystroke-to-paint times, and
  `memory.ps1 [-Label name]` sums the memory of the launcher and the WebView2
  processes below it; see
  [BENCHMARKS.md](docs/BENCHMARKS.md#launcher-window-keystroke-to-paint-and-memory-2026-11-15).
  Start the launcher against a host with a real index (`start.ps1 -Pipe`) for
  numbers worth keeping.
- `resize.mjs [label] [out] [cycles]` records the window growing and
  collapsing as it reaches the screen and measures each transition from the
  frames: how long it is on screen, refreshes that showed nothing new, and
  rows of window with no page in them (`resize.rs` exists to keep that at
  zero; docs/architecture/compass-ui.md). It needs FFmpeg with the `ddagrab` source
  (`winget install Gyan.FFmpeg`; on PATH or in `FFMPEG`) and the monitor's
  refresh rate in `RESIZE_RATE` when it is not 75 Hz;
  `RESIZE_ANALYZE_ONLY=1` analyses the capture already in the folder again. It
  writes `summary.json`, frame-by-frame contact sheets and a ten times slower
  video under `.tools\ui-test\resize\`, and fails (exit 1) when the capture
  is not a measurement (see the backdrop below); `RESIZE_SELF_TEST=1` checks
  those verdicts on made-up frames. Run it after a change to `resize.rs` or a
  Tauri or wry upgrade; see
  [BENCHMARKS.md](docs/BENCHMARKS.md#launcher-window-animated-resize-2026-11-22).
- `opening.mjs [label] [out] [cycles]` records the bar as the window is
  hidden and shown again and reads, for each show, the bar's strength and
  place frame by frame. It runs four kinds of show: normal (half before the
  others), interrupted (hidden about 90 ms into its fade, then shown again),
  quick (shown about 15 ms after a hide, while Windows still fades it out) and the
  results view (`OPENING_INTERRUPTED`, `OPENING_QUICK` and `OPENING_RESULTS`
  set their counts). `OPENING_QUICK_DELAY` sets the wait in milliseconds
  before requesting a quick reopen (default 0). A normal, interrupted or
  results show passes if it starts faint, fades in and holds. Run it outside
  the Christmas season: the falling snow and the lights change the pixels
  after the fade, so shows do not hold. A quick one
  must be visible before the hide and come straight back to nearly full
  strength and hold. Windows can start fading it out before the cancel.
  The dip may last up to 135 ms, including at most 27 ms blank. A climb
  through partial levels or a second deep dip fails the check. Each hide
  but a quick one is checked too: Windows' fade-out after a settled show,
  and an instant hide after an opening caught partly faded in. With window
  animations off (`SPI_GETANIMATION` and `SPI_GETCLIENTAREAANIMATION` both
  off, as `fade.rs` reads them) every hide must be instant and a quick
  reopen is judged as a normal show. It fails
  (exit 1) on any refusal or problem with the capture; `OPENING_EXPECT=report`
  only reports the shows, for a build without the fade, and
  `OPENING_SELF_TEST=1` checks its verdicts on made-up traces. It needs
  FFmpeg like `resize.mjs`, flashes the page red three times to line its
  clock up with the video, and takes `OPENING_RATE` and
  `OPENING_ANALYZE_ONLY` like `RESIZE_RATE` and `RESIZE_ANALYZE_ONLY`; its
  results go under `.tools\ui-test\opening\`. Run it after a change to
  `fade.rs` or to how the window is shown and hidden; see
  [BENCHMARKS.md](docs/BENCHMARKS.md#launcher-window-opening-fade-2026-12-09).
- Both record over a solid green window (`backdrop.ps1`), against which the
  window's edges can be read. The green window is always on top, like the
  launcher, and placed directly under it, so other windows can stay open
  and change around it. Its own area, about 200 px around the window, is
  reserved (clicks there land on it). It puts itself back under the
  launcher if another always-on-top window gets between them, and closes
  when the launcher or the script ends. Use Acrylic with transparency
  effects enabled and keep the launcher in the foreground. Each script
  hides and reopens it once over the green before recording. This gives
  Acrylic a chance to refresh a stale sample of the desktop
  ([measurements](docs/BENCHMARKS.md#window-checks-over-green-2026-12-13)).
  Both scripts refuse a recording whose bar lacks the green tint or whose
  tint changes between reference frames. If that happens, check the
  backdrop setting and rerun with the area behind the launcher clear.
  FFmpeg records output 0, the primary monitor, and each show places
  the launcher on the monitor under the cursor: start with the cursor on the
  primary monitor and keep it there. Both work at any scaling: their
  PowerShell helpers read and place windows in physical pixels, as FFmpeg
  records them. They refuse to start when the launcher is not per-monitor
  DPI aware or its page's scale and width disagree with its window, and
  when the primary monitor has no room for what the analysis reads.
  `resize.mjs` needs the expanded window and 64 px (scaled) of backdrop
  below it, past its shadow (which reaches about 57 px). The window's
  expanded height does not depend on the results (`layout.rs` fits it to
  the work area), so where that band does not fit, as on a 1080-pixel
  monitor at 175 %, the check refuses and says how much is missing. It
  reports the rows the window has room for and the results it shows in
  its output and `summary.json`.
  `opening.mjs` needs only the bar; its tiles keep what fits of their
  border. The green window must cover the capture region; its margin stops
  at the screen's edges. A run
  is not a measurement, and fails, when the backdrop had to be put back,
  could not start, closed early or did not stop when asked (the script
  closes its input), the launcher moved or closed, a transition, show or
  flash is missing, the still window looks different from its first frames
  before one of `resize.mjs`'s transitions (the Acrylic switched what it
  samples, or the launcher lost the foreground), or the green is missing
  where only the backdrop should show: below the window and inside its edge
  in `resize.mjs`'s two columns, and in the hidden frames `opening.mjs`
  compares with. Two things the launcher itself does are measured, not
  refused: a window grown before its page painted during a transition,
  which shows one flat colour down to its edge in both columns (counted as
  rows with no page; on a still window it refuses the run), and a
  transition that holds, within 2 px and not moving steadily on (as an
  easing's last frames do), for up to eight frames short of the
  bar's or the expanded height and then goes on (counted as its stalls and
  in its time; a longer hold, or a capture ending before the window reaches
  one of those heights, refuses the run). The helper's reports are kept in
  `run.json`. Each analysis checks those reports and the recorded pixels
  and writes its findings to `summary.json`.
  `node ui/scripts/window/lib.mjs` checks how the
  backdrop's reports are collected. An unrelated always-on-top window over
  the launcher, or one that comes and goes between two of the backdrop's
  checks (every 100 ms), can still cover the area outside those places.

The window needs a desktop, which an SSH session lacks: on the test VM, run
these scripts as a desktop job (`scripts/vm/vm.sh job`, §6). `resize.mjs`
and `opening.mjs` cannot run on the test VM at all: FFmpeg's `ddagrab` finds
no Direct3D 11 device in its session. The real hotkey, real typing, the light theme and other monitors
are checked by hand.

## 5. Tests

### Where tests live

Unit tests are each module's `#[cfg(test)] mod tests`, always in a file of
its own: the tests of `scanner.rs` are in
`scanner/tests.rs`, those of a `lib.rs` or `mod.rs` in `tests.rs`
beside it ([coding standards](docs/CODING_STANDARDS.md#4-testing-and-reliability)).
Their paths are those of the module, so `cargo test -p compass-service
scanner::tests::` runs one module's tests. Shared fixtures:

- `compass-service/src/test_support.rs`: `entry(path)` builds a test `Entry`,
  `TempDir` is a unique temporary directory removed on drop, and
  `directory_link` makes a junction (a symbolic link on Linux).
  `TestServer` serves the real listener of either system on an address of its
  own, for the tests that run on both.
- `compass-service/src/windows/test_support.rs` and
  `linux/test_support.rs`: that address (`TestAddress`), a unique pipe name or
  a socket in a temporary directory, with the same functions.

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
| `cargo test -p compass-core --release --lib saved_index_census -- --ignored --nocapture` | `COMPASS_MEASURE_DB`: a copy of a store, such as one `examples/walk_save.rs` wrote (opening a store may write to it) | The index's census (`SearchIndex::census`) after loading the store: live, occupied and allocated memory per part, how often names repeat, and the postings' list lengths and layout. A store holds paths only, loaded in key order: no file IDs. |
| `cargo test -p compass-core --release --test churn -- --ignored --nocapture` | Release mode, under 1 GiB of RAM for the generated base or the 1.35 M-record set of BENCHMARKS.md (more for a larger store); optionally `COMPASS_MEASURE_DB`, a copy of a store, to start from its names (its records under `C:\`) instead of a million generated records | Memory and compactions under sustained churn: replay-shaped batches of creations, deletions and renames (a rebuilt build tree, a cache of unique names, atomic saves) on a large index registered as a volume, with the heap counted by allocator; prints heap over time, each compaction's duration and peak, and the other batches' latency. See [BENCHMARKS.md](docs/BENCHMARKS.md#index-churn-2026-12-17). |
| `cargo test -p compass-windows live_ntfs -- --ignored --nocapture` | An **elevated** terminal, NTFS `%TEMP%` | Real MFT enumeration and USN journal replay of a create, rename and delete, and the names the file layout reports for a hard link. It only reads the volume and journal, and removes its own files. |
| `cargo test -p compass-windows live_journal_buffer_can_end_inside_a_rename -- --ignored --nocapture` | An **elevated** terminal, NTFS `%TEMP%` | That a journal buffer can end between the two records of a rename (issue #96): 20,000 renames of one file with long names, read back buffer by buffer. It writes about 20 MiB of journal records and removes its own file. |
| `cargo test -p compass-service live_hard_links -- --ignored --nocapture` | An **elevated** terminal, NTFS `%TEMP%` | Nine hard-link steps replayed from the real journal, each checked against the disk. |
| `cargo test -p compass-service live_resume -- --ignored --nocapture` | An **elevated** terminal; enumerates the whole volume of `%TEMP%` (NTFS) | The restart path against the real journal (`live_resume_replays_what_changed_while_nothing_was_running`): a scan is saved, files change while nothing runs, and a second run resumes from the store and replays the journal. The index must then equal the disk, and a third run must start from the end of the replay. |
| `cargo test -p compass-service live_a_failed_journal -- --ignored --nocapture` | An **elevated** terminal; enumerates the whole volume of `%TEMP%` (NTFS); a free drive letter | One poll reads the `%TEMP%` volume's journal and then fails on a volume that does not exist (`live_a_failed_journal_keeps_what_the_others_committed`): the store, reopened, must hold the first volume's new file, names and position, and only the missing volume must be due. |
| `cargo test -p compass-service watch_churn -- --ignored --nocapture` | Nothing special; runs `COMPASS_WATCH_CHURN_SECS` (default 20) | Twelve threads arm a watch, write in its folder, drop the watch and remove the folder, over and over, and fail if one makes no progress for `COMPASS_WATCH_CHURN_STUCK_SECS` (default 30). notify before 8.2.2 could deadlock there (issue #108). |
| `cargo test -p compass-service --release live_memory_breakdown -- --ignored --nocapture --test-threads=1` | An **elevated** terminal; reads a whole volume (`COMPASS_MEASURE_VOLUME`, default `C:\`) | Exact live heap after each step of the NTFS full-scan pipeline (the early index of enumerated names, the index the metadata walk builds, the names adopted from the early one, the open store), and where the index memory goes, file-ID tables included, then the index's census. |
| `cargo test -p compass-service --release scan_pipeline_memory_peak -- --ignored --nocapture --test-threads=1` | No elevation; walks a tree twice (`COMPASS_MEASURE_ROOT`, default `C:\Windows`) | Peak heap of a full scan after enumeration, and the final index breakdown, on real paths. |
| `cargo test -p compass-ui -- --ignored --exact windows::update::tests::the_release_feed_verifies_against_the_built_in_key` | A setup built with `-UpdaterArtifacts`, a folder with the signed Linux packages, and their feed: `COMPASS_RELEASE_SETUP`, `COMPASS_RELEASE_PACKAGES` and `COMPASS_RELEASE_FEED` | The feed's signatures verify the setup and the packages against the public key in `tauri.conf.json`, are bound to the workspace's version, and the feed names the release's download URLs. The `Release` workflow runs it before publishing. |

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

`scripts/smoke-test.sh [folder of the binaries]` does the same on Linux, and
adds what differs there: the default scope, `--under ..`, a rebuild, a folder
that cannot be read, the exit code of each step, and the end on Ctrl+C. The host
has a home folder, a data folder and a socket of its own, so your own host and
files are not touched. The fixture is deleted; a failed step is printed with the
host's output.

## 6. Testing the installed service

The installed service runs as LocalSystem, starts automatically, reads raw
volumes, and lets every local user search every indexed name. Test it on a
**disposable machine**: a VM or Windows Sandbox (NTFS, administrator rights,
and everything is discarded when it closes). Do not install it on your
development machine just to run tests.

A typical run, from an **elevated** terminal in the folder holding the release
binaries (`compass.exe`, `compass-service.exe` and, to test the launcher too,
`compass-ui.exe`):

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
- **Check which backend ran.** A `compass status` condition with code
  `scan.journal_unavailable` (severity `info`), like
  `USN unavailable for C:\; using watcher and periodic scans: ...`, means the
  NTFS path failed and the service fell back to walking and notifications.
  No such condition, and live changes appearing within about 2 s, means the
  journal is in use. A `scan.journal_created` condition (info) means the
  service created that volume's journal during its scan and follows it from
  then on; the condition stays until that volume is scanned again. On a test
  VM, freshly formatted NTFS VHDX volumes have no journal, so the service
  creates one for each (unless `create_journals` is `false` in `config.json`).
- **Check whether a start scanned or resumed.** `service.log` says
  `resumed from the saved index in ...; replaying the changes since` when the
  saved index was used, or `not resuming from the saved index: <reason>`
  before a full scan (changed roots or exclusions, a replaced journal, and so
  on). A first start has nothing to resume and scans. A healthy installed
  service scans once; later starts resume and are complete again in about
  1.4 s on 510k entries (see [BENCHMARKS.md](docs/BENCHMARKS.md)), and a
  periodic scan runs only when one is due.
- **Corrupt or newer-version `index.db`** is renamed to `index.db.bad`, with a
  `store.corrupt` warning (in `compass status` until the rebuilt database holds
  the whole index, and in `service.log`), and rebuilt. `index.db-wal` and `index.db-shm` sit beside the
  database (WAL mode) and are normal.
- **`compass status`** shows `last_full_scan_unix` (the last full scan) and
  `last_update_unix` (the last change of any kind). Watching the second one
  move is a quick way to see that live updates arrive.
- **Crash recovery** can be checked by killing the process
  (`Stop-Process -Id (Get-CimInstance Win32_Service -Filter "Name='CompassIndexService'").ProcessId -Force`).
  The SCM restarts it after 5 s, then after 30 s on a second failure.
- **`uninstall` without `--purge`** deliberately keeps
  `%ProgramFiles%\Compass` and `%ProgramData%\Compass` (the index database
  with its journal positions, configuration, logs). `--purge` removes both;
  it also ends the running launchers, removes their startup entry for every
  signed-in user and deletes the purging account's own launcher files.
  When the running CLI is the installed copy, it is moved to `%TEMP%` and
  deleted at the next restart.

### Testing the setup program

Build it with `scripts\build-installer.ps1` (add `-TargetDir target-installer`
while a launcher runs from `target\release`, whose executable cannot be
replaced then). It needs the MSVC toolchain (a GNU build would need
`WebView2Loader.dll` beside the launcher) and the page's dependencies
(`npm ci` in `ui\`); Tauri's CLI downloads NSIS on first use. `-Version <x>`
checks that a release tag names the workspace's version;
`-UpdaterArtifacts` also signs the setup for the updater (`<setup>.sig`, from
which `scripts\update-feed.ps1` writes `latest.json`) with the key in
`TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`;
`-Config <file>` merges more Tauri configuration last (another updater key, a
local feed). Copy `Compass_<version>_x64-setup.exe` to the VM, and run it
there; never on the development machine. For an upgrade, build a second setup
with a higher `version` in `[workspace.package]` and do not commit that
change.

CI runs the silent route on the runner, which is disposable and elevated:
`scripts\setup-test.ps1 -Setup <setup.exe> -Disposable` (the release workflow
runs it too, before publishing). On a clean machine, with the service limited
to a fixture folder by a `config.json` written first, it installs silently and
checks the service (running, automatic, LocalSystem, in
`%ProgramFiles%\Compass`), the machine `PATH`, the Installed apps entry, the
shortcut's AppUserModelID, a search through the installed CLI, and that
`compass service install` and `uninstall` refuse the setup's installation. It
starts the installed launcher, which writes its `HKCU` Run value, runs the
same setup again (the launcher is closed, the service resumes from its saved
index, the Run value is kept), and runs it once more with `compass.exe` held
open, which must exit with code 2, leave the Installed apps entry's
`DisplayVersion` and `CompassVersion` as they were, and start the service
again; a run with the file free then completes. Last it uninstalls silently
and checks that everything is gone but `%ProgramData%\Compass`. It does not
cover the pages, "Run Compass", a purge or the Retry and Cancel question a
file in use raises in passive or graphical mode, which stay manual.

Before it, CI and the release workflow upgrade the latest published release
with the setup just built: `scripts\previous-release.ps1 -Out <folder>`
downloads the setup of the latest release that is not a pre-release (with
`gh`, which needs `GH_TOKEN` in a workflow) and fetches its tag, then
`scripts\upgrade-test.ps1 -Setup <setup.exe> -Candidate <build dir>
-Previous <older setup.exe> [-RequireNewer] -Disposable` (the release workflow
adds `-RequireNewer`, which refuses a version not higher than the older one;
CI on `main` builds the release's own version until it is raised, a
reinstall the hashes below still tell apart) runs on a clean machine, twice: once
with the new setup run silently (`/S`) by a SYSTEM scheduled task, in session
0, so the launcher it must end runs in another session, and once in the
test's own session as the updater runs it (`/P /UPDATE /R`). Each round
installs the older version silently, lets it index a fixture folder, starts
its launcher, switches its startup entry off as Task Manager does (the
`StartupApproved\Run` value, which a restarted launcher never writes back) and
leaves a file with unique contents in `%APPDATA%\Compass` and
`%LOCALAPPDATA%\Compass`, upgrades, and checks: the versions of the Installed
apps entry (`DisplayVersion` and `CompassVersion`), `compass.exe --version`,
`compass-ui.exe`'s file version and the service's (its `service.log` start
line); that the three installed programs are byte for byte the candidate's
(the `<build dir>` the setup was built from, except that Tauri packs a copy of
`compass-ui.exe` whose bundle type, `__TAURI_BUNDLE_TYPE_VAR_UNK` in the
build, reads `NSS`; CI builds the same version as
the latest release until a version is raised, and versions alone cannot tell
a reinstall of the release's files from the upgrade); a search through the
CLI; that the service resumed from the saved index; that the older launcher
was ended (and, with `/R`, the new one started, when a desktop shell runs in
the session); the `HKCU` Run value and its switched-off state; and every file
the launcher's folders held, the two files' contents included. The resume is
not checked when `RESUME_FORMAT` (`scanner.rs`) or `SCHEMA_VERSION`
(`store.rs`) differs between the release's tag and the working tree, which
then must rebuild; the script reads both with `git show`. A setup that has
not finished after 300 s (a question in passive mode) is ended and fails the
test. Each round ends with a silent uninstall and deletes
`%ProgramData%\Compass`, so `setup-test.ps1` can run next. The updater's own
steps (check, download, signature, tray item, UAC) stay manual (below). A
launcher cannot run in session 0 to test the opposite case: WebView2 fails
there ("Invalid window handle", 2026-12-08), from an S4U task and from SSH
alike.

Both scripts put their fixture folder on an NTFS volume of its own
(`New-Fixture` in `setup-common.ps1`): a 64 MB VHDX in `%TEMP%`, made by
`diskpart`, then detached and deleted at the end, after a failure too. The
first scan of a root reads the whole MFT of its volume: 52 to 54 s on a
runner's system drive and 7.9 s on the VM's, against 3 ms on that disk. The
runners' `D:` cannot
hold the fixture: it is ReFS since 2026-11-30, where the service has no
journal to resume from. `diskpart` reads its commands as ASCII, so the
temporary folder needs an ASCII path (a short name will do).

On the VM, run both in the desktop session, as an elevated job
(`scripts/vm/vm.sh job <name> --elevated`, below): from an SSH
session the launcher has no desktop and never writes its Run value
(2026-11-25). `upgrade-test.ps1` needs a git checkout holding the release's
tag. They run in Windows PowerShell 5.1 as well as in `pwsh`, which
CI uses. `setup-test.ps1` leaves `%ProgramData%\Compass` behind, which a
second run refuses.

- **Silently**, from an elevated SSH session or a scheduled task:
  `setup.exe /S` (`/R` starts the launcher afterwards, `/NS` skips the
  shortcuts) and `"C:\Program Files\Compass\uninstall.exe" /S`. A silent
  uninstall never deletes the data: "Delete the application data" exists only
  on the uninstaller's page.
- **In the desktop session** (an elevated job, below), since "Run Compass"
  and `/R` start the launcher with the shell's token, and the pages need a
  desktop. The pages can be driven
  without keystrokes by window messages: UI Automation sees NSIS's Win32
  controls only as panes, so post `WM_COMMAND` (the button's
  `GetDlgCtrlID`, `BN_CLICKED`) to the dialog for buttons, `BM_CLICK` to a
  check box, and `WM_SETTEXT` to the folder field. A synchronous
  `SendMessage(BM_CLICK)` on Next can block until the next page is done.
- **Check** `sc qc CompassIndexService`, the machine `PATH`, the Installed
  apps entry (`HKLM\...\Uninstall\Compass`), `Get-StartApps` (Compass with
  AppID `dev.compass.launcher`), the launcher's token (not elevated), its
  `HKCU` Run value `dev.compass.launcher`, and `service.log`
  ("resumed from the saved index" after an upgrade).

### Testing an update through the launcher

The updater upgrades with the setup in passive mode (`/P /UPDATE /R`), which
the silent test above does not cover. On the VM, with two setups built with a
test key (§8, "The updater key"):

1. Install the older setup, and start its launcher in the desktop session
   with `COMPASS_UPDATE_FEED` set to the test feed (a job whose script sets
   `$env:COMPASS_UPDATE_FEED` and runs `Start-Process "C:\Program
   Files\Compass\compass-ui.exe"`), serving the feed from a folder.
2. Choose "Check for updates" in the tray or Check now on Settings' Updates
   page, or wait a minute (automatic): the log
   (`%LOCALAPPDATA%\Compass\logs\compass-ui.log`) says the update is
   downloaded and `%LOCALAPPDATA%\Compass\updates` holds it.
3. Choose "Install Compass x.y.z and restart" (the tray) or Install and
   restart (the Updates row) and accept the UAC prompt.
4. Check the versions of the three programs, that the service runs and
   `service.log` says "resumed from the saved index", the `HKCU` Run value,
   that the restarted launcher is the new one and not elevated, and that the
   cache folder is gone. Also try declining the UAC prompt: the old version
   keeps working and the tray item stays.

The page can be driven through DevTools as in the window checks: start the
launcher with `COMPASS_UI_DEVTOOLS_PORT` and `COMPASS_UI_STAY_OPEN=1` too;
a script over SSH can attach to the port, since the port is not tied to a
session. A feed served by a small script can also fail (close the
connection) or stall after half the setup, which must end as a failed
download after the 10-minute request timeout. Pointing `TMP` and `TEMP` at a
folder the user cannot write makes the setup's staging fail, which must be
reported. The notifications the launcher posted are in the user's
notification store (`%LOCALAPPDATA%\Microsoft\Windows\Notifications\wpndatabase.db`,
SQLite: `Notification` joined to `NotificationHandler` whose `PrimaryId` is
`dev.compass.launcher`; copy it with its `-wal` first). With nobody at the
VM, a launcher started elevated (by an `--elevated` job) installs
with no prompt; ending `consent.exe` is not a decline: the launch call
keeps waiting, so a declined prompt needs a person.

### Driving a VM over SSH

Windows' OpenSSH server works well for scripted VM tests, through
`scripts/vm/vm.sh` (Git Bash). Its remote default shell is `cmd`, which
rewrites quotes, `%` and `^` and cuts a line at 8191 characters, and an SSH
session has no desktop. `vm.sh` puts nothing typed on a command line: it
copies the script, its arguments as data and `scripts/vm/remote.ps1` to a
folder of their own under `C:\cw\vm` on the VM, and `remote.ps1` starts the
script with `powershell -File` (`pwsh` with `--pwsh`), so named parameters,
switches and the exit code behave as on a local command line.

Once, set up an SSH key that the VM accepts for an administrator account,
the account's automatic sign-in (for desktop jobs), and a host
alias in `~/.ssh/config`. A VM on Hyper-V's Default Switch answers to
`<computer name>.mshome.net` whatever address it gets, and `HostKeyAlias`
keeps its host key under one name. `COMPASS_VM` names another alias.

```
Host compass-vm
    HostName <computer name>.mshome.net
    User <administrator>
    IdentityFile ~/.ssh/id_ed25519
    IdentitiesOnly yes
    HostKeyAlias compass-vm
```

```bash
scripts/vm/vm.sh status                # desktop user, execution policy, node, pwsh, git
scripts/vm/vm.sh run check.ps1 -Name 'a b'
scripts/vm/vm.sh run - <<'EOF'
Get-Service CompassIndexService
EOF
scripts/vm/vm.sh put target/release/compass.exe 'C:\cw'
scripts/vm/vm.sh job setup-1 --elevated 'C:\cw\src\scripts\setup-test.ps1' -Setup 'C:\cw\setup.exe' -Disposable
scripts/vm/vm.sh wait setup-1          # the log's last 40 lines, then the job's exit code
scripts/vm/vm.sh log setup-1
```

- `run` runs a script and waits for it, with its output on the SSH session
  and its exit code as `vm.sh`'s (255 is ssh's own failure; a code outside 0
  to 254, such as a crash's `0xC0000005`, is printed and returned as 1). It
  leaves nothing on the VM; a job's folder stays for `wait` and `log`.
  `C:\cw\vm` belongs to `vm.sh`: keep nothing of your own there. An
  administrator's SSH session runs with a full (High integrity) token, so the
  live NTFS test and service management work without a UAC prompt; a host
  started there also has `SeBackupPrivilege`, which reads past deny ACEs.
- `job` runs a script as a scheduled task, with its output in
  `C:\cw\vm\jobs\job-<name>\out.log`: in the SSH account's desktop session
  (the console, or a Hyper-V enhanced session), with a limited token (the
  default) or an elevated one (`--elevated`), or as SYSTEM in session 0
  (`--system`). It goes on without the SSH session, and a process it leaves
  running (a launcher, a host) does not hold it. A name is used once: pick a
  new one for each job.
- `wait <name> [seconds]` (540 by default) returns the job's exit code (as
  `run` does), 124
  when it is still running then (wait again), 125 when its task ended without
  a result (the scheduler's is shown), 143 when it was stopped. `stop` ends
  the job's script; processes the script started can outlive it.
- A script is a local file when one exists at that path, otherwise a path on
  the VM (`C:\...`). A local script is copied alone, as UTF-8 (`vm.sh` adds
  the BOM Windows PowerShell 5.1 needs), and cannot be named `remote.ps1`. A
  script that needs the files beside it or a Git checkout (`setup-test.ps1`,
  `upgrade-test.ps1`) runs by its path on the VM, from a copy of the
  repository there. `put` copies files and folders into a folder that exists
  on the VM; `get` copies one back.
- Copy the sources to a scratch folder on the VM rather than changing a
  checkout there.
- In Windows PowerShell 5.1, redirect cargo through
  `cmd /c "cargo ... > log.txt 2>&1"`: PowerShell's own redirection turns
  cargo's stderr into error records. `Diff` is an alias there
  (`Compare-Object`), not a diff program.
- Compare timings back to back, in the same session: the file cache changes
  them a lot.
- Keep credentials and addresses out of the repository.

## 7. Checking Linux

Every crate must keep building and passing its tests on Linux, the launcher
also without its window; CI's `linux` job
checks it (§3). A test only Windows can run is gated with `#[cfg(windows)]`
([coding standards](docs/CODING_STANDARDS.md#platform-boundaries)). In WSL, use a separate target directory so Linux and
Windows artifacts do not mix, and the Linux Rust toolchain rather than the
Windows `.tools` one:

```bash
cd /mnt/c/path/to/compass
CARGO_TARGET_DIR=target/linux cargo clippy --workspace --all-targets -- -D warnings
CARGO_TARGET_DIR=target/linux cargo test --workspace
```

The foreground host and the CLI run there too. Without `COMPASS_ROOTS` the host
indexes the home folder. Keep the data directory on Linux's own file system.

```bash
export COMPASS_ROOTS=$HOME/files COMPASS_DATA_DIR=/tmp/compass-dev
target/linux/debug/compass-service --foreground   # Ctrl+C stops it
target/linux/debug/compass report --kind any      # in another terminal
```

### The launcher on Linux

Its window needs GTK 3 and WebKitGTK 4.1 (`libwebkit2gtk-4.1-dev` on Debian and
Ubuntu, `webkit2gtk4.1-devel` on Fedora) and the feature `launcher`
([how it is built](docs/architecture/compass-ui-linux.md#building)). Build the page first
(`npm ci` and `npm run build` in `ui/`); `custom-protocol` puts it in the program.

```bash
cargo clippy -p compass-ui --features launcher --all-targets -- -D warnings
cargo test -p compass-ui --features launcher
cargo build -p compass-service && cargo build -p compass-ui --features launcher,custom-protocol
bash scripts/launcher-test.sh target/debug
target/debug/compass-ui --toggle    # shows the bar, or closes it; --quit ends it
```

`scripts/launcher-test.sh` starts the launcher and a foreground host in an X server and on a
session bus of their own, with a home folder of their own, so it touches neither the desktop
nor its settings: it searches, copies a path, opens a file and an app, toggles, closes,
presses the hotkey as an X11 session has it, uses the icon in the tray that
`scripts/launcher-test-tray.py` stands for, which starts late, is replaced and restarts, and quits. A second start gets its hotkey from
`scripts/launcher-test-portal.py`, which stands for the portal of a Wayland desktop. A third
checks at 160 % that the window fits the page, is centred and has hover styles, and that the bar
is translucent only while a stand-in for KWin says that it blurs. It needs `xvfb`, `openbox`,
`xdotool`, `xclip`, `xrdb`, `xprop`, `python3-gi` and, on Debian and Ubuntu, `gir1.2-gtk-3.0`.

What it cannot see needs a real session, by hand or on a VM: GNOME's hotkey, KDE's question
about its own, which program is in front after opening, the look of the window, and dragging.
A copy started from a terminal adds its shortcut to GNOME's settings like an installed one;
Delete on the hotkey's row in Settings removes it.

They meet on `$XDG_RUNTIME_DIR/compass.sock`. Without that variable, or to run
a second host beside the first, set `COMPASS_SOCKET` to the same absolute path
for the host and the CLI; a second host also needs a `COMPASS_DATA_DIR` of its
own ([IPC](docs/architecture/compass-service/ipc.md#linux-the-unix-socket)).

The `as_root_` tests follow a disk with fanotify. Run them in a throwaway container
rather than with `sudo`, from a target folder the container can read. It needs
`--privileged` and a temporary folder on ext4, XFS or btrfs: mount an image in the container
and set `TMPDIR` to it. The one in `narrow` needs the rights, but no disk.

```bash
cargo test -p compass-service --lib --no-run      # prints the binary's path
/box/<binary> --ignored as_root --test-threads=1  # in the container
```

CI runs them on ext4 and on a mounted btrfs subvolume. Run them with `--test-threads=1`: each follows the whole disk, so
one that writes a lot fills the queues of the others, which then report lost changes.

`scripts/service-test.sh --disposable [folder of the binaries]` installs the
service with its unit and its account, makes two more accounts and mounts small disks,
checks it all through the CLI and removes it. It changes the computer it runs on, so it refuses
without `--disposable`, and where Compass is installed. CI runs it on its runner,
whose large preinstalled tools it excludes from the index.
Elsewhere use a container that starts systemd (`--privileged --cgroupns private`),
with `dmsetup`, `e2fsprogs`, `xfsprogs`, `btrfs-progs` and `fscrypt` in it, on a kernel with fscrypt (WSL's has none). Run `mount --make-rshared /` before systemd:
in a container the service would not see disks mounted later otherwise.

`scripts/build-packages.sh` builds the `.deb` and the `.rpm` in `target/packages`, with
Docker: in an image of Debian 11, whose glibc is the oldest supported, the launcher in one of
Ubuntu 22.04, the oldest with WebKitGTK 4.1, and with a pinned nfpm.
`scripts/package-test.sh --disposable` then installs the one for the system it runs on as an
account with `sudo`, removes it, installs it again, upgrades it and purges it. The older version it
upgrades from, `0.0.1`, holds the same programs: it tries the order of the scripts, not an
older Compass. Like `service-test.sh` it changes the computer, so use a container that starts
systemd, with `sudo` in it. `scripts/package-launcher-test.sh`, in a container without systemd,
installs the package with what it recommends and runs `launcher-test.sh` on its launcher. A container of Debian forbids services to start: delete its
`/usr/sbin/policy-rc.d` first. No container shows SELinux: after a change to the unit or to
where files go, try the `.rpm` on a machine with Fedora too.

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
4. Document it in the [CLI reference](docs/CLI.md#filters) and its option table.

**A new IPC request**

1. Add the `Request` and `Reply` variants in `compass-service/src/protocol.rs`,
   handle them in `serve_client` (`serving.rs`), and add a test in
   `serving/tests.rs`, which runs over the pipe and over the socket.
2. Decide who may call it. Searches and status are open to whoever may connect
   (every local user; on Linux an account outside the group `compass` gets what it could see
   itself, so filter the answer by `Eyes`, `state/viewer.rs`); anything that
   changes state asks the platform first, as a rebuild does with `may_rebuild`
   (`client_is_administrator` on Windows, `SO_PEERCRED` on Linux). Never add
   file-content reads or command execution to this privileged surface.

**A new service management command or option**

1. Extend `ServiceCommand` and `parse_service_command` in
   `compass-service/src/launch.rs` (the CLI and `compass-service.exe --<action>`
   share it) and its tests.
2. Implement it in `windows/install.rs`.
3. Update the CLI's `after_help` text (a literal, so it does not pick up the
   change automatically) and the [management table](docs/INSTALLATION.md#configuration-and-management).

**Changing the setup program or what it calls**

1. The installation logic stays in `windows/install.rs`; the NSIS hooks
   (`crates/compass-ui/installer/hooks.nsh`) only call `compass-service.exe`
   (`--installer-prepare`, `--installer-setup`, `--installer-remove
   [--purge]`). A newer setup calls `--installer-prepare` on the installed,
   older binary, and the installed uninstaller runs its own hooks during a
   graphical upgrade, so keep these flags working across versions, including
   `--installer-prepare`'s exit codes (0 done, 2 no service, 3 failed; 1 means
   an installed copy older than the flag, and the hook falls back to `--stop`).
2. Build the setup with `scripts\build-installer.ps1` and check it on the VM
   ([§6](#testing-the-setup-program)): at least a silent install, an upgrade
   from the previous setup (build a second one with a higher version; CI's
   `upgrade-test.ps1` covers the latest release, silently and as the updater
   runs the setup, but not the pages), and an uninstall with and without
   "Delete the application data".
3. A Tauri upgrade can change the NSIS template the hooks rely on (the
   variables `$UpdateMode` and `$DeleteAppDataCheckboxState`, the reinstall
   page, `RunAsUser`, the shortcut's AppUserModelID): read the new template
   (`crates/tauri-bundler/src/bundle/windows/nsis/installer.nsi` at the CLI's
   tag) and repeat the VM check.

**Releasing a version**

1. Raise `version` in `[workspace.package]` (the root `Cargo.toml`); the
   launcher's `tauri.conf.json` takes it from there.
2. Merge, then tag `main` with `v<version>` and push the tag. The `Release`
   workflow refuses a tag that is not `v` followed by a semantic version
   without build metadata, or that names a version other than `Cargo.toml`'s,
   before anything is built or signed. It runs `upgrade-test.ps1 -RequireNewer`
   from the latest published release, which refuses a version that is not
   higher than that release's (the setup would downgrade, and installed copies
   would be offered nothing), and `setup-test.ps1` on the new setup. It signs the
   Linux packages with the updater key (`tauri signer sign`), writes `latest.json`,
   checks it against the public key built into the launcher,
   checks that the release it upgraded is still the latest, and publishes the
   setup, signature, feed and the Linux packages, which a job before it built and
   tested, as a GitHub Release. Release runs are serialized:
   a tag pushed during another release's run waits for it, and a third one
   pushed meanwhile cancels the waiting one. Run a cancelled one again only if
   its version is still higher than the latest release; otherwise release a
   higher version instead. A version with a
   prerelease identifier (`1.1.0-beta.1`) becomes a pre-release, which installed
   copies are never offered.
3. Installed copies find the release through
   `releases/latest/download/latest.json`, so the repository has to be
   public, and the release must not be deleted or turned into a draft while
   copies may still be downloading its setup.

**The updater key** (issue #88)

- The public key is `plugins.updater.pubkey` in
  `crates/compass-ui/tauri.conf.json`, built into every launcher; each
  installed copy accepts only updates signed with the matching private key.
  Never change it: copies already installed could no longer be updated.
- The private key and its password exist only as the repository secrets
  `TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`, used
  only by the `Release` workflow, and in the maintainer's offline backup.
  Never commit it, print it in a log, or use it for a test build.
- A test of an upgrade through the updater uses its own key: generate one
  with `ui\node_modules\.bin\tauri signer generate -w <file outside the
  repository>`, and build both setups with it (`-UpdaterArtifacts`, the key
  in `TAURI_SIGNING_PRIVATE_KEY`, its password in
  `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`, and `-Config <file>` with
  `{"plugins":{"updater":{"pubkey":"<the test key's .pub>",
  "dangerousInsecureTransportProtocol":true}}}` for a feed served over
  HTTP). Write the feed with `scripts\update-feed.ps1 -BaseUrl
  http://localhost:<port>`, serve it and `v<version>\<setup>` from a folder,
  and start the older launcher with `COMPASS_UPDATE_FEED` naming it
  ([§6](#testing-an-update-through-the-launcher)).
- For the Linux packages, the same configuration goes in the variable `TAURI_CONFIG` of the
  `cargo build` in `scripts/build-packages.sh`. Sign each one with
  `ui/node_modules/.bin/tauri signer sign --app-version <version> <package>` and the test key in
  the same two variables. `-Packages <folder>` adds them to the feed.

**Changing the `Status` or search JSON**

These are printed to users and parsed by scripts. Update the [CLI reference tables](docs/CLI.md#output-and-exit-codes)
alongside the change. Missing optional fields deserialize as `None` (or a
`#[serde(default)]` value, as `indexing` and `conditions` do), so additions are
compatible.

**Changing what the launcher's Rust sends to its page, or reads from it**

The payload types are generated into `ui/src/bindings.ts` from the Rust types
([between page and Rust](docs/architecture/compass-ui.md#between-page-and-rust)).

1. Change the Rust type, then regenerate the file on Windows and commit it:

   ```powershell
   $env:UPDATE_BINDINGS = "1"; cargo test -p compass-ui bindings; Remove-Item Env:UPDATE_BINDINGS
   ```

   Without the variable, `cargo test -p compass-ui` fails while the committed
   file differs. The test is Windows-only (the shell's types are), so on
   Linux the filter passes with no test run.
2. A new payload type goes into `bindings.rs`'s list (the shell's into
   `shell::payload_declarations`), with `#[cfg_attr(test, derive(ts_rs::TS))]`.
3. A field Serde omits needs `#[serde(default)]` beside its
   `skip_serializing_if` (or `#[ts(optional)]` on an `Option`), and a custom
   serializer or a `#[ts(...)]` override needs a test of its JSON in the
   module's tests: the generator only reads the Serde attributes it knows.
4. Run the page's checks (`npm run build`, `node scripts/check-search.ts`,
   `node scripts/check-settings.ts`, `node scripts/check-surface.ts`,
   `node scripts/check-index.ts`).

**A new condition (something the service, CLI or launcher reports)**

1. Give it a severity by what the reader can do about it (ARCHITECTURE.md
   §5.1) and a new lowercase dotted code in `compass_core::condition::code`,
   added to `code::ALL`. Never reuse a code for another meaning.
2. Add its row to the table in ARCHITECTURE.md §5.1 (a test fails until every
   code is there).
3. Decide whether it makes the index incomplete: warning and above do, except
   the store's (`store.` codes); info never does. Decide how it clears.
4. Nothing may parse the message: a client that needs to branch uses the code.

**Changing the SQLite schema**

Raise `SCHEMA_VERSION` in `compass-core` (and the `PRAGMA user_version` in the
table-creation script beside it). The store is a startup cache: an older
schema is discarded and rebuilt by the next full scan, and a file that is
corrupt or from a newer version is set aside as `index.db.bad`, so no
migration is needed, but cover the replacement in a test.

**Changing journal replay, persistence, the index's file-ID operations or what an index contains**

A healthy volume is never rescanned, so a replay error would stay unnoticed.
The file-ID operations of `SearchIndex` (`index/files.rs`: `add_name`, `set_name`,
`remove_name`, `place_file`, `insert_identified`, `add_names`,
`clear_records_under` and the rest of
[Files known by ID](docs/architecture/compass-core.md#files-known-by-id)) are the namespace journal replay runs on, so a change to them is a
change to replay.

1. After a change to journal replay, persistence or those operations, compare a resumed index
   with a rebuilt one on a real NTFS volume: change files while the service is
   stopped, start it, list the index (all paths, files over 1 MiB, files
   modified this month), run `compass index rebuild` and list again. The
   listings must be identical. `live_resume` and `live_hard_links` (§5)
   cover part of this on the temporary directory's volume.
2. If a change makes an index saved by the old version unfit to continue from,
   and the schema does not change, raise `RESUME_FORMAT` in
   `compass-service/src/scanner.rs`. A start then scans instead of
   resuming.

**A new crate, top-level path or file read from outside a crate**

CI selects its jobs from the changed paths ([§3](#what-ci-runs)), and a path
no rule in `.github/ci/changes.mjs` knows runs everything.

1. A new crate under `crates/` needs nothing: its sources select it and its
   dependents. Add it to `WORKSPACE` in `changes.test.mjs`, which fails until
   the fixture matches the real graph.
2. A new top-level file or directory needs a rule in `RULES`, or every pull
   request touching it runs the full CI.
3. A file a crate embeds or a test reads from outside the crate's directory
   (as `compass-core` reads `docs/ARCHITECTURE.md`) needs a rule that selects
   the crate. The tests catch an `include_str!` or `include_bytes!` without
   one; a file read at run time they do not.
4. Run `node --test .github/ci/changes.test.mjs`, with a case for the new
   rule.

**Win32 FFI**

Prefer `windows-sys` definitions. Where a constant has to be written by hand,
check it against the Windows SDK headers and pin the value in a unit test.
For example, `fsctl_codes_match_the_windows_sdk` exists because a wrong
transfer-method bit made `FSCTL_QUERY_USN_JOURNAL` fail with Win32 error 1,
which silently pushed the service onto its slower fallback.

## 9. Conventions

Coding conventions (formatting, errors, `unsafe`, platform boundaries, lock
order, tests, comments) are in
[CODING_STANDARDS.md](docs/CODING_STANDARDS.md); the invariants of the index,
the journal and the pipe are in [ARCHITECTURE.md](docs/ARCHITECTURE.md) and `docs/architecture/`. When
behaviour or structure changes, update ARCHITECTURE.md or the crate document
under `docs/architecture/`, the affected [user documentation](README.md#documentation)
and, if a rule for agents changes, [AGENTS.md](AGENTS.md) in the same pull request.

## 10. Troubleshooting

| Symptom | Meaning and fix |
| --- | --- |
| `An Application Control policy has blocked this file` / OS error **4551** | A machine policy blocks running freshly built binaries (build scripts, proc-macro DLLs, tests). It is not a compiler error, and reinstalling Rust does not help. Note which file was blocked; have the policy changed by whoever owns it, or build where it allows local binaries. Do not disable security settings to get past it. |
| Win32 error **5** opening `\\.\C:`, or "administrator rights are required" managing the service | The terminal is not elevated. Raw volume access and SCM changes need a real administrator token. `fsutil usn queryjournal C:` working does not prove the raw handle can be opened. |
| Win32 error **1** from an `FSCTL_*` call | NTFS did not recognize the control code; check it against the SDK (§8). |
| `64-bit mode not compiled in` / `Invalid bfd target` | A 32-bit MinGW is first on `PATH`; put `.tools\mingw64\bin` first. |
| CLI exit code **3** | Not an error: the index is incomplete (scan in progress, or an unresolved warning), so results may be missing entries. `compass status` lists why, each condition with a severity and a code ([ARCHITECTURE.md §5.1](docs/ARCHITECTURE.md#51-conditions)). |
| The service stops with a service-specific exit code **1** to **4** | Its last `FATAL` line in `service.log` has the cause (on Linux look at `systemctl status compass` first: a start can fail before the log is open): 1 `host.failed` (any other), 2 `host.data_directory` (the data directory cannot be created or protected), 3 `host.configuration` (`config.json` unreadable or invalid), 4 `host.pipe` (the pipe, or the socket on Linux, cannot be served, for example another process owns the name). |
| `compass status` warns about the cached index, or searches return nothing right after a start | The pipe answers before the cache is loaded; results are flagged incomplete (exit code 3) until the load finishes and, after a restart, the journal replay catches up. |
| CLI cannot connect to a foreground host | The CLI and the host must use the same `COMPASS_PIPE_NAME` (on Linux the same `COMPASS_SOCKET`, or the same `XDG_RUNTIME_DIR`). |
| "cannot find the path specified" for a pipe name set in Git Bash | Git Bash rewrote the `\\.\pipe\...` value; set `COMPASS_PIPE_NAME` from PowerShell. |
| `Ã`, `Â` or `â€` in a source file or document | The file was re-encoded (for example by PowerShell 5.1). Restore it from git and edit it as UTF-8; in Rust literals, write non-ASCII characters as `\u{...}`. |
