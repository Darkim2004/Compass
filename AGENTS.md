# Compass: instructions for coding agents

Compass is a Rust file finder for Windows and Linux: an indexing service (NTFS
MFT, USN journal and named pipe; fanotify and a Unix socket), the `compass`
CLI, and a Tauri launcher. Correct incremental updates and performance are
central requirements; content search is a future goal.

This file holds what an agent must know before touching the code. The
details live elsewhere, each in one place:

| Document | Authoritative for |
| --- | --- |
| [README.md](README.md) | Project overview and first steps. |
| [CLI reference](docs/CLI.md), [installation guide](docs/INSTALLATION.md), [launcher guide](docs/LAUNCHER.md) | User-visible behaviour, including CLI options and exit codes, service configuration and launcher settings. |
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | The design overview: how the crates fit, lifecycles, conditions, threads, security, known limits. |
| [docs/architecture/](docs/architecture/) | One document per crate, and per subsystem of the service: data structures, invariants, module responsibilities, the reasons behind the code. |
| [docs/architecture/decisions.md](docs/architecture/decisions.md) | What the user decided, in full, for what is only summed up here. |
| [docs/CODING_STANDARDS.md](docs/CODING_STANDARDS.md) | Coding conventions for Rust, TypeScript, tests and comments. |
| [DEVELOPMENT.md](DEVELOPMENT.md) | Toolchain, builds, tests, CI, change checklists, troubleshooting. |
| [CONTRIBUTING.md](CONTRIBUTING.md) | Issues, branches, commits, pull requests. |
| [docs/BENCHMARKS.md](docs/BENCHMARKS.md) | Measurements and how they were taken. |
| [GitHub issues](https://github.com/Darkim2004/Compass/issues) | Planned work, known bugs and limitations (project "Compass' features"). |

## Before changing code

- Read the code you will change and the document for it under
  `docs/architecture/` (the code carries almost no comments; the reasons are
  there). Do not assume a planned feature exists; check the code and the issue.
- Look for an existing pattern, helper or module that already does the job,
  and follow it ([coding standards](docs/CODING_STANDARDS.md)).
- For work on an issue, read the issue and its comments; it may record
  decisions and a plan.
- Ask the user when a decision is theirs (behaviour, ranking, scope, a
  trade-off with no clear default). Several rules below, and all of
  [decisions.md](docs/architecture/decisions.md), are recorded user decisions: do not reverse them on
  your own.

## Invariants to preserve

Each has a fuller explanation in ARCHITECTURE.md or the crate's document
under `docs/architecture/`; read it before changing the area. Where a rule links to
[decisions.md](docs/architecture/decisions.md), the whole decision is there, exceptions included.

**Crate boundaries.** `compass-core` has no Windows API. Every crate
builds and tests on Linux without WebKitGTK; the launcher's window needs the feature
`launcher` there (`cfg(window)`). Windows code is `cfg(windows)` with
non-Windows stubs; in the service and the launcher it stays in `windows/`, and
Linux's own code in `linux/`, which the portable modules reach through `crate::platform`.
The launcher's application catalog is unknown to the index, the service and the CLI.

**Search matching and path identity**
([path identity](docs/architecture/compass-core.md#path-identity),
[the search index](docs/architecture/compass-core.md#searchindex-indexrs-postingsrs)).
- Every case-insensitive match folds with `fold`, the folding behind the
  trigram index, wildcards included; candidates are always verified.
- Path identity is a rule (`PathRule`), whatever the search's case
  sensitivity: on Windows `\` equals `/` and case is folded; elsewhere paths
  are compared byte for byte, `/` being the only separator. An index and its
  store share one rule. Names are still found in any case.
- Unknown metadata is `None`, never zero, and fails metadata filters.
- `SearchRequest`/`Response` are a contract shared by CLI and service; new
  fields default to "no change". Preserve the behaviour and exit codes
  documented in the [CLI reference](docs/CLI.md).
- What a typed value means is decided once, in `compass_core::input`, for the
  CLI and the launcher alike, never in one client. A category and explicit
  extensions intersect, and an empty intersection sends no request (exit 1),
  never `extensions: []` ([defaults of the CLI](docs/architecture/decisions.md#what-a-typed-value-means)).
- Ranking: all weights are constants at the top of `rank.rs`; the top `limit`
  is exact; match class dominates. Keep the differential ranking test passing.
  Which bonuses there are and how ties go is [decided](docs/architecture/decisions.md#ranking).
- [Several words](docs/architecture/decisions.md#several-words): each matches on its own, in any order,
  literally or within its own typo budget as a prefix at a word start. Typo
  semantics are not narrowed for speed and no word-start index is added, though
  a typo in every word may walk every name.

**The index as each volume's namespace**
([the search index](docs/architecture/compass-core.md#searchindex-indexrs-postingsrs)). Read
[Files known by ID](docs/architecture/compass-core.md#files-known-by-id)
before changing `index/files.rs`.
Its operations are what journal replay runs on, so changing them changes
replay.

**Indexing and journal replay**
([§4](docs/ARCHITECTURE.md#4-lifecycles)). Before changing units, watches, drives, scans or
what a save keeps, read the decisions on [volumes and drives](docs/architecture/decisions.md#volumes-and-drives) and on
[Linux](docs/architecture/decisions.md#linux).
- Nothing rescans a healthy index, so replay must be right. After any change
  to replay, persistence or the file-ID operations, compare a resumed index
  with a rebuilt one on a real volume
  ([checklist](DEVELOPMENT.md#8-checklists-for-common-changes)).
- A walk opens every directory below its root relative to the root's handle
  with `OBJ_DONT_REPARSE` (on Linux `openat2` with `RESOLVE_NO_SYMLINKS`, and
  each entry is read on the handle that lists it, issue #219), never by path,
  except on a Windows root written as a share (issue #120): a path is resolved again at each open, and a link put there
  since would be followed. An ordinary directory that replaced the listed one
  is listed (user decision 2026-12-21).
- An indexed name is read by its path only through `compass_windows::verbatim`
  (issue #212): Windows drops the dots and spaces an ordinary path's names end
  in and takes `nul` for a device, so it finds no file, or another one.
- A name need not be Unicode (issue #223,
  [its text](docs/architecture/compass-core.md#names-that-are-not-unicode-nativers)):
  inside Compass every indexed path and name is *text*, exact and reversible. What the
  system gives becomes text at that call (`compass_core::native`), what it takes is made
  native in that call (`verbatim`, `native::path`), and the result is never kept. Compass's own
  files stay native. People see U+FFFD (`native::shown`, `shown` in `ui/src/paths.ts`), in
  the CLI's plain output too; `--json` keeps the text (user decisions 2026-12-25).
- Where a moved directory came from comes from the rename's old-name record,
  never from its ID. USN timestamps are never file times, and an indexed
  entry's attributes come from the same read as its size and times, never
  from a record. Only journal read
  failures force a rescan, of that volume. Vanished files are silent removals.
- Recovery is per volume (issue #93): each volume resumes, fails and is
  rescanned on its own, and a scan of some volumes keeps the others as they
  are, journals included.
- Hard links: every name is kept; an unknown name without a rename record is
  an added name, not a move.
- [Missing journals](docs/architecture/decisions.md#missing-journals): a scan creates a journal only when its
  query fails with exactly `ERROR_JOURNAL_NOT_ACTIVE`, unless `config.json` says
  `create_journals: false`, and only when every root of the unit is the volume's own
  folder. The volume is the one the polls saw on the letter, opened by its GUID and
  checked by serial on the same handle (fixed, NTFS, writable), never through a letter.
  An active journal is never changed.
- [Roots that are links](docs/architecture/decisions.md#roots-that-are-links): a listed root that is a junction,
  a symbolic link or a mounted folder, or lies under one, is a unit of its own, walked
  without file IDs and never resumed. A file ID never enters the tree of a volume it
  does not come from. A path belongs to the innermost unit (`unit_of`), a unit is read
  only through its own scope (`UnitScope`), and what changes at or above a nested root
  has that root scanned again (`unsettled_by`).
- [Watched roots](docs/architecture/decisions.md#watched-roots): what a watch lost, or its end, stays in the root's
  record in `WatchSet`, which outlives the watch. Only a walk made while one watch
  stayed whole and quiet, from before the walk until the scan is published, settles it.
- [Whole disks on Linux](docs/architecture/decisions.md#whole-disks-on-linux): in the service, one fanotify mark follows an
  ext4, XFS or btrfs file system, no others, since a file handle that another one calls
  stale would lose a change in silence. Such a disk has no periodic walk to repair it: an
  overflow has it walked, a mark that went with its disk ends the watch, and an event that
  cannot be read is an error. The unit never gets a call that mounts.
- [Encrypted folders on Linux](docs/architecture/decisions.md#encrypted-folders-on-linux): what is in a locked fscrypt
  folder is not indexed, and leaves the index within seconds of locking; "partly removed"
  is locked. No event tells of either: the 5 s round asks for the keys, and so does each
  batch of changes once it was read, never before. Events below a locked folder are
  dropped, whatever name they carry, and it gets no inotify watch, which would keep the
  kernel from locking it.
- btrfs snapshots ([mounts](docs/architecture/compass-service/mounts.md#btrfs-snapshots),
  user decision 2026-12-22): what is mounted or listed is indexed, a snapshot too; a
  snapshot below a root and not mounted is left out; an ordinary subvolume is indexed.
- [Watches on Linux elsewhere](docs/architecture/decisions.md#watches-on-linux-elsewhere): a path is sent only after every
  folder at or below it that the walk would enter has its inotify watch, added through the
  descriptor that then lists it, never by path. Watches and walks leave out the same
  things, and an unreadable mount table is an error. An overflow ends the watch. A
  root with too many folders is not watched in part. A folder that fails to be read is left out and retried.
- [The Linux service](docs/architecture/decisions.md#the-linux-service): without `roots`, one root per disk of the
  computer, chosen from the mount table; a mount that is not on a block device is never
  touched for it. Linux 5.10 is the oldest kernel. The unit grants only what the code
  uses, and nothing that hides or replaces a folder; check that it and
  `narrow.rs` both let through a new `ioctl` or privileged call. Where
  [a foreground host](docs/architecture/decisions.md#a-foreground-host-on-linux) keeps its files is decided too.
- [What no watch reports](docs/architecture/decisions.md#what-no-watch-reports): a forced dismount, and a watched
  folder renamed or moved. A watch pins its root where it can, checked after each drive poll and as a
  scan is published; a mismatch ends the watch. The pin is closed with the watch, before
  notify's `unwatch`.
- [What a start publishes](docs/architecture/decisions.md#what-a-start-publishes): only what it resumes. Resumed
  entries, at start or while running, stay hidden from search (`SearchIndex::hide`)
  until their own journal has caught up **and** the letter is checked again to hold the
  same volume; otherwise they are discarded unserved.
- [A volume is its fingerprint](docs/architecture/decisions.md#volume-identity), its GUID plus its serial, saved
  as verified and never taken from whatever is on the letter now. Only a positive
  mismatch acts; an identity that cannot be read says nothing, and nothing is forgotten
  or moved on it.
- [Drives that come and go](docs/architecture/decisions.md#drives-that-come-and-go): volumes are told apart by
  identity, not letter. A probe that fails says nothing, and a volume is gone only when
  missing twice in a row. Anything read through a letter is committed or published only
  when the letter positively holds the same volume (its own GUID). One exception: a unit
  `unverified` at start is scanned after 60 s even if no probe read its GUID, and that
  scan is published. What the store holds of a unit whose fate a probe has yet to tell is
  kept by every save (`Persistence::keep`), and no scan waits for it. A drive that could
  not be opened in two polls is `scan.drive_unreadable`, and nothing waiting on it counts
  as indexing. A dropped watch's signals are ignored.
- [Parked volumes](docs/architecture/decisions.md#parked-volumes): a departed drive that a start could resume is
  kept in a file of its own, never in memory or in `index.db`, and found by its
  fingerprint on any letter. Configured roots and exclusions never move to another
  letter. Every departure is taken in before any arrival.
- [Safe removal](docs/architecture/decisions.md#safe-removal): the callback of a device notification releases the
  root's watch and its own handle before it returns, and never vetoes. Until a probe
  tells what became of the drive, its unit is not read (`WatchSet::leaving`). A watch
  ends only through its root's cell (`retire`), and none is armed while one is closing.

**Conditions** ([§5.1](docs/ARCHITECTURE.md#51-conditions)).
- Everything the service, CLI or launcher reports as wrong or worth knowing
  is a `Condition`: a severity and a stable code from the table in §5.1. No
  client parses message text; it branches on severity, code, `complete` and
  `indexing`, which alone tells of a running scan. The service never sends `fatal`.
- A new code is an addition, with its row in that table; a code is never
  reused for another meaning.
- `complete` is derived from the conditions: not indexing, the last scan
  complete, and nothing of severity warning or above outstanding. Info never
  counts, and neither do the `store.` conditions (user decisions).
- A path with `scan.access_denied` is saved with the index as recovery
  state, restored when it is resumed, and retried on its own, an hour after
  it is first seen and then daily, with no full scan (user decision); it
  leaves `complete` false but does not stop a resume. Other gaps keep the
  15-minute check, which scans the volume they are on, and stop that
  volume's resume.
- Only reading a path again settles its conditions: a rescan at or above
  it, its removal, or a file's metadata. A directory's own entry settles
  nothing; a journal record about a denied directory has it rescanned.

**Persistence** ([the store](docs/architecture/compass-core.md#store-the-sqlite-cache)). The
store is a cache: old schemas are rebuilt, never migrated. A journal batch
commits entries, names, position and the renames under way there together
(issue #96). Entries and denied paths are stored only for units with a saved
journal position or kept as stored; watched-only units keep just their note
(issue #106). What a save keeps of a unit that is not read now is decided under
[what a start publishes](docs/architecture/decisions.md#what-a-start-publishes),
[drives that come and go](docs/architecture/decisions.md#drives-that-come-and-go) and
[parked volumes](docs/architecture/decisions.md#parked-volumes). Raise `SCHEMA_VERSION` for a
schema change and `RESUME_FORMAT` (`scanner.rs`) when a saved index becomes
unfit to resume from.

**Concurrency** ([§6](docs/ARCHITECTURE.md#6-threads-and-locking)). Lock
`State`, then the index (`IndexCell`), never the reverse. Build large
structures outside locks; never touch the file system while holding the
index lock. Long work checks the stop flag. A long ranked walk is split over
[helper threads](docs/architecture/decisions.md#helper-threads) that last one walk; a search never waits for
one, and the results stay exact.

**IPC and privileges** ([§7](docs/ARCHITECTURE.md#7-security-model)).
- On Windows every local account may search all indexed names and metadata (user
  decision). Rebuild and installation need administrator rights.
- **Never add content-read or command-execution operations to the pipe or the
  socket**, nor a new operation for the launcher.
- Keep the explicit pipe ACLs and first-instance protection; clients never
  get instance-creation rights and never call `SetNamedPipeHandleState`.
  The listener creates the next instance before releasing the current one.
- Every client request has a deadline; `request_with_timeout` is one total
  budget, and nothing is read or accepted past it. What the pipe and the socket
  share is written once (`exchange.rs`, `serving.rs`).
- On Linux ([the Unix socket](docs/architecture/compass-service/ipc.md#linux-the-unix-socket))
  the socket is 0600 for a foreground host and 0666 for the service, set before it listens.
  root and the members of `compass` see every indexed name; any other account only the names in folders it
  could list itself ([who sees what](docs/architecture/decisions.md#who-sees-what-on-linux)), and no reply may tell
  or count more: a new field or condition goes through `state/viewer.rs`, and what is not known of a
  folder hides it. Rebuild is for root, or a foreground host's own account.
  The client checks the account that listens before it sends anything.
  The service runs as `_compass`, never as root ([what that closes](docs/architecture/compass-service/host.md#the-service-on-linux)).
- One Linux host per socket: a lock on `<socket>.lock`, taken before the socket
  is touched and never deleted; only a socket nobody listens on is removed, and
  a host that stops leaves its own in place. Never fall back to `/tmp`.

**Installation** ([host lifecycle](docs/architecture/compass-service/host.md); read
[its decisions](docs/architecture/decisions.md#installation) before changing it).
- Two routes, one owner each: the setup program and `compass service install`. The
  installation logic stays in `install.rs`; the hooks only call `compass-service.exe`.
  A setup-owned installation refuses the other route. Keep `--stop` and the
  `--installer-*` flags working across versions.
- Per machine, always in `%ProgramFiles%\Compass`. Autostart is the launcher's own
  `HKCU` Run entry, never `HKLM`. Removal touches only loaded user hives, and only
  entries starting the removed executable.
- Upgrades and uninstall keep the data; purge also deletes `%ProgramData%\Compass` and
  the current account's launcher files, never other users'.
- [Linux packages](docs/architecture/decisions.md#linux-packages): a `.deb` and an `.rpm` with
  the same scripts. Only a first installation enables the service; nobody is added to `compass`,
  and it refuses names that another program has. Only a purge deletes data.

**Updates** ([the launcher's Rust modules](docs/architecture/compass-ui.md#rust-modules), `update.rs`; read
[their decisions](docs/architecture/decisions.md#updates) before changing them).
- The launcher updates itself, from Rust only, and installs only when the user chooses
  it, by running the setup in passive mode, never `quiet`. Only a copy the setup program
  owns is updated in place. The CLI installs nothing, and the service never touches the network.
- [On Linux](docs/architecture/decisions.md#updates-on-linux) the system's package manager installs
  the verified package, run with `pkexec`: nothing of ours runs as root for it or sees the password.
  The installed version, not the exit code, tells whether it worked.
- The updater public key in `tauri.conf.json` is permanent: never change it. The private
  key is the `Release` workflow's secret only. `requireSignedVersion` stays on and
  downgrades stay refused.
- Before replacing files the setup runs the installed copy's
  `compass-service --installer-prepare`, whose failure (3) stops it before a file is
  replaced. Keep the flag and its codes across versions.

**Launcher** ([the launcher](docs/architecture/compass-ui.md); read
[its decisions](docs/architecture/decisions.md#launcher) before changing what it shows or does).
- The payload types between Rust and the page are declared in Rust only and
  generated into `ui/src/bindings.ts`, which a Windows test checks; never
  edit it by hand (regenerate: DEVELOPMENT.md §8). ts-rs stays test-only.
- `ui/src/search.ts` is a pure state machine with no React, Tauri or DOM
  import; `store.ts` runs its effects. Behaviour changes go there, with a
  scenario in `ui/scripts/check-search.ts`.
- Capability `core:default` only, a CSP, one resident window that is never
  destroyed. Sizes are shared by `layout.rs`, `theme.css` and `App.tsx`.
- Catalog identity is an AUMID or a target plus arguments, never a name; a
  file row is dropped only when it verifiably is an app shown.
- [On Linux](docs/architecture/compass-ui-linux.md) ([decisions](docs/architecture/decisions.md#the-launcher-on-linux)):
  the hotkey is an entry in GNOME's own shortcuts, and what is there wins over the settings
  file. In another desktop's X11 session the file wins; other Wayland desktops assign the keys, and the file's hotkey is
  neither read nor written. The bar closes before a program is started, and each gets a systemd
  scope of its own. Files go to applications, never run. The [tray icon](docs/architecture/compass-ui-linux.md#the-tray-icon)
  is there only where the desktop has a tray; its absence is never reported.
  The bar is translucent only while KWin says that it blurs behind it (`blur.rs`).
  Memory is limited only in a cgroup of the launcher's own, and no longer once the bar is shown (`memory.rs`).
  Over a compositor the window stays [at its tallest](docs/architecture/compass-ui-linux.md#the-height):
  the blur and the clicks grow only with what the page reports as painted.
- What only the launcher knows: [initials](docs/architecture/decisions.md#initials), [opened items](docs/architecture/decisions.md#opened-items)
  and [Windows settings](docs/architecture/decisions.md#windows-settings). Their weights and lifts live in its
  merge, never in the service's score, and the service, the index and the CLI do not know
  them. Picks may cross match classes, uses may not (`USE_MAX < MIN_CLASS_GAP`). The
  remembered paths go in the request's `also`, which the service checks against the
  request. A Windows setting's ID reaches Windows only after a lookup in the list.
- [Flags typed in the bar](docs/architecture/decisions.md#flags-typed-in-the-bar) are read only by `query_syntax.rs` (its
  `FLAGS` table); the page never tokenizes, it chips what the parse returns and searches
  when the parse's key changes.
- [Calculations](docs/architecture/decisions.md#calculations-and-conversions) and [currencies](docs/architecture/decisions.md#currency-conversion): the
  answer comes from Rust with the parse (`answer.rs`); the page never computes it. Rates
  are the ECB's, downloaded by the launcher, never the service. New rates never re-parse
  on their own, and an Enter waiting for a parse that the switch asked for is dropped
  rather than sent to another action or row.
- [Christmas look](docs/architecture/decisions.md#christmas-look): decided in Rust (`season.rs`) from the local date.
  Nothing runs while the window is hidden, out of season or with the switch off, and
  decorations never change a shared size.
- [Errors](docs/architecture/decisions.md#errors-and-the-unreachable-service): a service that cannot be reached is the fatal
  screen, whatever is typed; the page decides by the condition's severity and code, never
  by message text. An invalid value or a failed search keeps the last valid query's rows,
  dimmed, with nothing selected. The state of the index is said on Settings'
  [Index status](docs/architecture/decisions.md#index-status) page only, never in the search or the footer.
- [Settings](docs/architecture/decisions.md#settings) are a view of the window. A page's edits are applied and saved
  once, when it is left or the window hides. Their state belongs to one thread
  (`compass-settings`) that the UI thread never waits for; `ui/src/settings.ts` is a pure
  machine like `search.ts`, with its scenarios in `ui/scripts/check-settings.ts`. What
  Settings reports is said inline on its row.
- [Dragging a result out](docs/architecture/decisions.md#dragging-a-result-out): Compass never deletes the source, also
  when a target expects it to. The OLE loop runs on a thread of its own (`drag.rs`),
  never on the UI thread. The launcher takes no drops.
- An item whose path Windows may take for another (a name ending in a dot or a
  space, a device name) is refused by Open, Open folder and the drag, never
  handed to the Shell (issue #245). A file below a folder ending in a space is
  refused only when the folder without the space exists, or that cannot be told
  (user decision 2026-12-23).
- [The window's keys](docs/architecture/decisions.md#the-windows-keys) are parsed and checked only in
  `settings/keys.rs` (Rust), and matched by the page by virtual key and modifiers.
- Shell icons and actions never block the rows or the UI thread.
- [The window's size and motion](docs/architecture/decisions.md#the-windows-size-and-motion): `resize.rs` holds `WM_SIZE` back
  from wry, so after a change there or a Tauri or wry upgrade, check it with
  `ui/scripts/window/resize.mjs`, and the fade with `opening.mjs`. Motion is CSS with
  exact values, no animation library; what is seen most often moves least, and reduced
  motion keeps only fades.

## Implementing, testing and validating

- Keep changes focused on the task. Bugs found along the way that can wait
  go to a GitHub issue rather than into the current change.
- A bug fix comes with a regression test. Follow
  [CODING_STANDARDS.md §4](docs/CODING_STANDARDS.md#4-testing-and-reliability).
- Unit tests are the module's `#[cfg(test)] mod tests`, always in a file of
  their own (the tests of `foo.rs` in `foo/tests.rs`), never inline in the
  source file, however short.
- Run the checks of [DEVELOPMENT.md §3](DEVELOPMENT.md#3-the-everyday-loop)
  that the change touches; all of them before declaring Rust work done, and
  the page checks for `ui/`. A documentation-only change needs no build.
- Performance work is measured before and after, back to back.
- Code explains itself through names and small functions; comments are
  only `// SAFETY:` on `unsafe`, the reason beside an `#[allow(...)]`, and,
  rarely, one short line of why where the code would otherwise look wrong
  (a workaround, an order that matters, an error ignored on purpose). No doc
  comments, no restating the code, no issue numbers. Design, invariants and
  rationale go to the crate's document under `docs/architecture/`
  ([CODING_STANDARDS.md §5](docs/CODING_STANDARDS.md#5-comments-and-documentation)).
- Update the relevant user documentation, ARCHITECTURE.md, the documents
  under `docs/architecture/` and this file in the same change when the
  behaviour, the design or a rule they describe changes.
- A user decision made or changed goes to [decisions.md](docs/architecture/decisions.md) in full, to its
  summary here if it has one, and to the subsystem's document, in the same change.
  Keep this file below 30,000 bytes: Codex reads the first 32 KB only.

Environment rules:

- **Never inject keystrokes** (`keybd_event`, `SendInput`, `SendKeys`) on the
  developer's desktop. Test hotkeys by hand or on the VM; drive the real
  window with `ui/scripts/window/` (DevTools, no keystrokes).
- Do not install the service on the development machine to run tests; use
  foreground mode, or the test VM, driven with `scripts/vm/vm.sh`
  ([DEVELOPMENT.md §6](DEVELOPMENT.md#driving-a-vm-over-ssh)). Ask the user
  whether the VM is available; never store credentials or addresses in the
  repository.
- Sandbox, UAC, firewall, script policy and Application Control fail
  differently: read the error ([troubleshooting](DEVELOPMENT.md#10-troubleshooting)).
  Never disable security settings, and do not work around a refused approval
  with another tool.
- Write source files with the editor tools, not shell heredocs or
  PowerShell 5.1's `Set-Content` (a heredoc ate backslashes; PowerShell
  wrote a BOM). Check edited files for `Ã`, `Â`, `â€`.

## Issues, commits and pull requests

Follow [CONTRIBUTING.md](CONTRIBUTING.md); the issue forms in
`.github/ISSUE_TEMPLATE/` and the pull request template are the formats.

- Issues: search open and closed ones first; use the template's label
  (`bug`, `enhancement`, `task`); add new ones to the project
  "Compass' features" with status Backlog. State facts, label guesses.
- Branches: `<kind>/<issue number>` (`fix/6`) from an up-to-date `main`;
  never commit to `main` directly.
- Commits: an imperative subject describing the change, with `(#n)` or a
  `Refs #n` line on every commit for an issue. No Conventional Commits
  prefixes.
- Pull requests: `Fixes #n` only when the whole issue is resolved, otherwise
  `Refs #n` and what is left. Under "How was it tested?" list only checks
  that actually ran.
- Write like an experienced engineer: concise, specific, no filler, no
  promotional tone, no personal data or local profile paths.

## Reporting back

End a task with a short summary: what changed (and why, when not obvious),
what was validated and how, and what is incomplete, unverified or assumed.
Report failures with their output; never claim a check that did not run.
List issues opened along the way. Do not narrate the process.
