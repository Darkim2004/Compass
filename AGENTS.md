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
guide describes the implementation inspected on 2026-11-11, not a claim that
every planned capability is complete. Update it when architecture changes.

## Current architecture

Cargo workspace, edition 2021, five crates:

| Component | Responsibilities |
| --- | --- |
| `compass-core` | Serializable records, query validation/matching, in-memory index, SQLite store. No Windows API dependencies. |
| `compass-windows` | Fixed-drive discovery, portable recursive scan, metadata collection, NTFS enumeration/journal APIs, notification wrapper. Windows code is gated with `cfg(windows)`. |
| `compass-service` | Windows SCM integration, foreground host, indexing worker, recovery, configuration, named-pipe client/server and installation. Non-Windows service functions currently return unsupported errors. |
| `compass-cli` | `compass` binary: Clap arguments, local query validation, IPC requests, path/JSON/NUL output and exit codes. It delegates management to the service crate. |
| `compass-ui` | `compass-ui` binary: the Tauri launcher shell (hidden resident window, hotkey, tray, settings). Tauri code and dependencies are `cfg(windows)`; frontend in `ui/`. No service access yet. |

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
  replay), `volume` (`VolumeTree`, one volume's handle on the files the
  search index knows by ID, and `index_snapshot`), `watch` (notify watcher and
  watch issues), `metadata`.

Unit tests live in each module's `#[cfg(test)] mod tests`. Shared fixtures are
in `test_support.rs` and `windows/test_support.rs`. `state`, `delta`, `scope`
and `persistence` have no Windows API dependencies, but they still sit under
`windows/` until a second platform needs them.

### Launcher (`compass-ui`, `ui/`)

Step 2 of `plan.md` (2026-11-14): the window shell only. The collapsed bar
exists; results and service access are Step 3.

- `crates/compass-ui/src/main.rs` picks `shell::run` on Windows and, elsewhere,
  prints that the launcher runs on Windows only. `shell.rs` (Windows only)
  holds the window, hotkey, tray, autostart and the commands `hide` and
  `appearance`. `settings.rs` (portable, no Tauri types) reads
  `%APPDATA%\Compass\ui-settings.json`. `ui/src/App.tsx`, `components/
  SearchBar.tsx` and `theme.css` are the page.
- Tauri dependencies are `cfg(windows)` only and `build.rs` runs `tauri_build`
  only for a Windows target. Keep it so: the workspace must still build and
  test on Linux without WebKitGTK.
- One resident window, created hidden, never destroyed: Alt+F4 is prevented
  and only hides; the process ends only through the tray's Quit. It hides on
  Esc (the page first clears a non-empty query, then calls `hide`), on focus
  loss and when "Open settings file" runs. The hotkey toggles. A second launch
  only shows it (single-instance plugin, registered first).
- The window is `resizable: true` in `tauri.conf.json` on purpose. An
  undecorated window that is not resizable kept an 8 px dialog frame (696x65
  window rect for a 680x56 client) where the Acrylic showed through untinted
  as a grey band. `set_fixed_size` sets equal minimum and maximum sizes so the
  edges cannot be dragged. Do not set `resizable: false` again.
- Hotkey: the setting, then `Win+Alt+Space`, then `Ctrl+Alt+Space`.
  `Win`/`Windows`/`Meta` are written `Super` for the parser. A fallback or a
  total failure is reported by a notification (and stderr); with no hotkey the
  tray is the way in. The tray tooltip names the active hotkey.
