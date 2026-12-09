# `compass-ui`: the launcher

The launcher is a separate program from the host and the CLI. It runs as the
signed-in user, in the user's session: a hidden, resident search bar that a
global hotkey shows, which searches through the service pipe as an ordinary
client like the CLI and can open, reveal or copy what it finds. It uses the
existing `Search` request and nothing is added to the pipe protocol for it
([§7](../ARCHITECTURE.md#7-security-model) applies: it can read what any local user can). Flags typed in the bar
(`:type pdf`) are read by the launcher itself and become fields of that
request (#22).

The Rust side is `crates/compass-ui`, built on Tauri 2. The Tauri dependencies
are `cfg(windows)` and `build.rs` runs `tauri_build` only for a Windows target,
so the workspace still builds on Linux without WebKitGTK; there `main.rs` only
prints that the launcher runs on Windows. `build.rs` also watches `icons/`,
which `tauri_build` does not, so a changed icon triggers a rebuild. The page is `ui/`: Vite, React 19,
TypeScript and Tailwind v4, in the system's WebView2.

## Rust modules

- `main.rs` chooses `shell::run` on Windows. In release builds it uses the
  Windows GUI subsystem (no console). `layout`, `search`, `settings` and the
  catalog's pure parts have no Tauri or Windows types and compile everywhere,
  so their tests also run on Linux; `actions`, `shell`, `shell_icon`, `update` and
  `catalog::discover` are `cfg(windows)`, and `bindings` (the page's payload
  types, [between page and Rust](#between-page-and-rust)) is a Windows test
  module.
- `settings.rs` reads `%APPDATA%\Compass\ui-settings.json` (`hotkey`, `theme`,
  `limit`, `autostart`, `fuzzy`, `history`, `updates`), creates it with defaults when missing, takes
  the default for a missing or invalid field and returns a problem text for the
  notification. `limit` is 1 to 200 (`MAX_LIMIT`: the list is plain DOM, not
  virtualized); a larger value becomes 200 and is reported. `fuzzy` (default
  true) is typo tolerance for plain query text of 3 characters or more.
  `history` (default true) turns the history of used flag values on
  (`history.rs`); off, nothing is read or recorded and the history file is
  left alone. `autostart` applies to an installed copy only. An unreadable
  file leaves every default in place and says why; the missing file is
  created so that "Open settings file" has something to open. The module also normalizes
  hotkeys (`Win`, `Windows` and `Meta` become `Super` for the parser), lists the
  candidates (the configured one, `Win+Alt+Space`, `Ctrl+Alt+Space`) and decides
  whether the executable is an installed copy (`is_installed`: under
  `%ProgramFiles%` or `%LOCALAPPDATA%\Programs`). The file is read once, at
  start, and written only by the launcher, never by the service. Problems are
  reported with a notification (`notify`), which also writes them to the
  launcher's log ([the launcher's Rust modules](#rust-modules), `shell.rs`): a release build has no console.
- `layout.rs` holds the window's numbers: width 680, the bar 56, rows of 40
  with 8 above and below, the footer 40, at most 8 rows (an expanded window of
  8 rows is 432 logical px), and the alert's body 216 (`ALERT_BODY_HEIGHT`,
  `--spacing-alert`), so the alert window is 272 (`ALERT_HEIGHT`);
  `ui/src/theme.css` and `App.tsx` use the same values, and a change goes to
  all three.
  `fitted_rows` reduces the rows to what a monitor's work area allows (never
  below one, keeping an 8 px margin at the top and bottom), and
  `window_position` gives the top-left corner: centred horizontally, the top at
  22 % of the work area but raised so the window stays inside it, never above
  the top margin. `alert_height` shrinks the alert to the work area as
  `fitted_rows` does the rows (never below the bar), and `placement_height`
  is the taller of the two views, the one `show` positions from. A window
  taller than the work area minus both margins is put at the top margin and
  overflows the bottom: showing fewer rows is `fitted_rows`' job, not the
  placement's. An unknown (NaN) work area keeps the full alert. It is pure
  arithmetic, tested without a window.
- `resize.rs` changes the window's height (issue #69). A shown window grows
  or shrinks in 150 ms (`cubic-bezier(0.2, 0, 0, 1)`), with its top fixed and
  its bottom edge moving over a page laid out once, at the taller of the two
  heights; a size set while hidden (`place`) is taken at once. Wry fits
  WebView2 to the window on every `WM_SIZE` (a subclass in wry 0.57), so a
  window resized step by step would re-lay out the page at each step, and
  the page lagged the window: measured, most frames of every expansion showed
  window with no page in it (docs/BENCHMARKS.md). So, while the window
  changes height, `shell/window.rs`'s subclass, installed after wry's and so called
  first, swallows `WM_SIZE` (`holds_size`). Growing, WebView2's controller
  and wry's container window are first given the final height
  (`size_webview`, the controller kept at setup), and the window waits one
  DWM frame for the page to paint; shrinking, WebView2 keeps its height and
  the page keeps what it showed while the edge sweeps up over it (`App.tsx`,
  [the page](ui.md)); `DURATION` is as long as the page's fade of what the
  edge closes over (`.collapse-out`, `LEAVE_MS` in `App.tsx`), and `ease` is
  the curve the page uses for things that move with some weight. The window then moves a step per
  DWM frame (`DwmFlush`). The end
  sets the fixed size and sends the window its own `WM_SIZE` again, so that
  wry fits WebView2 to it (`set_now`: an unchanged size sends no `WM_SIZE`, and
  a WebView2 grown ahead of the window would stay taller than it). The steps run on the UI thread, which owns the
  window and the controller: a worker thread only waits for the frames and
  posts them, so a step, a resize the other way and a hide never interleave,
  and a newer resize stops an older one (`GENERATION`) and starts from the
  height the window has. Without Windows' animation effects
  (`SPI_GETCLIENTAREAANIMATION`, also what WebView2 reports as
  `prefers-reduced-motion`) the window takes its height at once (growing,
  after that frame); without the subclass it resizes at once, as before. The
  order fixes the instant resize too, which in most expansions showed the
  grown window a frame or two before the page painted in it. This relies on
  how wry sizes WebView2: check it again (`ui/scripts/window/resize.mjs`)
  after a Tauri or wry upgrade. The page sees its new height (`innerHeight`)
  only at the end of a shrink, so the window scripts read heights through
  `settled` (`lib.mjs`).
- `fade.rs` fades the whole window in on each show (issue #145, user
  decisions 2026-12-09): backdrop, shadow and page go from transparent to
  opaque in 150 ms, ease-out (`cubic-bezier(0, 0, 0.58, 1)`), and nothing
  moves. The page cannot do it: the Acrylic backdrop, the shadow and the
  corners are DWM's, and a fade of the page alone (the first design) showed
  them at once, grey, before the contents. The window is layered
  (`WS_EX_LAYERED`, its alpha set by `SetLayeredWindowAttributes`) only
  while it fades in: at alpha 255 a layered window looks the same, but
  Windows plays no fade-out when a layered window hides, and that fade-out
  stays. `prepare` makes the hidden window layered at alpha 0 before `show`
  shows it, and `start` raises the alpha once per DWM frame (`DwmFlush` on a
  thread, each step posted to the UI thread and dropped once a newer show or
  hide has changed `GENERATION`); the last step removes the layered style.
  tao rewrites the extended style on every show and hide (`apply_diff`), so
  while a fade runs the window's subclass puts `WS_EX_LAYERED` back into the
  `WM_STYLECHANGING` that would drop it (`keep_layered`). Every hide runs on
  the UI thread (`hide_window`), where `hide` decides how the window leaves:
  hidden during its fade, at once, with the layered style dropped (user
  decision 2026-12-09: a fade-out of its own would keep the window, and the
  keyboard, for up to 120 ms after it was dismissed); settled, through
  Windows' fade-out, unless window animations are off. Which setting stops
  that fade-out is not documented, so it is taken as on when either
  `SPI_GETANIMATION` or `SPI_GETCLIENTAREAANIMATION` is: a fade-out assumed
  wrongly only skips a fade-in, one missed would blink. It notes when that
  fade-out started: a show within
  `NATIVE_EXIT_DURATION` (150 ms, measured) of it comes back at once, with no
  fade, since the window is still on screen fading out; a fade from nothing
  would blink, and one from an estimate of the level left showed a dip and
  then a climb. Windows cancelling its fade-out can still leave one or two
  near-empty frames on such a quick reopen, as it does on a build without
  the fade (docs/BENCHMARKS.md). The fade stays under reduced motion, since
  it moves nothing; without the subclass the window shows at once.
  `ui/scripts/window/opening.mjs` checks it on the desktop.
- `query_syntax.rs` reads the flags out of the typed text (issue #60). It is
  pure (today's date, the profile folder and the settings are passed in as a
  `Context`) and returns a `Parsed`: the `Plan`, the flags with their byte
  spans, and info notes.
  - Syntax: a flag is `:name` or `--name`, from the table `FLAGS` (each
    flag's names, the bar's first; the CLI's names are aliases). A value flag
    takes the next word or a quoted one; a switch takes none. A word counts
    as a flag only if its name is known; an unquoted word that is an
    unfinished prefix of a known name (`:typ`, `--ty`, `:`) is a draft, and
    any other word is query text (`C:\x`, `:)`). A word that starts with `"`
    runs to the next `"` (to the end of the text while it is open) and ends
    there, whatever follows; it is text (`":type"`), unless it directly
    follows a value flag; there are no escapes, and backslashes are literal.
    A quote still open is never followed by white space, so its word is
    finished only when the text is `settled`. The query
    is the text words, joined by the white space between them, or by one
    space where a flag stood between.
  - Values: what a value means is `compass_core::input`'s, as in the CLI
    ([compass-cli](compass-cli.md)). Each value is checked on its own (the core's validation of a
    request holding only that field, `parse_kind`, `resolve_date`,
    `expand_home`), then the whole request is validated without `under`
    (an empty index answers a missing folder before checking the rest). An
    `:in` path must be absolute after `~` (`C:` alone is `C:\`; user
    decision of 2026-11-19: the launcher has no working folder a relative
    path could mean, so it is refused rather than matching nothing). A
    category and `:type` that share no extension still go through that
    validation, with the typed extensions, before the plan becomes `NoMatch`.
  - Repeats: `:type` and `:attributes` combine; any other flag repeated is
    `query.flag_repeated` and the last counts (`:fuzzy` and `:no-fuzzy` are
    one setting). `:exact` turns fuzzy off, typed or from the setting;
    otherwise `fuzzy` is the typed switch or the setting through
    `fuzzy_by_default`.
  - Drafts: a draft name, a value flag without a value, or a value that
    fails its check while it is the word being typed (no white space after
    it) is left out of the request, with its `problem`. Once white space
    follows it, or the text is parsed as `settled` (the page's pause), a
    problem makes the plan `Invalid`. A value flag without a value never
    has one.
  - Plans: `Nothing` (no query and no filter), `Search { request, apps }`,
    `NoMatch` (a category and `:type` share no extension; never sent as
    `extensions: []`), `Invalid(message)`.
  - Apps (issue #64, user decisions of 2026-11-19): `shows_apps` keeps the
    catalog's apps for `:kind file`, `any` and `app` and for the switches,
    and drops them for `:kind dir`, any other category, any `:type`, `:in`,
    `:path`, `:size`, the dates and `:attributes` (an app row has none of
    these), and for plain text that asks for files (`is_file_search`: a
    wildcard or a name with an extension). `:kind app` shows them along with
    the files of its extensions; `:exact` and `:case` apply to app names
    through the scorer.
  - `View` is a parse as the page receives it: spans in UTF-16 units, each
    flag's `chip` text (canonical name, value quoted only where needed; it
    parses back to the same flag), the notes, the completion, and a `key`
    (the request serialized) that is the same for texts planning the same
    search. `used_values` gives the history what a search applied;
    `completing` says what the last word is being typed as.
- `completion.rs` completes that last word (issue #62): a flag name (the
  bar's names in table order, then the aliases, with a space after), the last
  extension of a `:type` list (used ones first, then every category's,
  skipping those already listed), a `:kind` (used, then `file`, `folder`,
  `any` and the categories, only values `parse_kind` accepts), or an `:in`
  folder (used folders under what is typed, then the subfolders of its
  parent; outside quotes, names with spaces are skipped). `~` is completed as
  the profile folder but stays as typed. Suggestions come from the same
  tables as the flags and values, so a suggestion is always valid, whatever
  the history holds. Its `Sources` are the history and `folders.rs`.
- `folders.rs` lists subfolders for that completion on one thread with a
  slot of one request (while the worker is busy only the newest request is
  kept, so typing ahead of a slow folder costs one listing) and a cache (10 s,
  32 parents, failures included; the oldest listing goes first). A
  caller waits at most its deadline (100 ms from the `parse` command) and
  gets nothing when the listing is late; it is cached when it arrives. A
  network folder that hangs costs one thread and no suggestions, never a
  frozen bar. A listing is at most 500 names (`MAX_NAMES`), sorted without
  regard to case; a link counts as a folder when it leads to one, an entry
  that cannot be read is left out, and a trailing separator does not make a
  second cache entry (`folder_path`, except for a root).
- `history.rs` and `frecency.rs` keep the flag values used (issue #63):
  `%LOCALAPPDATA%\Compass\ui-history.json` (per machine, not roaming; user
  decision of 2026-11-19), per key (`type`, `kind`, `in`) a value with a
  count and the time of its last use. Frecency is the count halved every 30
  days since the last use (`frecency::score`: the whole count decays from the
  last use, which keeps one number and one time per value; a last use in the
  future, the clock set back, counts as just now); `ranked` orders by it, then
  the more recent, then the value, so the order never depends on how values
  were stored, and the cap of 200 values per
  key drops the lowest. `type` and `kind` values compare without case (kept
  lower case), `in`
  folders by `path_identity_key` (the latest spelling is kept). Saving
  replaces the file atomically; `History::record` updates memory even when the
  save fails and returns the error. A
  missing file is an empty history, a corrupt or unknown one (`VERSION`) an
  empty history and a notification, and the bad file stays where it is until
  the next save replaces it. A value is recorded when an action runs on a row of a
  search that used it (`shell/commands.rs`), never per keystroke. `frecency.rs` is its
  own unit so that the history of opened items (#65) reuses it; the two
  histories keep separate files (decision of 2026-11-19).
- `search.rs` runs a search ([the search flow](ui.md#the-search-flow)). `run` parses the text
  (`query_syntax::parse`, with today's local date and the profile folder),
  turns a plan that sends nothing into its outcome (`Empty`, `Invalid`, or an
  `ok` reply with no rows and the note for `NoMatch`), and sends the request
  with `compass_service::request_with_timeout` and a total deadline of 2 s;
  the parse's notes are added to the reply's conditions. `Searcher` is the
  one worker thread and its waiting jobs: the newest search and the newest
  probe, a search first. `probe` sends `Request::Status` through
  `request_with_timeout`, only to know whether the service answers
  (issue #21); it classifies the error by its type, as a search does, and
  never adds a pipe operation. `ServiceLog` logs only each change of whether
  the service answers, never a query: an error the service returns for a
  request may quote it, so an error reply only counts as an answer. `merge`
  scores the service's rows never above the row before them (`previous`),
  so the service's order survives a recency bonus that the time of scoring
  moved by a point.
- `actions.rs` is what a result can be asked to do: `open` (`ShellExecuteExW`
  with the default verb and the item's folder as working directory; "Open
  with" when nothing is associated; a cancelled prompt is not an error),
  `reveal` (`SHOpenFolderAndSelectItems`; files, folders and drive roots) and
  `copy_path` (the clipboard as `CF_UNICODETEXT`, prepared before the clipboard
  is emptied, with a few retries when another program holds it). A path that no
  longer exists is reported before the Shell is asked, since the index can be a
  moment behind the disk; any other problem (access denied, say) is left to
  the Shell, since the item may still be there. A relative path is refused
  (it would resolve against the launcher's own folder). `open` passes
  `SEE_MASK_NOASYNC` (the thread may end once the call returns) and
  `SEE_MASK_FLAG_NO_UI` (a failure comes back for the error row, not as a
  system dialog); the retry with "Open with" has UI, since the dialog is what
  the user needs. An app row (`is_app`: `shell:AppsFolder\<launch name>`) is
  started through the Shell's app list as the Start menu does, because a
  packaged app has no file to open. The functions run on blocking threads, each in its
  own single-threaded COM apartment (`Apartment`; a thread already in the
  multithreaded one is used as it is, since changing the thread's apartment is
  not ours to do), and fail with a sentence for the window's error row: what
  could not be done, the path and the system's reason. `copy_path` refuses a
  path holding a NUL, and leaves what the user had on the clipboard when
  building the text fails.
- `shell_icon.rs` serves Windows shell icons to the page through the
  asynchronous `icon://` URI scheme ([shell icons](#shell-icons)). It holds
  the request (`parse`, `Key`, `Icons::handle`, the response) and the LRU
  caches; `shell_icon/workers.rs` the queue, the supervisor and the abandoned
  workers (generic over `Extractor` and `Doorbell`); `shell_icon/extract.rs`
  the Win32 side (`Shell`, `shell_icon_png`, `Bitmap`, `EventBell`, `straighten`,
  `encode_png`).
- `catalog/` is the per-user application catalog (issue #16), merged into
  the results by `search.rs` ([the search flow](ui.md#the-search-flow)). The index, the service and the CLI do
  not know about it. It lists the Start menu's "All apps"
  (`shell:AppsFolder`) as one `App` per logical application, never grouped by
  name:
  - identity: a packaged app is its AUMID; a desktop app is its target and
    arguments (`path_identity_key` of the target); anything else (a web
    link, a document) is its own entry;
  - `keys`: what a localized name hides. That is a package's executable and
    execution aliases from its `AppxManifest.xml` (`notepad` for "Blocco
    note"; an `ExecutionAlias` is read whatever its namespace prefix:
    `uap3:`, `uap5:`, `desktop:`), and the program of a desktop app started
    without arguments (with arguments the program may be a host for
    something else: `msiexec /x {...}`);
  - `duplicates`: the raw files that verifiably are the app, answered by
    `Catalog::index_of`; a file claimed by two apps belongs to the first.
    They are:
    - a shortcut (Start Menus, Quick Launch with the taskbar's pins, the
      user's and the public desktop) with the same target and arguments, or
      that records the app's AUMID (`System.AppUserModel.ID`, as Chrome's
      shortcuts do);
    - the program of an app without arguments;
    - a package's own executable;
    - an alias in `%LOCALAPPDATA%\Microsoft\WindowsApps` whose
      `IO_REPARSE_TAG_APPEXECLINK` data names the app's AUMID.

    Squirrel installs (Discord, Slack, Teams) are seen through:
    `<folder>\Update.exe --processStart X.exe` (and nothing else) counts as
    the stub `<folder>\X.exe` without arguments. Where `<folder>` holds
    `Update.exe`, each `app-<version>\X.exe` is a duplicate of that stub's
    app. `Update.exe` itself is never one: it serves every Squirrel app of
    its folder.

  An app's file, the one "Open folder" shows and "Copy path" copies
  (`App::program`), is a desktop app's program; a packaged app has none worth
  showing, since its install folder is closed to the user.

  An alias's data (`alias::parse`, the answer of `FSCTL_GET_REPARSE_POINT`)
  is the tag, the data length (u16), a reserved u16, then the version (u32,
  only 3 is understood) and NUL-terminated UTF-16 strings: the package
  family, the AUMID, the target and the application type. An executable that
  is not a reparse point is no alias. Shortcuts are collected from each root
  to its depth, never following links to folders, and at most 5000
  (`MAX_SHORTCUTS`) are read.

  A desktop app whose program is verifiably gone (a shortcut an uninstall
  left behind) is left out: no row launches nothing, and the shortcut stays
  a file row. `Source::exists` answers only for a fixed local drive or a
  RAM disk (`GetDriveTypeW`); a network share, a removable drive or a refused read
  is not known, and keeps the app. The program checked is the one the
  shortcut starts (Squirrel's `Update.exe`, not its stub). The check runs
  with each build, so a program removed without touching its shortcut goes
  at the next rebuild.

  `manifest.rs`, `alias::parse`, `shortcut::expand_variables`,
  `shortcut::as_apps` and `build` are pure and tested against a fake
  `Source`. `discover.rs` is the Shell side, and `CatalogHandle` runs it on
  its own thread. For the window scripts, `COMPASS_UI_CATALOG_FOLDER`
  (`discover::FIXTURE_VARIABLE`) names a folder that replaces the
  machine's Start menu: the app list is that folder's shortcuts, one
  desktop app each (`shortcut::as_apps`, as the Shell lists a Start Menu
  shortcut, launched by the program's path), with no packages or aliases,
  and only that folder is watched. The checks then do not depend on what
  the machine has installed (#56). Unset, as in normal use, the catalog is
  the machine's; the ignored `live_` tests are the real-catalog checks. That thread builds
  at startup, and again when apps come, go or change, or when the window is
  shown with a catalog older than 10 minutes. The first build starts once
  the watcher's notifications are open, so that a change made while it
  reads the folders is followed (issue #115); it waits at most 2 s for them
  (`FIRST_BUILD_WAIT`, user decision 2026-11-29), and a watcher open later
  asks for one more build and a catch-up rebuild 10 s after it, on a clock
  of its own that no change puts off (issue #117): a shortcut made just
  before a late open leaves no notification, and the Shell may list it
  only after that build. An open on time asks for nothing more. Opening them took 0.3 ms, and the first catalog
  was published as soon as before (measured 2026-11-29). Without a watcher
  it builds at once. It is in a COM apartment only while it builds, so it
  never sits in one without pumping messages; nothing waits for it, and
  until the first build ends the catalog is empty and the launcher works as
  before.

  `watch.rs` waits on change notifications for the Start Menus, Quick
  Launch, the desktops, the execution aliases, and `%LOCALAPPDATA%\Packages`,
  which gets a folder for each package registered for the user. Files and
  folders created, deleted or renamed count everywhere; a file written
  counts too, except in `Packages`, because a shortcut edited in place (a
  new target or arguments) keeps its name. Saving a document on a desktop
  therefore asks for a rebuild too, which is harmless. Windows may report a
  folder's own write time up to about 2 s after the files written in it
  (1.7 s measured), so the count of rebuilds is a matter of timing where
  writes are watched; the watcher's burst test watches names only. After a change it
  waits until the folders have been quiet for 2 s and asks for a rebuild,
  then a second one 10 s later unless another change comes first: the
  Shell lists a new shortcut in its app list about 3 s after the file
  appears (2.8 s measured), so the first rebuild can still see the old list.
  The folders stay watched between the two. Each folder is opened and read
  for changes (`ReadDirectoryChangesW`, overlapped, on a manual-reset event
  the watcher waits on) on that one handle, re-armed after each signal:
  Windows keeps the changes made before the re-arm and reports them at
  once. Opening the notifications for every wait lost such changes (seen
  in CI). A read that works is never replaced while its folder is the one
  under the name, since a change made while its replacement was opened
  would be lost (issue #114). Every 60 s, on a clock of its own that no
  stream of changes puts off, each folder's name is checked (issue #117):
  a folder missing is looked for, so one created later is watched too, and
  one whose name holds another folder now (renamed away and made anew) or
  nothing is watched anew, since the handle follows the folder it opened.
  The folder compared is the one the read's own handle names (`FileIdInfo`,
  128-bit IDs, so ReFS too); a name that cannot be read says nothing. The
  check runs on time, but its opens are synchronous: a folder on a share
  that does not answer can hold it up. A read that fails (its folder
  deleted) or cannot be re-armed is given up, and so are the reads whose
  events fail a wait on their own, or all of them when none does; they are
  watched again like missing ones. A read given up is cancelled and its
  storage, handle and event are kept until Windows says it is over,
  without waiting for it, so a cancellation a driver leaves pending holds
  up nothing else; each folder has at most one such read, and while it has
  one its folder is not replaced a second time. Storage still in use when
  the watcher ends is never freed: Windows would write into freed memory.
  A read's storage (`Io`: the `OVERLAPPED` and a DWORD-aligned buffer) is
  reached only through a raw pointer, so no Rust reference to it exists
  while Windows writes. The buffer is never parsed: a read that completes,
  even one that overflowed it, is a change. At most the first 64 folders are
  watched (`MAX_WATCHED_FOLDERS`, the limit of one wait), and the first
  watches are no change, since the first build follows their opening. Losing a folder's watch and getting one
  count as changes, settled and rebuilt twice like any other, since its
  apps may have gone or come while it was not watched. Measured in the real window: a shortcut
  added to the Start Menu shows as an app about 13 s later, and one deleted
  goes about 13 s later. The Shell's app list shows a shortcut's new target
  about 3 s after an edit in place (2.7 s measured), so the second rebuild
  picks it up. Shortcuts are read with `IShellLinkW` without `Resolve`, a fresh
  object for each (a reused one kept the previous shortcut's AUMID). A failing
  item is skipped and noted in `problems`. On the development machine:
  170 apps, about 1 s in a debug build, about 2 MB of private bytes in the
  launcher process.
- `shell.rs` builds the application and owns its behaviour. `shell.rs` itself
  holds the start (`run`, `setup`, the log, `notify`, the startup
  `Appearance`); `shell/window.rs` the window (creation, placement, the
  Win32 subclass, show, hide, `set_view`); `shell/tray.rs` the hotkey, the
  tray, autostart and the settings file's opening; `shell/commands.rs` the
  page's commands and `Bar`:
  - the launcher's log (issue #20), started first: `compass-log` writing
    `%LOCALAPPDATA%\Compass\logs\compass-ui.log` (1 MiB, one rotated copy;
    local, not roaming, because it describes one machine), mirrored to stderr
    in development builds. It records the start (version, settings file,
    hotkey registered), every notification at its severity, each change of
    whether the service answers, action failures (`action.failed`, with
    their paths), and catalog, tray, border and icon failures. It never
    records what is typed;
  - plugins: single-instance (first, so a second launch only shows the
    window), global-shortcut, opener, notification and updater (used from
    Rust only, `update.rs` below, so the page keeps `core:default`); and the
    asynchronous `icon` URI scheme, handed to `shell_icon::Icons`;
  - the window comes from `tauri.conf.json` (hidden, undecorated,
    transparent, shadow, always on top, no taskbar button, 680x56 logical
    px). `show` places it on the monitor under the cursor from the taller of the
    *fitted expanded* and the alert geometry (`layout::placement_height`,
    `fitted_rows` and `window_position`, above), so the bar is at the same
    place whether the window shows only the bar, the rows or the alert, and
    each view always fits the work area. It sizes it
    for its current view, remembered in `Geometry` (the `WindowView`: bar,
    results or alert, and the fitted expanded and alert heights), by equal
    minimum and maximum sizes
    (`set_fixed_size`), shows and focuses it, fading it in (`fade.rs`,
    above), and emits `compass://shown`. The
    size is set after the move, so that it follows the new monitor's scale,
    and at once (`resize::set_now`), which also stops a growth that was under
    way when the window was hidden. The
    window is `resizable` only because a non-resizable undecorated window
    keeps an 8 px dialog frame where the Acrylic shows untinted, so
    `forbid_resizing` destroys the edge drag strip Tauri adds to resizable
    undecorated windows (`TAURI_DRAG_RESIZE_WINDOW`) and subclasses the
    window so that every sizing hit test answers `HTBORDER` (dragging an edge
    used to shrink the window). The same subclass drops `SC_KEYMENU`, the
    command a lone Alt press and release sends (`opens_menu`; the low four
    bits of its `wParam` are the system's and ignored): the window has no menu, and
    the menu mode it entered swallowed the next key, so an Alt press that
    reached the shown window (a second Alt during the Alt+Space hotkey) lost
    the first character typed (#44). The same subclass also holds back
    `WM_SIZE` while the window changes height (`resize.rs`, above). `remove_border`
    clears both the DWM border colour and the caption colour: the accent
    showed on the edges and as a 1 px line at the top;
  - it hides on focus loss and when closing is requested (the close is
    prevented, so the window stays resident). Every hide goes through
    `hide_window`, which runs on the UI thread (so it never interleaves with
    a show or a step of the fade), hides the window through `fade::hide`,
    emits `compass://hidden` so that the page stops
    retrying and drops what it was waiting to do, and sets WebView2's memory
    target to low (`ICoreWebView2_19::SetMemoryUsageTargetLevel`; `show` sets
    it back to normal): the page stays loaded and running, and WebView2 trims
    its working set (issue #4). The target is best effort (`set_memory_target`:
    a runtime without `ICoreWebView2_19` keeps its usual footprint, logged as
    a warning and not worth a notification). The page is never suspended instead: that
    would cost the instant show. A change here is measured with
    `memory.ps1`, shown and hidden, back to back with the build before it.
    The run loop ignores an exit
    request without an explicit exit code, so only the tray's Quit ends the
    process. If the environment variable `COMPASS_UI_STAY_OPEN` is set (to
    anything), losing focus does not hide the window: the window scripts use it
    to drive the page from outside (DEVELOPMENT.md); they also set
    `COMPASS_UI_CATALOG_FOLDER` (the fixture catalog, `catalog/` above).
    For the same scripts, `COMPASS_UI_DEVTOOLS_PORT` opens WebView2's DevTools on that port: the
    window is created at setup (`"create": false` in `tauri.conf.json`) from
    its configuration, with wry's default browser arguments
    (`browser_arguments`: an explicit list replaces them, and WebView2 no
    longer honours `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` beside them, issue
    #9) plus `--remote-debugging-port`; an invalid port is
    reported in a notification. WebView2 always starts with `--disable-gpu`
    as well: the page draws in software, and the GPU process, the largest
    share of the resident tree, shrinks from 58 to 74 MB to 13 MB (issue #4,
    BENCHMARKS.md);
  - the commands of [between page and Rust](#between-page-and-rust): `search` hands the page's text to the `Searcher`
    started at setup with the settings' `limit` and `fuzzy` (the answer goes
    out as `compass://results`; if the worker thread cannot start, a
    notification says searching is unavailable); `parse` (asynchronous, off
    the UI thread) returns the `View` of a text with its completion, from the
    managed `Bar` (the settings, the profile folder, the history unless
    `history` is off, and the folder lister, absent when its thread cannot
    start: no folder suggestions); `probe` asks the `Searcher`
    whether the service answers (answered as `compass://service`);
    `set_view` resizes the window between the bar, the bar plus rows and
    footer, and the bar plus the alert (`resize.rs`, above); `open`, `reveal`
    and `copy_path` run an `actions` function on a blocking thread and hide
    the window when it worked, or reject with the reason when it did not; for
    an app row, `reveal` and `copy_path` act on the app's program (`AppProgram`),
    and `reveal` of a packaged app, which has none, or of an app no longer in
    the catalog is an error;
    when it worked and the page named the search's text, the values that
    search used are recorded in the history (`Bar::remember`), on a blocking
    thread, logging only the fact of a failed save, never the text; the tray's
    "Clear history" (disabled when `history` is off) deletes it;
    `open_settings` is the footer's gear and the tray's item (the alert has no
    gear, so the tray is the way to the settings there): it hides the
    window, recreates the settings file from the settings in effect if it was
    deleted, and opens it, with a notification on failure;
  - the hotkey toggles the window; registration tries the candidates in order
    and reports why earlier ones failed through a notification (logged, with
    the hotkey finally registered);
  - the tray (Show, Open settings file, Clear history, the update item, Quit;
    left click shows) names the active hotkey in its tooltip; its icon is the
    dial alone, edge to edge (`icons-tray-source.svg`), in the smallest size of
    16, 20, 24 and 32 px that is at least the system's small-icon size
    (`tray_icon`), so it is not shrunk from the app icon with the app icon's
    margins;
  - autostart (`compass_service::startup`: an `HKCU` Run entry with
    `--hidden`, for this user even when the launcher runs elevated) is synced
    to the setting only for an installed copy (a build run from `target` would
    otherwise register itself at every start), and an
    entry switched off in Task Manager stays off; a launch without
    `--hidden` shows the window at once;
  - on Windows 11 (build 22000 or later, `WINDOWS_11_BUILD`; DWM Acrylic lags
    while resizing before it) the window gets an Acrylic effect,
    and its theme is set when the settings force light or dark.
- `update.rs` updates the launcher (issue #88) through `tauri-plugin-updater`,
  from Rust, on its own threads; the page knows nothing of it. User decisions
  (2026-11-24): automatic checks a minute after start and then about daily
  (an hourly look at the wall clock, so sleep counts), off with the `updates`
  setting, and always on request from the tray; the update is downloaded
  before it is announced; the announcement is a notification and the tray
  item, never the window; installing waits for the user's choice. The feed
  is `compass_service::release::feed_url` (the latest GitHub Release's
  `latest.json`, or `COMPASS_UPDATE_FEED` for tests), so the CLI reads the
  same one.
  - The tray item shows the `Phase`: "Check for updates", "Checking…",
    "Downloading x.y.z…", "Install Compass x.y.z and restart", "Download
    Compass x.y.z…" or "Installing…", enabled only where choosing it does
    something; a check, download or installation runs one at a time.
  - Only a copy the setup program owns (`compass_service::installed_by_setup`:
    it runs from `%ProgramFiles%\Compass` and the setup's Installed apps entry
    names that folder) is updated in place. Any other copy, from `compass
    service install` or a build, is told about a newer version
    (`update.available`) and its item opens the release page. Automatic checks
    run only in an installed copy (`settings::is_installed`).
  - The updater checks the setup's minisign signature against the public key
    in `tauri.conf.json` (`plugins.updater.pubkey`) when it is downloaded and
    again before it runs, and with `requireSignedVersion` the signature must
    name the version the feed announces, so an altered feed cannot pair a new
    version number with an older signed setup. A release is offered
    (`offered`) when it is newer than the installation, in the setup's
    installation the lower of the launcher's version and the entry's
    `CompassVersion` (`compass_service::setup_versions`), which the hooks
    write only after a complete install; and when it is no older than the
    running launcher nor than the entry's `DisplayVersion`, below which the
    template refuses a passive setup in `.onInit`, before any hook could
    start the launcher again. A setup that failed partway can leave the new
    launcher with the old marker and other programs (VM, 2026-11-24); the
    same release is then offered again and completes the upgrade. Both values
    are read again just before a setup is started. A verified download is
    kept in
    `%LOCALAPPDATA%\Compass\updates` (`release.json`, the feed's release as
    received, and `setup.exe`), so it survives a restart: at start
    `restore_update` and `verify` offer it again, and one that no longer
    verifies or is no longer newer is deleted, and so is one the feed no
    longer offers (withdrawn) when a check finds the launcher up to date. A
    check or a download takes at most 10 minutes (`REQUEST_TIMEOUT`). A
    failed check or download leaves an update downloaded earlier offered. A
    purge deletes it with the
    rest of `%LOCALAPPDATA%\Compass`.
  - Installing hides the window, verifies the cached setup again
    (`Update::verify`), writes it to a folder of its own under `%TEMP%`
    (`compass-update-*`, removed at the next start) and starts it with
    `ShellExecuteW` as `/P /UPDATE /R`, plus `/ARGS --hidden` for a launcher
    started hidden (`start_setup`): passive mode, which can ask for
    elevation (`/S` cannot), the arguments the plugin uses. Only once the
    setup has started does the launcher run Tauri's `cleanup_before_exit`
    and exit. It does not call the plugin's `Update::install`, which runs
    that cleanup (removing the tray icon) before starting the setup: a
    declined prompt then left a launcher with no tray icon still holding the
    hotkey (VM, 2026-11-24). The per-machine setup asks for elevation
    through UAC; a declined prompt (`SE_ERR_ACCESSDENIED`) leaves the update
    offered with no error. The setup then runs as any upgrade does ([host lifecycle](compass-service/host.md)),
    and `/R` starts the launcher again, as the desktop user (the template's
    `RunAsUser`).
  - Failures are `update.failed`: a notification when the user asked, a
    logged warning for an automatic check or download. "Up to date" after a
    check from the tray is an info notification.
  - The staging folder is the user's own, as is `%TEMP%`: a program running
    as that user could swap the setup between the check and its start, but
    such a program can already show its own UAC prompt, so this adds no
    privilege (UAC is not a security boundary). The service does no
    networking and takes no part in updates: an update that runs as
    LocalSystem, unattended, would put download, verification and execution
    of code in the most privileged process, and was deferred (issue #88).
- `tauri.conf.json` also sets the CSP, and `capabilities/default.json` grants
  `core:default` only.

## Between page and Rust

The payload types are declared once, in Rust (`search.rs`, `query_syntax.rs`,
`settings.rs`, `shell.rs`, `shell/window.rs`, and `Condition` and `Severity`
in `compass-core`), and generated into `ui/src/bindings.ts`, which the page
reads through `types.ts`. The generation is a test: the types derive
`ts_rs::TS` in test builds only (`compass-core` behind its `ts` feature, which
only the launcher's dev-dependency turns on, so no product build compiles
ts-rs), and `bindings.rs` renders them in a fixed order with an explicit
`ts_rs::Config` (64-bit integers as `number`). Its test fails while the
committed file differs, and writes it when `UPDATE_BINDINGS` is set (the
command is in [DEVELOPMENT.md](../../DEVELOPMENT.md#8-checklists-for-common-changes)).
The file is committed so that the page builds without Cargo, and CI runs the
launcher's tests when it changes. ts-rs reads only the Serde attributes it
knows: a field Serde omits has `#[serde(default)]` beside its
`skip_serializing_if` so that it generates as optional, and the tests of
`search.rs`, `query_syntax.rs` and `compass-core`'s conditions still check
the actual JSON. Command and event names, and the commands' argument names,
are plain strings on both sides (`api.ts`), checked by nothing. Commands
report a failure by rejecting with a plain string; when a `search` call
itself fails, the page makes its own `failed` reply without severity or
code (`HostFailure` in `search.ts`), which is not fatal.

| Name | Direction | Payload and meaning |
| --- | --- | --- |
| `hide` (command) | page to Rust | No payload. Hide the window (and emit `compass://hidden`). |
| `appearance` (command) | page to Rust | Returns `{ theme, backdrop }`: `theme` is `light`, `dark` or null to follow Windows. |
| `search` (command) | page to Rust | `{ text, seq, settled }`: the full text, parsed again by the worker as the page's parse saw it (`settled` absent means false). Returns at once; the answer comes as `compass://results` with the same `seq`. A request overtaken before it started is never answered. |
| `parse` (command) | page to Rust | `{ text, settled }`. Returns the `View` of [the launcher's Rust modules](#rust-modules) (`query_syntax.rs`): `status` (`search` with its `key`, `nothing`, `no_match`, `invalid` with its `message`), `flags` (UTF-16 `start` and `end`, `chip`, `finished`, `draft`, `problem`), `notes` and `completion`. |
| `probe` (command) | page to Rust | `{ seq }`. Ask whether the service answers, with `Request::Status` and the same 2 s deadline as a search. Returns at once; the answer comes as `compass://service` with the same `seq`. A probe overtaken before it started is never answered; a waiting search runs first. |
| `set_view` (command) | page to Rust | `{ view }`: `bar`, `results` or `alert`. Size the window as the bar alone (56 px), as bar, rows and footer, or as bar and the fatal screen (272 px); the top stays where `show` put it. The window grows or shrinks to it over 150 ms (`resize.rs`). |
| `open`, `reveal`, `copy_path` (commands) | page to Rust | `{ path, query }`: `query` is the text of the search the row came from, or null. Resolve once the action has worked (the window is then hidden, and the values the search used are recorded in the history); reject with a sentence for the error row. |
| `open_settings` (command) | page to Rust | No payload. Open `ui-settings.json` (the footer's gear; the tray has the same item). |
| `compass://shown` (event) | Rust to page | No payload. The window was just shown: focus the input and select the query, search it again. |
| `compass://hidden` (event) | Rust to page | No payload. The window was hidden by any route: stop retrying, drop a deferred Enter. |
| `compass://appearance` (event) | Rust to page | The same `{ theme, backdrop }`, sent at startup. |
| `compass://results` (event) | Rust to page | `{ seq, status, ... }`, flat. `status` is `ok` (with `entries`, `complete`, `warnings`), `empty` (nothing to search for), `invalid`, `not_running`, `not_responding` or `failed` (each with `message`). An entry is `{ path, name, is_dir, attributes, modified }` (Windows attribute bits; Unix seconds or null). A failure also carries the `severity` and `code` of [§5.1](../ARCHITECTURE.md#51-conditions); the page takes `fatal` for the unreachable service. |
| `compass://service` (event) | Rust to page | The answer to a `probe`: `{ seq, state: "ok" }`, or `{ seq, state: "down", severity: "fatal", code, message }` with `code` one of `service.not_running`, `service.not_responding`, `service.refused`. Any reply of the service, an error reply included, is `ok`. |
| `icon://` (URI scheme) | page to Rust | `http://icon.localhost/icon?path=<full path>&size=<px>&v=<modified>`, answered with a PNG or a status ([shell icons](#shell-icons)). |

The CSP allows images from `self`, `data:`, `icon:` and `http://icon.localhost`,
and `capabilities/default.json` still grants `core:default` only.

## Shell icons

Icons must never delay results and one bad file must not break the others, so
`shell_icon.rs` and its `workers.rs` and `extract.rs` are built around
isolation (the policy, in `workers.rs`, is generic over the extraction, in
`extract.rs`, and its tests drive it with a fake one, without the Shell):

- The handler is the *asynchronous* URI-scheme handler. A synchronous one runs
  on the UI thread on Windows, where a slow shell extension would freeze
  typing. `handle` never blocks: a cached icon, or a remembered failure, is
  answered at once; anything else is queued and answered later.
- The queue holds 64 requests, deduplicated by icon (a second request for one
  already queued or running waits for the same result), the newest first (the
  rows on screen matter more than rows asked for earlier and probably scrolled
  away); when full, the oldest is dropped with a 503.
- One worker thread extracts at a time, in a single-threaded COM apartment,
  pumping messages while it waits as the Shell expects. It calls
  `IShellItemImageFactory::GetImage` with `SIIGBF_ICONONLY`, at the size
  asked (the page asks for 20 px times the pixel ratio, at least 2), so no
  thumbnail is made and no file content is read. The result is a PNG.
- A supervisor thread hands the worker one job at a time and waits at most
  1.5 s. Past that, the request gets a 504, the icon is remembered as failed,
  the worker is abandoned (if it ever returns, it finds itself abandoned,
  drops its result and exits) and a fresh worker takes the next job. At most 4
  abandoned workers may still be alive; at that cap every request not answered
  from a cache is refused with a 503 until one returns. If no worker can
  start, every request is refused and the page keeps its SVGs.
- Results are cached in an LRU of 512 icons. Applications, shortcuts, icon
  files and drive roots have icons of their own and are keyed by path and
  modification time (`v`); other files look like every other file of their
  type and are keyed by extension (as the Shell sees it: `.gitignore` has the
  extension `gitignore`), so one `.txt` icon serves every `.txt`. The key is
  decided from the path alone: `handle` never touches the disk. An app row
  (`shell:AppsFolder\...`) has an icon of its own whatever its name looks like.
  A folder named like a file type is answered but not cached under that type.
  Failures go to a negative cache of 1024 and are answered 404 at once.
- A request is `GET /icon?path=<full path>&size=<px>&v=<version>` (the host is
  `icon.localhost` on Windows, `localhost` elsewhere; only the path and query
  matter); the path must be absolute or an app row, and the size 16 to 256.
  The Shell's bitmap is 32-bit premultiplied BGRA, read top down
  (`Bitmap::pixels`) and made straight RGBA (`straighten`); a bitmap with no
  alpha anywhere is an old icon format and is opaque. The worker's doorbell
  (`EventBell`) uses `windows-sys`, whose event functions the workspace already
  builds (the `windows` crate's need its `Win32_Security` feature).

## Known limits

- Searches have no server-side cancellation: an old query that the service is
  still running delays the newest by up to one search (3 ms at the median
  through the pipe on a 1.36M-entry index, about 40 ms for a search that must
  visit every record, below; at most the 2 s deadline when the service
  misbehaves).
- The 100 ms p95 target holds at every query length: on a 1.36M-entry index,
  keystroke to paint is p50 14 ms and p95 27 ms over all keystrokes, 28 ms
  p95 for one or two characters, 15 ms for the `*.pdf` trace (#3,
  [BENCHMARKS.md](../BENCHMARKS.md#short-queries-and-wildcards-on-136m-entries-2026-12-08)).
  A ranked search that cannot stop early still visits every record (a rare
  pair of characters such as `qz`, or a filter that leaves fewer matches
  than the limit among the names that could rank highest): about 15 to 60 ms
  in the core on that index.
- Memory is dominated by WebView2: about 115 MB private for the whole
  process tree shown and 112 MB hidden for 30 s (53 to 59 MB working set
  hidden), of which the launcher process is about 10 MB (issue #4,
  [BENCHMARKS.md](../BENCHMARKS.md)).
- The list is plain DOM, so `limit` is at most 200.
- Settings are read once at start. The settings file is the only settings
  interface: the gear opens it.
- Autostart is registered only for an installed copy, under `%ProgramFiles%`
  (`compass service install`) or `%LOCALAPPDATA%\Programs`, and only once the
  user has started the launcher there.
- Not checked by hand: Ctrl+Shift+C in the real window (the clipboard round
  trip is an ignored Rust test), "Open with" for a file with no program, a
  cancelled elevation prompt, revealing a folder or a drive root, a shell
  extension that really hangs (the time limit and the abandoned workers are
  tested with a fake extractor), the tray menu, a hotkey held by another
  program, real typing and the real hotkey (the window scripts drive the page
  instead), several monitors or scaling other than 200 %, the light theme,
  and the keystroke-to-paint numbers on the VM's index (#32, #45).
- The ghost completion shows only while the input's text fits in the bar:
  the copy under the input does not follow its sideways scroll, so past that
  width the completion falls outside and is clipped.
- Only `:type`, `:kind` and `:in` have completion and history; `:modified`
  and the other value flags suggest nothing.

The page is described in [ui.md](ui.md). Back to the overview: [ARCHITECTURE.md](../ARCHITECTURE.md)