- Icons: `crates/compass-ui/icons-source.svg` is the app icon (exe, window;
  regenerate `icons/` from the repo root's `ui` folder with `npx tauri icon
  ../crates/compass-ui/icons-source.svg -o ../crates/compass-ui/icons`, then
  delete the `android`, `ios`, `Square*`, `StoreLogo` and `.icns` outputs).
  The tray has its own icon, `icons-tray-source.svg` (the dial alone, black
  inside, edge to edge, because Windows draws tray icons at its small-icon
  size, 16 px at 100 %, and the app icon's tile and margins left the compass
  about 10 px across). Export it with `npm run tray-icon` in `ui/`
  (`ui/scripts/render-icon.cjs`, resvg): it draws at 16 times each size and
  averages 16x16 blocks. Not `tauri icon`, nor resvg straight at 16 px: that
  rasteriser leans toward the bottom-right where an edge lies on the image
  border, and the 16 px rim came out lopsided (edge alpha 135 left and top,
  219 right and bottom). `tray_icon`
  (`shell.rs`) picks the one matching `SM_CXSMICON`. The search bar's icon is
  `ui/src/assets/compass.svg` (the dial without the tile).
- Settings live in the user profile and are written by the launcher, never by
  the service. A missing file is created with the defaults; a missing field
  takes its default, an invalid or unknown one is reported (and an invalid one
  takes its default); a file that is not a JSON object gives all defaults.
  Changes apply at the next start. `limit` is at most `MAX_LIMIT` (200): the
  result list is plain DOM, not virtualized, so a larger value becomes 200
  and is reported.
- Placement (`place`, `window_position` in `shell.rs`) keeps the window inside
  the work area of the monitor under the cursor: the top is 22 % down, or
  higher if the window plus an 8 px margin would cross the bottom, never above
  the top margin. `place` takes the logical height, so Step 3's expanded
  window (about 460 px; the work area at 1080p and 200 % is about 516) is
  raised rather than cut off; showing fewer rows when even that does not fit
  is Step 3's job.
- Autostart (HKCU Run through `tauri-plugin-autostart`, with `--hidden`) is
  synced only when the running executable is under `%ProgramFiles%` or
  `%LOCALAPPDATA%\Programs` (`settings::is_installed`), so a build run from
  `target` never registers itself. Packaging does not exist yet, so the
  setting has no effect today.
- Appearance: DWM Acrylic from Windows 11 build 22000; before that the page
  paints a solid surface (`no-backdrop` class). The page learns the theme and
  backdrop from the `appearance` command and the `compass://appearance`
  event, and refocuses on `compass://shown`.
- Security: capability `core:default` only, a CSP in `tauri.conf.json`, and no
  new operation on the service pipe. The privileged IPC surface stays as
  documented under "Host, IPC, and permissions"; Step 3 uses the existing
  search request as an ordinary client.
- Run it from the repository root, with the toolchain variables set as under
  "Environment lessons": `cd ui; npm ci` once, then
  `ui\node_modules\.bin\tauri dev` (starts Vite through `beforeDevCommand`) or
  `ui\node_modules\.bin\tauri build --no-bundle` (runs `npm run build`, embeds
  `ui/dist`, writes `target\release\compass-ui.exe`). The Tauri CLI must run
  from the root: from `ui/` it does not find `crates/compass-ui`. A plain
  `cargo build -p compass-ui` is a dev build that loads
  `http://localhost:1420` (Vite, `strictPort`), so Vite must be running.
  `cargo test --workspace` and Clippy now also compile Tauri (the first build
  takes about 2 minutes).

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
  Plain queries are case-insensitive filename substrings; fuzzy search is opt-in,
  and so is ranking (`SearchRequest::rank`, CLI `--rank`, off by default; the
  field is `#[serde(default)]`, so older clients and services interoperate).
  Without it, order and limit behave as before. `--rank --fuzzy` with a
  wildcard or `--exact` is still rejected by validation. Since 2026-11-14 the
  CLI's `--type` takes extensions (`--ext` is an alias) and `--kind` takes
  `file|dir|any`; the wire fields (`kind`, `extensions`) are unchanged.
- `SearchIndex` (`index.rs`) stores a tree of path components: 32-byte `Node`s
  (parent, name in a shared arena, record slot, child count, flags, and the ID
  of the file the component names) found through a hashbrown `HashTable`
  keyed by parent and folded name, plus 32-byte metadata `Slot`s,
  a 4-byte stem signature per slot, and delta-compressed trigram postings
  with skip points (`postings.rs`). Paths are rebuilt only for returned
  records, so `active_entries()` yields owned `Entry` values built on demand.
  A metadata refresh reuses its slot; removals prune nodes; compaction
  renumbers in place once garbage reaches the live count, or once name text
  left behind by renames is 1 MiB and half of all names (it no longer assumes
  a parent's number is lower than its children's, because a moved directory
  keeps its number). A full vector grows
  by an eighth, not by doubling (a scan trims the index, and doubling on the
  next insertion held 40 MiB of spare capacity). A returned path uses the
  latest spelling of ancestors known only as ancestors.
- **The index is also each volume's namespace.** `add_volume(root, root_file)`
  registers a volume, which has a table from file ID to one node of that
  file; a file with hard links has one node per name, linked in a ring
  through `Node::next_name`. The journal is followed in these nodes, not in a
  second copy of the names (the `VolumeTree` used to be that copy, and every
  indexed name was in memory twice). The operations are methods of
  `SearchIndex` (`add_name`, `set_name`, `remove_name`, `remove_file`,
  `file_path`, `place_file`, `insert_identified`, `add_names`,
  `for_each_name`, `clear_records_under`, ... ; read the comment on the `impl`
  block headed "Files known by ID"). Rules to keep:
  - a directory can be named as a parent before anything else is known about
    it; it is then a node without name or parent (`UNPLACED`, not in
    `children`) under which its children wait until its own name arrives or
    `place_file` gives its path;
  - a node that names a file stays for as long as the file is known, whether
    or not a record is indexed at its path (`is_spare`, `prune`,
    `remove_under`), so files outside the indexed scope cost one node each,
    and removing a path's records does not remove such nodes;
  - `set_name` is a directory's single name: the node moves and everything
    below it, records included, follows at once. Records cannot stay where no
    path leads, so a directory moved under a parent known only by ID, or given
    a non-Unicode name, drops the records below it immediately (`move_node`,
    `has_path`);
  - names are identified as paths are, without regard to case. If two files
    of one directory have names that differ only in case, the one noted last
    has the name and the other is reported by `take_displaced` (the tree then
    saves that file's names again). Path identity was already case-folded, so
    this adds no new limit.
- A search compiles its query once (`matcher.rs`) and checks candidates
  without allocating. Candidates come from the trigram postings wherever the
  query requires some text of three or more characters: substring and exact
  queries, the literal runs of a wildcard (`{a,b}` as a union), enough of a
  fuzzy query, or failing those the `--type` extensions. Cheap slot filters
  run before name matching. Fuzzy matching is OSA distance by Hyyro's
  bit-parallel algorithm (queries up to 64 characters), after the stored
  stem signature (length and character classes) has rejected most records.
  **Every case-insensitive match folds with `fold`**, the folding behind the
  trigram index, wildcards included (the pattern is folded, compiled
  case-sensitively and matched against the folded name). Keep it that way: a
  matcher that folds differently from the index makes the candidate filter
  drop real matches. Candidates are always verified by the matcher.
- **Ranked search (`rank.rs`, opt-in).** It does not stop at `limit`: each
  match is scored from its name, its slot and the names of its ancestors, and
  the best `limit` (exactly) are kept in a bounded heap; paths are rebuilt
  only for the entries returned. The ancestor walk that gives the depth
  (`SearchIndex::ancestor_names`, nearest first) also detects the Start Menu
  (`start menu` then `programs`) and the noisy folders by comparing
  consecutive folded ancestor names (the noisy ones include, since
  2026-11-14, `Windows\ServiceProfiles`, `Windows\SoftwareDistribution` and
  `Users\Default`, which hold copies of real shortcuts and programs),
  without building a path string, so a
  kept match has its final score. (Before 2026-11-14 the heap kept
  `limit * 4` scored without a path and the Start Menu bonus and noisy
  penalty were applied to those survivors only, which could drop a true top
  result: many equal `setup.exe` pushing a Start Menu shortcut out, or
  thousands of shallow `node_modules\...\index.js` hiding a deeper plain
  `index.html`.) A match is classified only as far as it could beat the worst
  one kept, and is not walked at all if it could not beat it even with the
  Start Menu bonus (applications only); pruning is exact. The walk's result
  is reused for consecutive matches with the same parent. A test-only
  reference (`path_terms_from_text`) reads the same facts from the path text
  and tests check the walk against it. The match class dominates (1000
  points each; all adjustments together stay below that, enforced by a const
  assert): exact,
  prefix, word start, one fuzzy edit, substring, two or more edits. **Exact
  name and exact stem are one tier** (`discord` finds `Discord.exe`); this
  was a user decision, with an exact-name bonus (40) smaller than the
  application bonus (60, `.exe`/`.lnk`/`.appref-ms`, plus 200 under
  `Start Menu\Programs`) so a Start Menu shortcut beats a folder of the same
  name. Also recency (up to 60) and penalties for depth, hidden/system
  attributes and noisy ancestors. Ties: shorter name, then shallower path
  (fewer components), then lower slot (index order); a user decision (it was
  shorter name, path text, slot), and all three are known without a path.
  **All weights live in one place, the constants at the top of `rank.rs`.**
  With `rank && fuzzy` the matcher is `NameMatcher::Tolerant`: contains the
  query OR stem within the edit budget (plain `--fuzzy` compares whole stems
  and would miss `disc` for `Discord`); its candidates are the union of the
  substring postings and the fuzzy shared-trigram candidates, or every record
  when the fuzzy query is too short for candidates; the stem signature still
  screens the fuzzy part. **A ranked query is fuzzy only from 3 characters**
  (`RANKED_FUZZY_MIN_CHARS`, `matcher.rs`); a shorter one is a plain
  substring, because one edit from one or two characters is nearly every
  short name (a user decision; better short-query ordering waits for frecency
  ranking). Plain `--fuzzy` without `--rank` has no minimum. Once the heap is
  full and its worst score is above the best a one-edit typo can reach
  (`BEST_TYPO_SCORE`), `Ranking::typos_can_enter` is false and
  `NameMatcher::distance_with` skips edit distances for names that do not
  contain the query (results unchanged). Plain `--fuzzy` keeps its order
  (distance, name, path). Worst case measured in `docs/BENCHMARKS.md`.
- The index's path identity currently replaces backslashes with `/` and folds
  case unconditionally. Search case sensitivity does NOT change this identity
  rule. This must change before supporting case-sensitive Linux filesystems or
  Windows directories containing distinct names differing only in case.
- `Store` uses bundled SQLite through `rusqlite`, schema version 3 guarded by
  `PRAGMA user_version`, in WAL mode with `synchronous = NORMAL`. Its
  `entries` table is keyed by `path_identity_key` (the same identity as the
  in-memory index), so subtree deletes are primary-key range scans via
  `descendant_key_range`. Beside it, `volumes` holds each volume's journal
  position, `names` every name of every file (what the index knows of the
  volume's files by ID), and `meta` notes such as whether the state may be
  resumed from. A full scan brings all of it up to date in one transaction
  with `Store::save_index(index, volumes, meta)`: the `entries` table is read
  once in key order and compared with the index record by record, so rows
  whose path is no longer indexed are deleted, rows that differ are
  rewritten, records the table lacks are inserted and the rest are left
  alone; each volume's names are merge-joined with the stored ones (both in
  file-ID order, which `SearchIndex::for_each_name` provides), and volumes and
  notes no longer given are removed. If more than 100,000 stored rows are
  stale it falls back to rewriting the table. `save_snapshot` and
  `save_entries` (the full rewrite from an iterator) remain for tests and
  `clear`. Each journal batch saves its entries, the
  names it changed and the position it reached in one transaction. The store
  is still a cache: older schemas are discarded and rebuilt by a scan, not
  migrated, and a file that is corrupt or from a newer version is set aside
  as `index.db.bad` (`store_fault`) rather than failing the start. Raise
  `RESUME_FORMAT` (`scanner.rs`) when a change to indexing makes an existing
  saved index unfit to continue from without a schema change.

### Indexing and request flow

1. CLI builds/validates a request, connects to the local pipe, and formats results.
2. Service starts the pipe and reports `Running` first, with an empty state
   that says the cached index is loading. The indexing worker then loads the
   persisted entries into `Arc<RwLock<State>>` (served as incomplete) and
   either resumes or scans. It resumes when the saved state is marked
   resumable, was saved for the same roots, exclusions and backend, and each
   volume's journal still continues from the saved position: the volume's
   saved names are added to the index already loaded from the same store
   (`saved_journals` is given the live index cell, and `VolumeTree::restore`
   calls `add_names`: the names find the nodes of the records' paths, and only
   files without a record need nodes of their own) and the journal is
   replayed from there, which also brings in what changed while no host was
   running. No enumeration, no walk; complete again in about 1.4 s
   for 510k entries. Anything else means
   a full scan, as does `compass index rebuild`.
3. A full scan in installed service mode attempts NTFS enumeration with
   file/parent references, publishes names before the metadata walk, then
   enriches size/timestamps. The early index (`index_snapshot`) holds every
   enumerated name as a file known by ID, plus a name-only record for each
   in-scope path. The final index is built by the metadata walk, which lists
   directories in batches (`FileIdBothDirectoryInfo`: names, metadata and
   file IDs, no per-file open) and inserts each entry with its file ID
   (`VolumeTree::index_walked`), so the walk gives the index every name it
   lists, hard links included. `adopt_names` then takes from the early index
   the names the walk did not reach (outside the roots, excluded,
   unlistable), files found under several names (hard links) are read once
   each by ID, because a directory's copy of
   a file's metadata is only refreshed in the directory the file was changed
   through, and MFT names the walk did not reach get their metadata
   individually. Before a scan the scanner drops the old journals
   (`journals.clear()` in `scanner_loop`): they refer to the index being
   replaced and would keep it in memory for the whole scan. USN timestamps
   describe journal events; never use them as file
   modification times. Querying the in-memory index does not stat each
   returned file.
4. The worker polls USN changes per volume (one enumeration/journal per volume,
   however many roots it holds) and applies ordered deltas (`Delta`: a removal
   discards earlier pending upserts beneath it) to the store, then the index.
   Each volume's whole namespace (ID → parent, name) lives in the search
   index itself; a `VolumeTree` is only a small handle on it (the index cell,
   the `VolumeId`, the root, and the set of files whose names changed since
   the last save). Paths are derived on demand and metadata sits in the
   record slots. Each `VolumeTree` method takes the index lock for itself,
   briefly, and reading the file system happens between calls, so searches go
   on during replay. Nodes
   stay mapped until a delete record, even if stat fails, so records beneath
   short-lived or renamed directories still resolve. Unknown ancestors are
   resolved with `OpenFileById`; failures are counted as a journal issue, not
   a rescan, and the count drops again when a later record places or deletes
   that file. Out-of-scope records are never stat-ed. A moved directory is
   rescanned at its destination, and its node moves in the index at once with
   its records, so `Delta` has a `moved` list (volume, file ID): when the
   delta is applied (`State::apply_delta`) the records under moved
   directories are dropped (`clear_records_under`), then removals and upserts
   are applied as before, and stale records never outlive the rescan. A
   directory moved out of the indexed scope has its records dropped at once
   (`VolumeTree::clear_records`). The store is still updated by path: the old
   path's range is deleted and the rescanned entries are upserted. Where a
   directory moved *from* comes from the
   rename's old-name record (old parent plus old name), never from looking up
   the directory's own ID, which would return its new path. Paths under
   `\$Extend\$Deleted` (files deleted while open) are never indexed. Only
   journal read failures force a rescan. Each poll drains up to 64 journal
   buffers (1 MiB each), committing per buffer together with the names the
   buffer changed and the position reached; repeated records for an unmoved
   file within one buffer share one metadata read.
5. Notifications cover only roots without an active journal (all roots in
   foreground mode); the watch set is re-synced after each full scan. Watcher
   overflow/errors request reconciliation. Every 15 minutes a full scan runs
   *if one is due*: some root is not followed through a journal, or something
   is outstanding that only a scan settles (`State::needs_reconciliation`).
   A healthy installed service therefore scans once, at its first start.
6. Foreground mode intentionally uses scan/watch rather than the privileged NTFS
   path. Its smoke test does not validate the NTFS service backend.

Completeness (`State::complete`) = last full scan complete, no scan in progress,
and no unresolved conditions. Per-path issues clear when that path is later
indexed or removed; category issues (`watch:`, `journal:`, `persist`, `cache`
while the cached index loads, `replay` while a resumed index catches up) clear
when their cause succeeds; a full scan reconciles all but watch issues. Files that vanish before they are read are silent removals, not
warnings. A failed store write leaves the live index updated and brings the
store up to date with it later (at most once a minute). `Status` reports two times:
`last_full_scan_unix` (set only when a full scan finishes) and
`last_update_unix` (any index change: full scan, partial NTFS publish, or
delta). They replaced `last_scan_unix`, which deltas also refreshed despite
its name.

Persistence stores entries by path, with each volume's file-ID graph and
journal position beside them (not merged with them), committed together with
the entries they describe; restarts resume from that. There is no
`usn-cursors.json` any more. Nothing rescans a healthy index, so journal
replay has to be right: when changing it, compare a resumed index with a
rebuilt one on a real volume (see "Build and validation"). Full scans and the
partial NTFS seed still rebuild the whole index, and a full scan compares the
whole store with it (writing only what differs); do not describe all updates
as constant-time. The partial NTFS seed of each volume is built outside the lock
and keeps every other volume's cached results until that volume is seeded.

`State` no longer holds the index by value: `State::search` is an
`IndexCell` (`Arc<RwLock<SearchIndex>>`, with `new_index_cell`, `read_index`,
`write_index`), reached through `State::index()` (a read guard) and
`State::index_cell()`; `State::active_entries` is gone. There are two locks:
the index lock is taken after the state's lock and never the other way round.
A finished full scan publishes the index its journals already refer to
(`FullScan::index`).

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
- **Every read and write of a request has a deadline (2026-11-14).** The
  client opens the pipe for overlapped I/O (`TimedPipe`, `client.rs`): an
  operation that makes no progress within the timeout is cancelled
  (`CancelIoEx`, then waited for, since the buffer must outlive it) and the
  request fails with "the Compass service did not reply within N s".
  `request` (the CLI) lets each operation stall up to 30 s (the reply comes
  after its whole search, and a total cap could cut a large listing short).
  `request_with_timeout` (the launcher, about 2 s) is one total deadline: the
  wait for a free instance and every read and write share what is left of
  it, so an old request holds the newest back by at most that (`Limit`;
  third review, 2026-11-14). Before, a
  service that accepted a connection and stopped replying held the client in
  a blocking read for ever (second review, point 1).
  `a_service_that_accepts_and_never_replies_times_out` covers it.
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
  - files keep every known name (`Link`s, which the index holds as one node
    per name, linked in a ring);
  - an unknown name without a rename record is an *additional* name, never
    a move;
  - `RENAME_OLD_NAME` is remembered so `RENAME_NEW_NAME` renames exactly
    that name;
  - `HARD_LINK_CHANGE` checks every known in-scope name against the disk,
    because NTFS may journal it under any of the file's names (as the
    Everything developer also reports);
  - every write refreshes all names, and `FILE_DELETE` removes all of them.

  Directories keep the single-name move logic. `live_hard_links_survive_journal_replay`
  (ignored, elevated) checks nine steps against the real journal. Since
  2026-11-11 the metadata walk registers every name it lists in the tree
  (it gets file IDs from the directory listing; since the tree was merged into
  the index it does so by inserting each entry with its ID) and reads each
  file with
  several names once by ID (about 37k reads, 1.1 s), which closed the gap
  where a second name went stale. What remains: a hard link whose other names
  are all outside the indexed roots is not recognized as one.
- **Sizes of files held open.** Scans take size and timestamps from
  directory listings, which NTFS refreshes at close. A file kept open while
  it grows shows its size at the last close until its close record arrives
  or a full scan runs, and healthy volumes are no longer rescanned. Reading
  such files individually would need to know which they are.
- Changes during a full scan are applied only when it finishes (about 10 s
  on the VM). Full scans are now rare (first start, rebuild, lost
  journal, changed configuration, something outstanding).
- A full scan no longer rewrites the whole store (it did, in 2.5 to 4.1 s
  for 510k entries): `Store::save_index` compares the table with
  the index and writes what differs (done after the plan of 2026-11-10, item
  11, second bullet). It still reads every stored row and
  looks each up in the index, and a first save, or one after more than
  100,000 rows went stale, writes everything. On the VM it took about 1 s
  when the store was up to date or 1,100 paths differed, and 2.2 s into an
  empty store.
- **Files under `\$Extend` reach the index through the journal only (found
  2026-11-11, open).** NTFS's own files there are in no directory listing,
  and a rebuild logged no names outside the listing, so a full scan does not
  index them. A journal record for one still resolves to a readable path, and
  replay indexes it. After a reboot,
  `C:\$Extend\$RmMetadata\$TxfLog\$TxfLog.blf` (written at shutdown) was the
  one path a resumed index had and a rebuilt one lacked. `awaits_deletion`
  (`journal.rs`) already leaves out `\$Extend\$Deleted`; applying it to all
  of `\$Extend` would make replay agree with a scan. Not done: it changes
  replay, and needs the resume-against-rebuild comparison across a reboot.
- **The pipe listener could leave a moment with no instance (fixed
  2026-11-14).** `pipe_server` (`server.rs`) used to hand a connected
  instance to its handler, or drop it when the client had already left,
  *before* creating the next one. If that instance closed first, the pipe
  name did not exist for a moment: a client connecting then failed with "The
  system cannot find the file specified" instead of waiting, and another
  process could create the name
  (`concurrent_clients_wait_for_a_free_instance_instead_of_failing` failed
  with that error once on 2026-11-11). Now the next instance is created
  before the current one is handed over or dropped; the first still has
  first-instance protection and its failure still stops the listener, and a
  failure to create a later one backs off and retries.
  `the_pipe_name_never_disappears_under_a_stream_of_short_requests` (8
  threads, each sending 150 `Status` requests plus 150 connect-and-leave
  clients) failed 10 of 10 runs against the old listener with exactly that
  error and passed 20 of 20 with the fix.
- Non-admin `compass service ...` fails with a raw "connect to Service Control
  Manager ... os error 5"; a hint to use an administrator terminal would help.
- Done (2026-11-11): file identity, hard links, parent relationships and the
  journal position are persisted and committed with the indexed changes;
  restarts resume from them; journal replacement, a killed process and a
  changed configuration were tested on the VM. Since the tree was merged into
  the index (later the same day) the file IDs and parent relationships are
  held there, and the store's schema, `RESUME_FORMAT` and the saved names are
  unchanged: an index saved by the previous version resumes (checked on the
  VM, 2026-11-12: resumed in 1.3 s and identical to a rebuild).
  Still open: volumes are
  identified by drive letter plus root file ID and journal ID, not by a
  volume serial or GUID; a journal that has discarded records (rather than
  been replaced) is handled by the same check but untested; ID reuse,
  disconnected drives and multiple volumes are untested; schema changes
  rebuild rather than migrate.
- Make readiness distinguish name coverage, metadata enrichment, update lag,
  and inaccessible scopes. Recovery should clear resolved transient conditions.
- **Memory (reduced 2026-11-09).** The index used to keep every path twice
  and every name three times (about 850 bytes per entry; the service sat at
  about 500 MiB private for 464k entries and peaked near 900 MiB during its
  first scan). Now the index is a component tree (see "Records, search, and
  persistence"), about 180 bytes per entry (the volume's namespace included); scans stream the MFT
  names and the metadata walk into the
  indexes being built; the store loads into and saves from the index without
  copying it. On the VM (510k entries, 2026-11-11, after the `VolumeTree` was
  merged into the index, item 12 of the 2026-11-10 plan: Everything's design
  of one structure keyed by file reference number): first scan 10.7 s with a
  203 MiB private peak, then about 109 MiB private idle, and 110 MiB after a
  resumed restart (which peaks at 164 MiB while the saved names are placed in
  the index). Before the merge it was 226 MiB peak and about 148 to 154 MiB
  idle. Every indexed name is now in memory once. What that costs is a node
  of 32 bytes instead of 24, a file-ID table per volume (2.5 MiB there), and a
  node for each file outside the indexed scope (which has no record).
  `MemoryReport::file_ids` reports the tables. Breakdown and history in
  `docs/BENCHMARKS.md`. Remaining
  ideas: smaller trigram postings, and less
  whole-index work under write locks (each partial publish and full scan
  still builds a new index while the old one is live).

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

2026-11-11, after the plan of 2026-11-10 (batch directory listing, compiled
query, WAL, cache faults, periodic scans only when due, resuming at restart):

- locally on Windows: `cargo test --workspace` (133 tests, plus 6 ignored
  live, memory or benchmark tests), formatting, Clippy and the release smoke
  test passed;
- on the VM (510k entries): the release tests, `live_ntfs`, `live_hard_links`
  and `live_resume` passed, and the installed service was measured before
  and after (`docs/BENCHMARKS.md`): full scan 22 to 40 s down to about 10 s,
  restart complete in 1.3 s without a scan, short fuzzy queries 52 ms down
  to 2 ms net of process start, idle private memory 196 MiB down to 155 MiB;
- **resume against rebuild**: after changes made while the service was
  stopped (creates, a deleted folder, a renamed folder, rewrites, a hard
  link), the resumed index showed every change, and its listing of all
  509,959 paths, of files over 1 MiB and of files modified this month was
  identical to the listing after `compass index rebuild`. Repeat this
  comparison after any change to journal replay or persistence: nothing
  else would notice a replay error on a healthy volume;
- a process killed while 4,000 files were being created resumed and had them
  all; a journal deleted while stopped, and an exclusion added to
  `config.json`, each made the service refuse to resume (the log says why)
  and scan;
- a corrupt `index.db` and one with a newer schema version were set aside
  as `index.db.bad` and rebuilt; a directory in the database's place was
  left alone and the `persist` warning cleared a minute after it was
  removed; a stop during the cached load returned in 0.2 s;
- over six hours with a healthy journal no periodic scan ran; `-wal` and
  `-shm` inherit the data directory's ACL.

Later the same day, same build (the VM's sources were compared with the
working tree by hash: identical):

- **a boot**: the VM was shut down and started hours later. The service
  started by itself, loaded the cache cold in 8.1 s, rebuilt the tree in
  1.2 s and was complete 9.6 s after its start with no scan;
- **resume against rebuild after that boot**: 89 minutes later the resumed
  listing (509,476 paths) and a rebuilt one differed only by changes made in
  the 35 s between them, and by one file under `\$Extend` (see "Development
  priorities");
- locally, formatting, Clippy and the 133 tests passed again, apart from one
  intermittent failure of a pipe test (also under "Development priorities";
  the cause was the gap in the pipe listener, fixed on 2026-11-14).

Not rerun that day: the standard-user checks, and `uninstall --purge` from
the installed CLI.

Later the same day, after the differential save (`Store::save_index`) and the
merge of the `VolumeTree` into the search index (items 11, second bullet, and
12 of the plan of 2026-11-10):

- locally on Windows, `cargo test --workspace` ran 155 tests (core 65,
  service 74, windows 16), plus 6 ignored live, memory or benchmark tests.
  New: nine tests in `index.rs` for files known by ID, nine in `lib.rs` for
  `save_index`, the rewritten tree tests in `volume.rs` (with
  `walked_entries_are_indexed_and_named_in_one_step`,
  `a_restored_tree_shares_the_nodes_of_the_records_already_loaded` and
  `renaming_a_node_many_times_does_not_grow_the_index_without_bound`) and two
  in `journal.rs` (`the_records_of_a_moved_directory_follow_it_and_are_indexed_afresh`,
  `a_directory_moved_where_no_path_leads_loses_its_records`). The ignored
  `live_memory_breakdown` now follows the new pipeline;
- on the VM (510k entries) the same evening, with the previous build
  installed first and measured back to back (`docs/BENCHMARKS.md`): the
  elevated tests `live_ntfs`, `live_hard_links`, `live_resume`,
  `live_memory_breakdown` and `scan_pipeline_memory_peak` passed; directory
  moves (rename, move under another parent, move out of and back into the
  scope, case-only rename) matched the disk; a resumed index and a rebuilt one
  gave identical listings of all paths, of large files and of recent files,
  and so did the previous build's store resumed by the new build (1.3 s). The
  release smoke test also passed locally on 2026-11-12. Memory: idle 148 to
  154 MiB down to 109 to 110 MiB, first-scan peak 226 down to 203 MiB;
  a full scan over an up-to-date store saves in about 1 s instead of 2.5 to
  4.1 s; restart 1.33 s up to 1.44 s; searches unchanged.
- **not repeated on this build:** a real shutdown and boot (cold cache, and the
  `\$Extend` difference), the corrupt or newer `index.db` cases, hours without
  a periodic scan, and the standard-user checks.

2026-11-14, after exact ranked search (ancestor walk, tie-break and 3-character
ranked fuzzy minimum) and the pipe listener fix:

- locally on Windows: `cargo test --workspace` ran core 83 (plus 1 ignored),
  service 76 (plus 4 ignored) and windows 16 (plus 1 ignored) tests;
  formatting and `cargo clippy --workspace --all-targets -- -D warnings` were
  clean. New in `index.rs`:
  `a_start_menu_application_outranks_a_flood_of_shallower_equal_ones`,
  `a_flood_of_noisy_matches_does_not_hide_the_best_plain_one`,
  `ties_go_to_the_shallower_path_then_the_index_order_not_the_path_text`,
  `ranked_fuzzy_starts_at_three_characters` and the differential
  `ranked_results_equal_a_full_score_and_sort_of_every_match` (random corpora
  of 600 records over 8 seeds, limits 1, 3, 10 and 50, fuzzy on and off,
  compared with the unbounded ranking truncated; it also checks the ancestor
  walk against the path-text reference for every record). In `rank.rs`:
  `ancestors_give_the_depth_the_start_menu_and_the_noise`, and the bounded
  against unbounded heap test now covers limits 1, 10, 37 and 300. In
  `server.rs`: `the_pipe_name_never_disappears_under_a_stream_of_short_requests`;
- the one-million-entry benchmark (`docs/BENCHMARKS.md`) shows the cost of
  ranking unchanged (p95 56 to 68 ms for the short ranked fuzzy queries, scan
  baseline 22 ms) while results are exact;
- on the VM (510k entries) the installed service was upgraded in place to
  this build (resumed in 1.45 s, no scan) and the new
  `crates/compass-service/examples/typing_bench.rs` replayed typing traces
  keystroke by keystroke: p50 21 ms and p95 31 ms per search through the pipe,
  the pipe adding about 0.5 ms to the core search. Queries under 11
  characters visit every record (no trigram candidates for 1–2 characters or
  for fuzzy queries that short). Numbers and ranking observations in
  `docs/BENCHMARKS.md`;
- later the same day, after the CLI rename (`--type` takes extensions,
  `--kind` the kind) and three more noisy folders: formatting, Clippy,
  `cargo test --workspace` (now also 3 CLI tests in `compass-cli`) and the
  release smoke test passed locally. Not rerun on the VM.

2026-11-14, Step 2 of `plan.md` (Tauri shell, `compass-ui` and `ui/`), on the
development machine (Windows 11, 1920x1080 at 100 %):

- formatting, `cargo clippy --workspace --all-targets -- -D warnings` and
  `cargo test --workspace` passed (`compass-ui` adds 5 tests: settings
  parsing, defaults file creation, hotkey normalization and fallbacks, the
  install-location check); `npm run build` (tsc and Vite) and
  `tauri build --no-bundle` (release exe 6.7 MB) passed;
- by hand: the window appears centred, 22 % from the top, with rounded
  corners and a shadow, and the Acrylic shows over the wallpaper in the release
  build; Alt+Space shows and focuses it, typing works, Esc clears then hides,
  Alt+Space toggles it off; the release build created no login entry;
- **not verified:** the tray menu, the notification for a taken hotkey
  (Alt+Space was free), multi-monitor and DPI placement, the light theme, the
  Windows 10 fallback, and the memory of the WebView2 process tree (Step 3
  measures it);
- open: the first character typed within about 0.1 to 0.4 s of the hotkey, on
  the first show after launch, was lost once (not diagnosed; probably WebView2
  keyboard focus arriving after the window's); with the GNU linker, `.rsrc
  merge failure: multiple non-default manifests` is a warning only. The accent-coloured
  border Windows drew around the active window (when accent colour on title
  bars and borders is on) was removed the same day: `remove_border` sets
  `DWMWA_BORDER_COLOR` and `DWMWA_CAPTION_COLOR` to `DWMWA_COLOR_NONE`; the
  caption colour matters because the one-pixel frame strip kept above the
  page for the shadow is drawn in it.

Earlier results (2026-11-04): release build and release smoke passed.
Revalidate after changes instead of relying on these historical results.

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
  `--no-start`, and finish with `uninstall --purge`. The VM's address changes
  between sessions (and changed during one); ask for it again when it stops
  answering. Pitfalls met while scripting it: in Windows PowerShell 5.1,
  `2>&1` on a native command under `$ErrorActionPreference = 'Stop'` aborts
  the script on the first line the command writes to stderr (Cargo's
  progress), so redirect inside `cmd /c "... > log 2>&1"`; `Diff` is an alias
  of `Compare-Object`, so name a function something else; and in `cmd`,
  `if not exist X mkdir X & next` makes `next` part of the `if`, so write
  `(if not exist X mkdir X) & next`. Run a base build and a changed build
  back to back when comparing timings: the same scan took 22 to 40 s
  depending on the file cache.
- Text files have been damaged by repeated re-encoding (UTF-8 read as a
  legacy code page and saved again). It produced `â†’` in this file, and turned
  a `"\u{FFFD}"` literal in two `compass-windows` tests into multi-character
  garbage, so those assertions silently passed without checking anything. Use
  `\u{...}` escapes for non-ASCII characters in Rust literals, and check
  edited files for sequences like `Ã`, `Â` or `â€`.
- With the GNU toolchain `compass-ui.exe` needs `WebView2Loader.dll` beside
  it (Cargo puts it in `target\<profile>\`); shipping it belongs to the later
  packaging. Linking prints `.rsrc merge failure: multiple non-default
  manifests`; it is a warning, the build succeeds and the app runs.
- `tauri-build` only asks Cargo to rerun for `tauri.conf.json` and
  `capabilities/`, so after regenerating `crates/compass-ui/icons` the
  executable kept its old icon resource (2026-11-14). `build.rs` now also
  watches `icons`. Explorer caches icons by path; to check what a file
  embeds, extract it (`[System.Drawing.Icon]::ExtractAssociatedIcon`) rather
  than trusting Explorer, and refresh the cache with `ie4uinit.exe -show`.
- Write `crates/compass-ui/tauri.conf.json` without a BOM. PowerShell 5.1's
  `Set-Content -Encoding utf8` adds one, and `tauri-build` then fails to read
  the file.
- Do not inject synthetic keystrokes (`keybd_event`, `SendInput`) to test the
  launcher's hotkey on the developer's own desktop. When the launcher was not
  in the foreground, Alt+Space reached the terminal and un-maximised it, and
  Esc could interrupt the agent session. Test hotkeys by hand or on the VM.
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
