# `compass-ui`: the launcher

The launcher is a separate program from the host and the CLI. It runs as the
signed-in user, in the user's session: a hidden, resident search bar that a
global hotkey shows, which searches through the service pipe as an ordinary
client like the CLI and can open, reveal or copy what it finds. It uses the
existing `Search` and `Status` requests and nothing is added to the pipe protocol for it
([§7](../ARCHITECTURE.md#7-security-model) applies: it can read what any local user can). Flags typed in the bar
(`:type pdf`) are read by the launcher itself and become fields of that
request (#22).

This document is about the launcher on Windows, and about what both systems
share; what is different on Linux is in [its own](compass-ui-linux.md).

The Rust side is `crates/compass-ui`, built on Tauri 2. On Linux the Tauri
dependencies need the feature `launcher`, so the workspace still builds there
without WebKitGTK; `build.rs` sets `cfg(window)` where the window is built, and
runs `tauri_build` only then. `build.rs` also watches `icons/`,
which `tauri_build` does not, so a changed icon triggers a rebuild. The page is `ui/`: Vite, React 19,
TypeScript and Tailwind v4, in the system's WebView2.

## Rust modules

- `main.rs` chooses `shell::run` where the window is built (`cfg(window)`). In
  release builds it uses the Windows GUI subsystem (no console).
- **The platform's code is in one folder** (issue #225): whatever calls Windows
  is in `windows/`, and whatever calls GTK or the desktop in
  [`linux/`](compass-ui-linux.md). `main.rs` names the one being built
  `crate::platform`, and the other modules reach it only by that name, as in
  [the service](compass-service/README.md#crate-root-and-portable-modules).
  Below, a file named without its folder is one of these or of `src/`.
  Outside `windows/` there are two kinds of module. `layout`, `search`,
  `settings`, `season`, `appearance`, `catalog.rs` and the other pure ones
  have no Tauri type and compile everywhere, so their tests also run on Linux.
  `shell`, `shell_icon`, `rates`, `catalog/handle.rs` and `bindings` (the
  page's payload types, [between page and Rust](#between-page-and-rust), a test
  module) need Tauri or the platform, and are `cfg(window)`.
  What they ask of the platform: `folders` (settings and data), `with_plugins`,
  `window` (creation, what is set up once, showing, hiding, the height),
  `tray`, `hotkeys` (the comparison and the probe of two shortcuts),
  `autostart`, `apps` (building the catalog and following its changes),
  `settings_pages`, `icons`, `actions`, `drag`, `drive_names`, `update` and
  `watch`. A payload type that the page reads is declared outside `windows/`.
- `settings.rs` reads `%APPDATA%\Compass\ui-settings.json` (`hotkey`, `theme`,
  `seasonal`, `limit`, `autostart`, `fuzzy`, `history`, `updates`, `open_key`,
  `open_folder_key`, `copy_path_key`), creates it with defaults when missing, takes
  the default for a missing or invalid field and returns what is wrong as a
  `FileProblem` (the file cannot be read, is not valid JSON, has invalid
  fields, or is missing and cannot be created). Its `Display` is the words
  Settings shows; `notice` is the start's notification, the same words plus
  "; using the defaults" when the whole file is ignored (user decision
  2026-12-12, issue #159; the path is only in the log's `settings read
  from` line). The editor words its own reads through the same type, so the
  start and a later read of the same file say the same thing. `limit` is 1
  to 200 (`MAX_LIMIT`: the list is plain DOM, not virtualized); a larger
  value becomes 200 and is reported. `seasonal` (default true) allows the
  Christmas look (`season.rs` and `appearance.rs`, below). `fuzzy` (default
  true) is typo tolerance for plain query text of 3 characters or more.
  `history` (default true) turns on both histories: the flag values used
  (`history.rs`) and the items opened (`opened.rs`); off, nothing is read,
  recorded or lifted, and both files are left alone. `autostart` applies to an installed copy only. An unreadable
  file leaves every default in place and says why; the missing file is
  created so that "Open settings file" has something to open. The module also normalizes
  hotkeys (`Win`, `Windows` and `Meta` become `Super` for the parser), lists the
  candidates (the configured one, `Win+Alt+Space`, `Ctrl+Alt+Space`) and decides
  whether the executable is an installed copy (`is_installed`: under
  `%ProgramFiles%` or `%LOCALAPPDATA%\Programs`). The file is written only by
  the launcher, never by the service, and `write` replaces it whole: the new
  text goes to `ui-settings.json.tmp`, is flushed, and is renamed over the
  file, so a full disk or a launcher ended half way leaves the previous
  settings, never an empty or partial file that the next start would read as
  defaults. Problems are
  reported with a notification (`notify`), which also writes them to the
  launcher's log ([the launcher's Rust modules](#rust-modules), `shell.rs`): a release build has no console.
  - A running launcher reads the file again (the settings view and the reload
    of a hand edit, below) through
    `parse_onto`, which is `load`'s parse with two differences: an invalid
    field keeps the value in effect, not the default, and a file that is not
    valid JSON is an error, never a reset to the defaults. A hand edit in
    progress therefore cannot degrade what runs.
  - `Field` names a setting. `Edit` is one change from the page: every field
    but the hotkey, which has a path of its own, with `limit` clamped to 1 to
    200. `Patch` is the edits that are not yet in the file, laid over a
    `Settings` with `over`: a commit changes only the fields the user touched
    and never writes back a snapshot older than the file.
  - The window's keys (Open, Open folder, Copy path; issue #133) are flat
    fields of `Settings`, `open_key`, `open_folder_key` and `copy_path_key`
    (defaults `Enter`, `Ctrl+Enter`, `Ctrl+Shift+C`), listed in `WINDOW_KEYS`
    as (`Field`, file name, label). `parse_onto` checks them after reading
    the fields (`check_window_keys`): an invalid one keeps the key in effect
    and is reported like any invalid field, and two equal keys keep all
    three in effect, reported as "open_key and open_folder_key are both
    Ctrl+Enter".
- `season.rs` (pure, compiled everywhere) decides the season of a date:
  `season(today)` is `Season::Christmas` from 22 to 28 December inclusive, any
  year, by the local date, else `None` (issue #204; user decision
  2026-12-20). `fixed_today` reads `COMPASS_UI_TODAY` (`YYYY-MM-DD`), a test
  hook that replaces the date: it is read once at start, and an invalid value
  is logged once and ignored.
- `appearance.rs` (pure) holds the look. `Appearance { seq, theme, backdrop,
  season }` is the payload of the `appearance` command and of
  `compass://appearance`. `Look` keeps it with the `seasonal` switch and the
  fixed date; `set_theme`, `set_seasonal` and `refresh(today)` return a new
  snapshot, with `seq` raised by one, only when the theme or the season
  changed (one counter for both, so the page can drop a snapshot older than
  one it holds), and `None` otherwise. `set_backdrop` does the same for the
  backdrop, which on Windows never changes after start; on Linux it follows
  [the desktop's blur](compass-ui-linux.md#the-blur-behind-the-bar).
- `settings/keys.rs` parses and checks one key and is the only place that
  does (user decision 2026-12-13). `window_key(text) -> Result<Key, String>`
  returns the canonical text (`Ctrl+Alt+Shift+Key`, modifiers in that order,
  read case-insensitively, `Control` for Ctrl, `NumpadEnter` saved as
  `Enter`), the Windows virtual key and the three modifiers, or the reason
  for a refusal, worded for a Settings row. A key is told apart by its
  virtual key and modifiers, as the window receives them: the keypad's Enter
  is Enter, and with NumLock off the keypad's 1 is End. `duplicate(...)`
  finds two names for one chord. The refusals are the keys the page needs or
  Windows takes first (user decision 2026-12-13: anything else is allowed):
  the Win key; a key that types (letters, digits, Space, punctuation, the
  keypad's operators) without Ctrl or Alt; a key that moves or edits in the
  search box (Backspace, Delete, Home, End, PageUp, PageDown, the arrows)
  without Alt; Tab without Ctrl or with Alt; the box's editing combinations
  (Ctrl+A, C, V, X, Y, Z, Ctrl+Shift+Z, Ctrl+Shift+V, Ctrl+Insert,
  Shift+Insert); Ctrl+Comma, which opens Settings; what Windows takes before
  the window (Alt+Space, Alt+Shift+Space, Alt+F4, Ctrl+Alt+Delete,
  PrintScreen with any modifiers); Pause with Ctrl, which Windows sends as
  Break (`VK_CANCEL`), so it would never match; F12 with any modifiers, kept for
  debuggers; and Alt+Numpad0 to 9 without Ctrl, which type a character by its
  code. Escape is not a key at all. Enter, the F keys, Insert and Pause may
  stand alone. The names are A to Z, 0 to 9, F1 to F24, Numpad0 to 9,
  NumpadAdd, NumpadSubtract, NumpadMultiply, NumpadDivide, NumpadDecimal,
  Enter, Space, Tab, Backspace, Delete, Insert, Home, End, PageUp, PageDown,
  Left, Up, Right, Down, Pause, PrintScreen, Semicolon, Equal, Comma, Minus,
  Period, Slash, Backquote, BracketLeft, Backslash, BracketRight and Quote.
- `settings/editor.rs` is the `Editor`, the state behind the settings view
  (issue #23). It has no Tauri or Windows type: everything it does to the
  outside goes through the `Host` trait (read and write the file, apply one
  field, preview the theme, parse, register, unregister and publish a hotkey,
  notify, log a field's problem), so its tests run on Linux with a fake host. One thread drives it
  (`compass-settings`, `shell/preferences.rs`).
  - It keeps `configured` (what the file says), `applied` (what is in
    effect, per field), `pending` (the page's edits that are not yet in the
    file), the `active` hotkey, a `revision`, the `latest` session, and the
    `errors` and `warnings` of fields (below).
    `applied` is the one a view shows, with `pending` over it; a field
    changes in effect only when `Host::apply` has worked.
  - A commit (`sync`, run on open, on a commit and on a hide) reads the file
    again, lays `pending` over it (the page's edit wins over the file for the
    same field: it is the newer intent), writes the result only if it
    differs, and then applies the difference between `configured` and
    `applied`, not between two files. A field whose apply failed (the
    registry write of autostart, say) keeps its error, the file keeps what
    the user chose, and the next commit or open tries it again. A hand edit
    made since Settings opened is kept and applied, since the file is the
    base.
  - Nothing is lost on failure. A file that cannot be read or is not valid
    JSON is not written over (the edit in progress is the user's): `pending`
    stays, the view says so in `problem`, and the next commit tries again. A
    failed write applies nothing from `pending`, keeps it across sessions and
    lists it in `unsaved` ("Not saved yet" on the page); when it happens
    after a hide, a notification says so and the theme preview returns to the
    applied theme.
  - A failure to read or save the file (`Failure`: `Read`, the file's
    problem, or `Write`, "Not saved: ...") is reported once while it lasts
    (issue #163). `failure_told` is the one last told: by the start's
    notification, by a reload's, or by `report`. `report` (after `sync`'s
    `save`) notifies it when edits are pending and Settings is closed (each
    failed hide, close or trailing edit is a new attempt to leave Settings,
    so each is told, and that notification is its log line); otherwise it
    logs it through `Host::warn` only when it differs from `failure_told`.
    `problem` cannot serve: it is what the view shows, and any readable read
    (a hotkey change's, a reload with the file missing) rewrites it without
    the failure being over. A `Read` mark ends when the file is read again;
    a `Write` mark only when a save gets through or a hotkey change writes.
    `recreate` and `flush` return the failure when the action fails, and
    their caller reports it in the action's words (one notification, not the
    generic one as well; user decision 2026-12-12) and then calls `told`; an
    action that succeeds although its save failed (`flush` with nothing
    pending, a file another process recreated) is reported by the editor.
    The flush's reply channel is a rendezvous, so a caller that has timed out
    makes the send fail and the failure stays untold.
  - Sessions: `open` starts one (`latest` plus one). `edit`, `commit` and
    `set_hotkey` carry theirs and are refused for any session but `latest`
    (the command answers `stale`, logged). A hide commits `pending` and
    closes the session but keeps it as the latest, so an edit that arrives
    after it (a toggle clicked and the window left at once: the IPC can trail
    the focus loss) is accepted and committed on the spot. `close` (the page
    left Settings' main page for the search, which is still shown) does for
    the latest session what a hide does: the session is closed, the captured
    chords are released, and `sync` commits `pending`; a trailing edit of
    that session is still committed at once, and an older session's `close`
    changes nothing. Without it the editor would stay open under the search
    until the window hid, and `reload` would wait for that. The page also
    sends it for a session whose `open` was answered after the page stopped
    waiting for it (Settings left or hidden first, or opened again since;
    [the page's machine](ui.md)); acting only on the latest session, it
    never closes a newer one. Recording
    (`record`) is accepted only while the session is open, and a request of
    an older session gets no answer at all (`None`), so the worker leaves
    the hotkey gate as it is (below).
  - Captured system chords: WebView2 never delivers the press of Alt+Space,
    the system menu's key, to the page, only its release (reproduced with
    real keys on the VM, 2026-12-11; Ctrl+Alt+Space does arrive), and the
    release cannot say which modifiers were held at the press. So the
    editor takes the press where it is exact, from Windows. `record` on,
    for the latest session while it is open, registers the chords of
    `SYSTEM_CHORDS` (Alt+Space, Alt+Shift+Space, Win+Alt+Space,
    Win+Alt+Shift+Space) as temporary hotkeys, kept in `capturing`, except
    the active hotkey's combination and any chord another program holds (its
    registration fails and it is skipped: it could not become the hotkey
    either); a press then reaches the shortcut handler as `WM_HOTKEY` with
    the modifiers held at the press, by the path the accepted hotkey takes
    while recording (`Editor::captured` gives the gate its `(id, chord)`
    list). They are released when recording ends (`record` off), before
    `set_hotkey` registers the new hotkey (so a captured chord can become
    it), on a hide and on a close; a release that fails goes to `cleanup`
    like any other.
  - A reload (`reload`, sent by the watch of the settings file) applies a
    hand edit while Settings is closed. It never writes. It does nothing
    while the view is open (the leave, or the hide, commits and reads the
    file then) or while edits are pending (a failed save: the next commit,
    open or hide retries it). A missing file is left alone: an editor may
    be between deleting the file and renaming its new copy in, and the next
    commit, open or hide recreates it. An unreadable file or invalid JSON
    keeps everything in effect and records the problem, which only its
    notification (below) logs, not each pass. A readable file
    becomes `configured`, its hotkey is adopted (`adopt_configured_hotkey`)
    and its fields applied as a commit does, without the write. Each problem
    the reload brings that was not there before (the file's `problem`, the
    `hotkey_error`, a field's apply error or warning) is notified once, so
    an invalid hand edit or an unavailable hotkey is told once and not at
    every pass: with Settings closed there is no row to show it on, so this
    stays a notification (user decision, issue #23), while the start and the
    page's own edits show their problems on the rows. The launcher's own writes and the
    watch's second pass find nothing to change.
  - The hotkey changes in this order (`change_hotkey`): parse it; read the
    file (unreadable: refuse); register the new one while the old one stays
    registered; write the file; publish the new one as the accepted shortcut
    (`Host::publish`: the gate, the tray's tooltip, the Show item's text);
    unregister the old one. A refused registration changes nothing and the
    view carries `refused` for the `hotkey` field. A failed write releases the
    new one. A registration that cannot be released goes to `cleanup` and is
    retried at the next change, commit and hide; the handler ignores it. The
    same combination as the active one registers nothing, and the file is
    written only when it names another combination, which repairs "Ctrl+K
    configured, Alt+Space active" and makes recording the hotkey already
    saved a no-op even when the file cannot be written. "The same" is the
    same native chord (`Host::same_chord`: the same modifiers and the same
    virtual key, so Ctrl+NumpadEnter is Ctrl+Enter), not the same shortcut
    id: registering the other spelling would collide with Compass's own
    registration, which global-hotkey reports as already registered. The
    active registration and its handler id are kept, for a recording and for
    a hand edit alike (`adopt_configured_hotkey`). A configured hotkey that
    appears in the file and cannot be registered leaves the active one in
    place (`hotkey_error` says both).
  - What a hotkey that cannot be registered is told (issue #158, user
    decision 2026-12-12). `Host::register` answers a `Refusal`: `Taken`
    when the plugin's error is global-hotkey's `AlreadyRegistered`
    (`RegisterHotKey`'s `ERROR_HOTKEY_ALREADY_REGISTERED`), `Failed` for any
    other error, a hotkey that does not parse included. Each carries the
    library's text, which is logged (by `adopt_configured_hotkey` only when
    `hotkey_error` changes, as every open, commit and hide tries the
    configured hotkey again) and never shown: it prints the hotkey
    with `Debug` (`HotKey { mods: Modifiers(ALT | CONTROL), key: F9, id:
    589992 }`). `refused` is "<hotkey> is used by another program" or
    "<hotkey> couldn't be registered", an empty or blank hotkey being "The
    configured shortcut"; `hotkey_error` adds "; <active> is
    active." or "; no shortcut is active.", a refused recording ends with a
    full stop, and the start notification (`start_notice`) adds "; <active>
    is active." or "; open Compass from its tray icon.". The #155 refusal
    keeps its own sentence (below). tauri-plugin-global-shortcut passes
    global-hotkey's error on as text only (`Error::GlobalHotkey(String)`),
    so `probe::refusal` recognises `AlreadyRegistered` by its text, "HotKey
    already registered: ", in that variant only; a test builds the error
    through the plugin's own conversion from the locked global-hotkey (a
    dev-dependency), so an upgrade that changes the text fails it instead
    of turning every refusal into "couldn't be registered".
  - Two messages about the hotkey, so that the main page flags only the one
    that matters. `hotkey_error` is the configured hotkey that cannot be
    registered (`adopt_configured_hotkey`): it stays until the hotkey
    changes, and it is the one that flags General. `refused` is an
    attempt that did not take: a recorded hotkey `change_hotkey` refuses,
    and a combination `taken` found held by another program (below). It is
    a `FieldNote` (issue #133: it was `hotkey_refused`, for the hotkey only,
    and now also carries the refusal of a window key's edit, with that key's
    field; the hotkey's own use `hotkey`). It is
    cleared by the next `sync` (open, commit, hide), by the start of a
    recording, by a successful change and by the next edit of any field
    (so a note the page has already dismissed, below, cannot return), so a
    refused attempt never flags a category, not even in the frame between
    leaving the page and the commit's view.
  - The window's keys in the editor (issue #133). `edit()` checks a key's
    edit (`keys::window_key`, and different from the other two keys as shown,
    that is, pending over applied; "Ctrl+P is already used for Open."): a
    refusal is `refused` for that key's field and changes nothing; an accepted edit joins `pending` like any
    other. `save()` drops all the pending key edits together when the file
    as merged with them would make two keys equal (a hand edit made while
    Settings was open; `Patch::take_window_keys`), keeps the other settings
    of the save, and says it on the row of the changed key, or by a
    notification when Settings was already closed ("Your shortcut changes
    were not saved: with the keys in the settings file, Open and Open folder
    would both be Ctrl+P."). The editor publishes the keys in effect as a
    `WindowKeys { seq, keys }` snapshot, each `WindowKey { field, text,
    virtual_key, ctrl, alt, shift, taken }`, through `Host::keys`, only when
    it differs from the last one and with `seq` plus one (`refresh_keys`).
    `refresh_keys` runs at the end of `apply_configured` (so after every
    save, failed write, reload and hotkey change), when the settings thread
    starts, and on `Message::Shown`, which `window::show` posts, so a key is
    checked each time the window shows. For each key, `taken` is a message
    when the key is Compass's own hotkey (the same chord: "<key> is the
    hotkey that shows Compass.") or when `Host::probe`, the probe of the
    hotkey field below, finds the combination registered by another program
    ("<key> is already used by another program or by Windows."), and null
    otherwise. The page shows it on the key's footer keycaps and on its
    Settings row, not as a notification (user decision 2026-12-13).
  - A field's problems are two lists, drawn on its row. `errors` is what is
    not in effect: a failed `Host::apply` (or the autostart sync at start).
    `warnings` is what took effect with a problem: `Host::apply` returns
    `Ok(Some(warning))` (the history that loaded empty from an unreadable
    file), which is kept until an apply of the field returns `Ok(None)`. `Start { file, errors, warnings, hotkey }` is what the start
    found and gives the editor: the autostart sync's failure as an error of
    `Autostart` and the history's load problem as a warning of `History`
    (`shell.rs` `setup`; if the settings thread cannot start, they go into
    the start notification instead, so nothing is lost), and two things the
    start notification has already told, the settings file's `FileProblem`
    and the configured hotkey's `Refusal`: `Editor::new` begins with
    `problem` and `hotkey_error` set from them, so the settings watch's first
    reload, sent at every start, notifies only what changed in the file
    since the start read it.
    `apply_configured` skips a field only when it is unchanged and has no
    error, so an error from the start is tried again at the next open,
    commit, hide or reload, like an apply that failed from the page, and an
    apply that works clears it. `View` carries both lists as `FieldNote`s.
    A field's problem is logged once, when it is new for the field (none
    before, or another text; issue #162): a retry that fails the same way
    logs nothing, so the start's autostart failure is in the log once, from
    the start, however often it is tried again. On a reload the notification
    that tells a new problem (above) is its log line (`ShellHost::notify`
    logs it); an open, commit, hide or recorded hotkey, which show it on the
    row, log it through `Host::warn`. A problem whose text is already
    reported for another field or the file is neither notified nor logged
    again; only autostart's apply can fail today.
  - Sealing, for an installation from the page ([`update.rs`](#rust-modules)):
    an edit accepted after the settings were saved would be lost at the
    exit. `flush(attempt)` saves and, when nothing is left pending,
    seals the editor with the attempt's id (a save that failed with nothing
    pending is only reported, see above); when edits stay pending it answers
    the reason (the `Failure`, which the installation reports) and seals
    nothing. While sealed, `edit` and
    `set_hotkey` are refused (logged, answered as stale), `record` on is
    answered false and `taken` is ignored, until `unseal(attempt)` with the
    same id: an older attempt's unseal never opens a newer one's seal.
    `SettingsWorker::flush` waits 10 s (`FLUSH_PATIENCE`) for the thread's
    answer and unseals the attempt itself when none comes. `unseal` is not
    waited for: it is queued, and the phase is published again only after
    it is (`run_install` unseals before `put_back`), so any command sent by
    a page or tray that saw `Ready` again is queued behind the unseal on the
    thread's one channel and finds the editor open, even while the thread
    is still busy with an earlier message. A failed flush leaves the field
    `unsaved`; the page asks for the current view (`settings_view`) when its
    installation fails, so the field's marker shows.
  - A combination held by another program (issue #155). Windows gives a
    registered hotkey's press to the program that registered it and not to
    the page, but still delivers the key's release, with the modifiers
    still held (reproduced with real keys on the VM, 2026-12-12). While the
    hotkey field listens, the page tracks the key-downs and modifiers it
    sees ([the page's machine](ui.md)) and sends `settings_taken { session,
    hotkey, virtual_key }` for a release whose key-down never came.
    `Editor::taken` answers `None`, changing nothing, for a session that is
    not the latest, an editor that is closed or sealed, and a key that is
    the key of a combination Compass holds (the active hotkey, `capturing`,
    `cleanup`; `Host::same_key`, which counts as one key the keys
    global-hotkey registers as one virtual key: Enter and NumpadEnter
    (`VK_RETURN`), E and NumpadEqual (`VK_E`), Pause and MediaPause
    (`VK_PAUSE`)): with Ctrl+Alt+J
    active, Alt released before J would otherwise read as Ctrl+J. Otherwise
    `Host::probe` (`windows/hotkeys.rs`) calls `RegisterHotKey(NULL, 0xB155,
    modifiers | MOD_NOREPEAT, virtual_key)`, a thread hotkey with no window
    and so nothing to pump, on the settings thread, and unregisters it at
    once. Only `ERROR_HOTKEY_ALREADY_REGISTERED` reports: `refused`
    (for the field the page names, issue #133: the hotkey's or a key row's)
    is "<combination> is already used by another program or by Windows."
    and the view is returned. It names the combination held at the
    release, which is what the probe established, not proof of what was
    pressed. Recording goes on, the captured chords stay held and the
    hotkey gate is untouched; Esc ends it as before. A free combination or
    a probe that fails is logged and says nothing. `settings_record`
    answers `RecordAnswer { recording, view }` so that a refusal cleared at
    the start of a recording reaches the page. A window key's row records
    in the page only (no `settings_record`: nothing is diverted from the
    hotkey gate, so Compass's own hotkey still shows and hides the window
    while a key row records and cannot be recorded there), and a combination
    it finds held goes through the same `settings_taken` and probe, which
    now take the row's field. The same limit applies: a release of a key
    that Compass's hotkey uses is not reported as taken, whatever its
    modifiers.
  - Each `View` has a `revision` that grows with every view built, and its
    session; the page keeps the highest it has drawn, so two answers that
    arrive out of order never redraw the older one.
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
- `windows/resize.rs` changes the window's height (issue #69). A shown window grows
  or shrinks in 150 ms (`cubic-bezier(0.2, 0, 0, 1)`), with its top fixed and
  its bottom edge moving over a page laid out once, at the taller of the two
  heights; a size set while hidden (`place`) is taken at once. Wry fits
  WebView2 to the window on every `WM_SIZE` (a subclass in wry 0.57), so a
  window resized step by step would re-lay out the page at each step, and
  the page lagged the window: measured, most frames of every expansion showed
  window with no page in it (docs/BENCHMARKS.md). So, while the window
  changes height, `windows/window.rs`'s subclass, installed after wry's and so called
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
- `windows/fade.rs` fades the whole window in on each show (issue #145, user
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
  then a climb. Windows cancelling its fade-out can still leave partial
  or briefly blank frames before the window returns at once, as it does
  on a build without the fade (docs/BENCHMARKS.md). The fade stays under reduced motion, since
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
    one setting, as are `:multi-word` and `:no-multi-word`). `:exact` turns
    fuzzy off, typed or from the setting; otherwise `fuzzy` is the typed
    switch or the setting through `fuzzy_by_default`. `multi_word` is the
    typed switch or the setting; the core decides when it applies.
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
    `completing` says what the last word is being typed as. It also carries
    the `answer` (`{ value, ghost }`) that `answer.rs` computed for the text:
    `View::new` drops it when the parse has flags, drafts included, so an
    answer and a completion never meet, and an answer that is `alone` (the
    text ends in `=`) makes the plan `nothing`, a calculation with no search.
- `completion.rs` completes that last word (issue #62): a flag name (the
  bar's names in table order, then the aliases, with a space after), the last
  extension of a `:type` list (used ones first, then every category's,
  skipping those already listed), a `:kind` (used, then `file`, `folder`,
  `any` and the categories, only values `parse_kind` accepts), or an `:in`
  folder (used folders under what is typed, then the subfolders of its
  parent; outside quotes, names with spaces are skipped). `~` is completed as
  the home folder but stays as typed. On Linux only `/` ends a folder, a
  backslash being part of a name there, and a folder is suggested only if it
  begins with exactly what is typed: the suggestion is the text after the
  cursor, so it could not correct a letter's case. Suggestions come from the same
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
- `calc.rs`, `units.rs`, `currency.rs` and `answer.rs` answer a text that is
  arithmetic, a unit conversion (issue #24) or a currency conversion (issue
  #206), for the bar's ghost. They are pure and run inside the `parse`
  command; the page never computes an answer.
  - `calc.rs` is a recursive-descent evaluator in `f64`: `+ - * /`, `^`
    (right-associative, above a sign, so `-2^2` is `-4`), `×` and `÷`,
    parentheses and signs, at most 100 characters. It gives an answer only
    when the text has at least one operator between two values (a sign is not
    one), so `42`, `-5` and `7-zip` have none. `number` reads `.` or `,` as
    the one decimal separator of a number and reports which kinds the text
    used (`Separators`). `add` is the one sum and difference: a result below
    `1e-12` that is within a few units in the last place of its larger
    operand is rounding residue and becomes 0, so `0.1+0.2-0.3` is 0 while
    `10000000000000-9999999999999` stays 1.
  - `units.rs` is one static table: each unit's names (the canonical symbol
    first), its dimension, its factor to the dimension's base unit and, for
    temperatures, an offset. A conversion goes through the base unit with
    `calc::add`, so 32 °F is exactly 0 °C. `convert` parses
    `<number> <unit> in|to <unit>` from the right, so `10 in in cm` works;
    different dimensions or an unknown unit give nothing. Data units are
    decimal (`KB` is 1000 bytes) and binary (`KiB` is 1024), the CLI's
    `--size` units. `split` is that right-to-left cut of `in|to <target>`,
    shared with `currency.rs`.
  - `currency.rs` (user decisions 2026-12-20): `Rates` is one ECB day, its
    date and each currency's rate per euro (the euro itself is implied,
    never stored). `Rates::new` is the one check, for a download and for the
    saved file alike: at least ten currencies (a floor, never the ECB's
    current membership), each code three ASCII capitals other than `EUR`,
    each rate finite and above 0. `parse_ecb` reads the ECB's
    `eurofxref-daily.xml` with `quick-xml`: exactly one `Cube time=` group,
    every rate inside it, no code twice, and that group and the document
    closed before the end, so a cut download is refused. `accept` refuses a
    day older than the one held and takes the same day again (the ECB
    corrects a day's rates under the same date). `convert` parses
    `<amount> <currency> in|to <currency>`: a sign, an optional symbol
    (`€ $ £ ¥` for EUR USD GBP JPY), one number (`calc::number`), then a
    code or symbol glued or spaced, exactly one currency on the left; codes
    match in any case among the table's and `EUR`. The value is
    `amount / from * to` through the euro, the amount itself for one
    currency on both sides. `Converted::decimals` is the minor unit: 0 for
    JPY, KRW and ISK, else 2.
  - `answer.rs`: `answer(text, region, exchange)` trims the text, takes a
    final `=` as `alone`, tries the calculator, then the unit conversion,
    then, with an `Exchange` (the rates held and today's date, `None` when
    off or nothing is held), the currency conversion, and formats the
    value: 12 significant digits without trailing zeros or digit grouping;
    from 12 integer digits (`1e11`) it is rounded to a whole number shown in
    full, which f64 holds exactly below `1e15`; no answer at `1e15` or more,
    for a
    nonzero value below `1e-12`, for a division by zero or for a result that
    is not a number. The decimal separator is the one the text used when it
    used only one kind, otherwise `region_decimal()`: the Windows region's
    (`GetLocaleInfoEx` with `LOCALE_SDECIMAL`, read at every parse), `,` only
    if the region says so, and `.` on other systems or on a failure. The
    `ghost` is the text shown after the input (` = 42`, or ` 42` when
    `alone`; no leading space when the text ends in one) and the `value` is
    what Tab puts in the box and what is copied: the number, with the
    target's canonical symbol for a conversion. Money (`money`) has its own
    rounding: the minor unit's decimals, or, below 1, enough for three
    significant digits (at most 14); a value that rounds up to 1 (`0.9996`)
    is written again with the minor unit's (`1.00`). No answer below
    `1e-12`, nor when the rounded value reaches `1e15`; `-0` is `0.00`. When
    the rates' date is more than 7 days before today, the ghost alone ends
    with ` (rates of 18 Dec)` (with the year when it is not this year's), so
    Tab and the copy keep only the amount and its code. `parse` gives today
    as the local date at each parse.
- `rates.rs` holds the exchange rates (issue #206; user decisions
  2026-12-20). `CurrencyRates`, managed by Tauri, is a `Mutex` over what is
  held (`on`, the rates, when they were downloaded and when a download last
  failed) and a `Condvar`; the lock is memory only, released before any
  disk, HTTP or logging. `current()` gives the rates only while `on`. One
  thread, `compass-rates`, reads `%LOCALAPPDATA%\Compass\rates.json` (the
  download time in Unix seconds, the date, the rates; checked by
  `Rates::new`, and an unreadable or invalid file is logged and ignored),
  then loops on `next(on, fetched, failed, now)`, pure and tested with the
  times as arguments: off waits; a failure under 15 minutes old waits out
  the rest; otherwise a download is due when none was made or the last is
  12 hours old or more, or in the future (the clock set back); every wait
  is at most an hour, so a sleep or a clock change is noticed. The download
  is `reqwest` (the version and features `tauri-plugin-updater` builds,
  with the Windows system proxy; rustls' `ring` provider installed as the
  process default when none is, as the updater does), HTTPS only, 30 s,
  the body read in chunks up to 64 KiB. `finish` takes its outcome: rates
  that parse and that `accept` takes are published and `fetched` set
  before they are saved, so a save that fails is only a warning and the
  rates are used anyway; anything else sets `failed`, keeps what is held,
  and is logged as `rates.failed` only when the attempt before had not
  failed. Publication is only the cell: an answer on screen keeps the rates
  it was parsed with until the next edit; an event re-parsing the text was
  tried in review and dropped, because re-searching resets the selection
  and an Enter deferred over that search opened the first row instead of
  the selected one. `set_enabled` (from `preferences.rs`, `Field::Currency`)
  wakes the thread and says whether `on` changed; only then does `apply`
  send `compass://reparse`, which parses the text again without a new
  search, so switching off drops a currency answer on screen at once, the
  copy of `100 usd in eur=` included, and switching on brings it back,
  while the rows and the selection stay (`refresh_searches` would search
  the same query again under a new revision, and an Enter pressed meanwhile
  would open the first row). A download already under way when the switch
  goes off finishes and is kept, never shown while off.
- `history.rs` and `frecency.rs` keep the flag values used (issue #63):
  `%LOCALAPPDATA%\Compass\ui-history.json` (per machine, not roaming; user
  decision of 2026-11-19), or the file `COMPASS_UI_HISTORY_FILE` names (the
  window scripts' own, so a check never reads or writes the developer's), per key (`type`, `kind`, `in`) a value with a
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
  empty history and a warning on the History row of Settings (`Start`, in
  [the editor](#rust-modules)), and the bad file stays where it is until the
  next save replaces it. `clear` (`history::clear`) deletes the file first
  and empties memory only once that worked, so a failed delete leaves the
  values as they are and is reported; a missing file is
  success, and with no live history (the setting off) it deletes the file
  alone. A value is recorded when an action runs on a row of a
  search that used it (`shell/commands.rs`), never per keystroke. `frecency.rs` is its
  own unit so that the history of opened items reuses it; the two
  histories keep separate files (decision of 2026-11-19). `json_file.rs` is
  the file mechanics both share: a read that tells a missing file from an
  unreadable one, an atomic save through a `.tmp` beside the file, removed
  when the save fails, and a delete that removes a leftover `.tmp` first.
- `opened.rs` keeps the items opened from the results (issue #65; user
  decisions 2026-12-19, recorded on the issue):
  `%LOCALAPPDATA%\Compass\ui-opened.json`, or `<COMPASS_UI_HISTORY_FILE>.opened.json`,
  so the one variable keeps the window scripts away from both of the
  developer's files. Per item, a path by `path_identity_key` (the latest
  spelling kept) or an app by its catalog `App.id` (never a name), a use
  count with its last time, and up to 8 picks: the folded plain query it
  was chosen for (whitespace collapsed, at most 64 characters, so a longer
  one or a filter-only search records no pick), each with a count and a
  time. 500 items; the lowest frecency goes first (ties: the older), on
  load as on record. Loading, saving and clearing behave as `history.rs`
  does, and the load problem shares the History row. `record` changes
  memory only and says whether it did; the caller saves (`save`), so the
  search can see a change before its file is written. `Snapshot` is an
  immutable copy of the items; `weights(query, now)` gives each its uses
  (`frecency::score`) and picks (the sum over its picks of frecency times
  1.0 for the same query, 0.6 when the pick's query is longer and starts
  with this one, 0.4 when it is shorter and this one starts with it,
  RustyFiles' factors). `Shared` holds the published `Arc<Snapshot>` and the
  history's token behind a lock that guards no I/O, so neither the search
  worker nor an action waits for a load, save or delete.
- `search.rs` runs a search ([the search flow](ui.md#the-search-flow)). `run` parses the text
  (`query_syntax::parse`, with today's local date and the profile folder),
  turns a plan that sends nothing into its outcome (`Empty`, `Invalid`, or an
  `ok` reply with no rows and the note for `NoMatch`), and sends the request
  with `compass_service::request_with_timeout` and a total deadline of 2 s;
  the parse's notes are added to the reply's conditions. `Searcher` is the
  one worker thread and its waiting jobs: the newest search and the newest
  probe, a search first. A search job reads `LiveOptions` once, when it
  starts (the `limit`, `fuzzy`, `multi_word` and `windows_settings` in effect, a `Copy` value
  under one lock, with a `generation`), never field by field, and its `SearchReply` carries
  that generation. `LiveOptions::update` raises the generation only when a
  value changed; the page drops an answer made with older options
  ([the search state](ui.md)). `parse` reads the options once too. `probe` sends `Request::Status` through
  `request_with_timeout`, only to know whether the service answers
  (issue #21); it classifies the error by its type, as a search does, and
  never adds a pipe operation. `ServiceLog` logs only each change of whether
  the service answers, never a query: an error the service returns for a
  request may quote it, so an error reply only counts as an answer. `merge`
  scores the service's rows never above the row before them (`previous`),
  so the service's order survives a recency bonus that the time of scoring
  moved by a point; the rows the service adds from `also` are scored on
  their own. Each item gets its lift (`Lifts`, from the snapshot the job
  took with its options; the constants are at the top of `search.rs`, and
  [the search flow](ui.md#the-search-flow) gives the curves, the recovery
  through `also` and why the top `limit` stays exact). An app is scored as a shortcut named after it in the
  public Start Menu (`Programs\<name>.lnk`, then each of its `keys`, then
  each word of its name; the name and keys also as abbreviations,
  `score_initials`, keeping the better score), so it earns the application and Start Menu
  bonuses on the index's scale. The `.lnk` is part of the scored name, so
  with several words `firefox lnk` finds a catalog-only Firefox; this is
  inherited from single-word scoring and pinned by a test.
- `windows_settings.rs` (issue #28; pure) builds the pages of Windows
  Settings, and the single settings on them, from the catalogue Windows
  Settings searches: `%WINDIR%\ImmersiveControlPanel\Settings\`
  `AllSystemSettings_{GUID}.xml`. It is an undocumented file, read in the
  three shapes seen (builds 22621 and 26300): `<Node Type="...">` in a
  `<Path>`, `<PageID>`, `<GroupID>` and `<SettingID>` in a `<Path>`, and the
  same tags with no `<Path>`. Each page (or category, `PageGroup`) starts a
  `Place`, whose target is its setting, else its innermost group. An entry
  with a `<DeepLink>` is a classic Control Panel tool and is skipped: those
  are command lines, some of tools Windows no longer has, and the Control
  Panel itself gives better entries (below).
  - **Identity:** the first place, `<page>` or `<page>/<target>`. Windows
    lists up to 15 variants of a destination, each behind feature flags that
    cannot be evaluated, so the entries of one destination are merged: every
    distinct name, search word and place is kept. No target was found under
    two first pages, and no destination had two symbols, on either build. If a
    build reorders the places of an entry, its history is lost.
  - **Opening** (`requests`, `actions::open_setting`): the Settings app is
    started through `shell:AppsFolder` with `page=<id>`
    (`pagegroup=<id>` for a category) and `&target=<id>`, as Windows'
    own search does. This is not documented either. Settings ignores a whole
    request when it lacks the page or the target (a single `page&target` did
    nothing for 14 of 40 settings on the VM), reports success all the same,
    and stays on the last request it accepted. So the pages are asked for
    first, last place to first, then the targets in the same order: it ends on
    the control, else on the page. The sequence ended where it should in 24
    runs of 24, with Settings closed and open. It is best effort: Windows
    promises no order, and a setting this PC does not have leaves Settings
    where it was. A mutex keeps two sequences apart.
  - **Ids** hold only letters, digits, `_`, `.` and `-`, so they cannot add
    a parameter, and a row's path (`settings:<id>`) is only looked up in the
    catalogue, never turned into arguments.
  - **Symbols:** each entry names a glyph and its font. `Segoe Fluent Icons`
    and `Segoe MDL2 Assets` are installed; `Settings Fluent Icons` is a file
    of the Settings app, served by the `icon://` handler at one fixed route.
    Any other font, or that file missing, gives the gear.
- `windows_settings/control_panel.rs` (issue #232; pure) makes the Control
  Panel's tools and tasks `WindowsSetting`s of the same list, so the switch,
  the merge, the lifts and the `settings:` paths need no second case.
  `Destination` tells the two apart, and `kind` gives `Page`, `Tool` or
  `Single` (a task is a single setting).
  - **Source:** what the Shell lists in two folders, "All Control Panel
    Items" and "All Tasks" (the "god mode" folder): name, search words
    (`System.Keywords`) and, for a task, its tool (`System.ApplicationName`).
    On a PC with build 26300, 37 tools and 199 tasks.
  - **Identity:** the item's own GUID, `::{...}` for a tool and `{...}` for a
    task. 197 task GUIDs were the same on builds 22621 and 26300.
  - **Opening** (`actions::open_item`): no task can be found again from its
    name (`SHParseDisplayName` refuses all of them), so the item ID list the
    Shell gave is kept, 179 KB for all, and given back to `ShellExecuteExW`
    with `SEE_MASK_IDLIST`. On the VM 236 of 239 entries opened, two waited
    for an administrator's consent and one failed. The bytes are checked to
    be a whole list (`is_item_list`: each entry starts with its size in two
    bytes, and a size of zero ends the list) before the Shell reads them.
  - **Left out:** items of other programs' `.cpl` files, which the tools'
    folder lists under a bare `{...}`, new each time, and the tasks' folder
    not at all; the item without a name, whose name is its parsing name; a
    task named like any tool listed (Device Manager is also a task, of
    Devices and Printers); Windows Tools and Task Manager's task, which the
    Start menu has as apps.
  - **Search words** shared by more than `COMMON_WORD` tasks are dropped:
    words such as `setup`, `change` and `of`, each kept for dozens of tasks.
  - **Icons** are the Shell's ([shell icons](#shell-icons)), so `symbol` is
    `None`.
- `windows/settings_pages.rs` reads it once per process, on a thread of the
  lowest priority, and publishes an `Arc`: about 0.8 s for the 3,148 names
  to resolve (`SHLoadIndirectString`), 3.5 s the first time after a start
  of Windows. Nothing waits for it and nothing is searched again when it
  ends. The files are tried from the largest: the names carry a GUID that
  changes between builds (hard-coding it broke Open-Shell on 24H2), and the
  largest held every name but five that the Settings app itself shows. The
  file used and its number of settings are logged. With
  `COMPASS_UI_CATALOG_FOLDER` the files are read from that folder, where a
  name can be plain text. It starts at launch, or when the
  `windows_settings` switch is first turned on. The Control Panel is listed
  after that, in about 0.1 s (the first time after a start of Windows, 0.4 s
  on a PC and 0.9 s on the VM), and published with it a second time, so a slow
  or stuck `.cpl` file never holds Windows Settings back; with
  `COMPASS_UI_CATALOG_FOLDER` it is not listed.
- **Ranking of settings** (`find_settings` in `search.rs`; user decisions
  2026-12-23): a setting is scored with the same `Scorer`, as a folder of
  its name one component deep, so it earns no application, recency or
  exact-name bonus. `PAGE_BONUS` puts a page above the best ordinary file of
  its class and below a Start menu app; `SETTING_PENALTY` puts a single
  setting, at -130, below ordinary files. The best-scoring name is the one
  shown. When no name matches, the words of a page's names are tried alone,
  as an app's are, then the search words, without typos (hundreds of hidden
  words would match a short text by typo) and `2 * CLASS_STEP` lower; a
  negative score is kept. The top `limit` stays exact: every setting is a
  candidate and no file's score changes. A Control Panel tool is scored as a
  page and a task as a single setting (issue #232).
  - A tool named exactly as the query would win over the page, since "Mouse"
    is a better match than "Mouse settings", but the page comes first (user
    decision 2026-12-23). `put_the_page_before_its_tool` takes the best page
    whose shown name holds the query and gives both the page's score or the
    tool's less one class, whichever is higher; the order of the kinds does
    the rest. The tool's score is a floor because in other languages the page
    matches less well ("Impostazioni del mouse"): at the page's own score,
    files that only start with the word would push both out of the list. Only
    the name shown counts: a page that matches by a hidden word, by typo or
    with the words apart leaves the tool alone. It runs before the lifts, so
    a pick still wins.
- `drag.rs` keeps the numbers of the presses, for both systems, and
  `windows/drag.rs` drags a file or folder row out of the window (issue #192, user
  decisions 2026-12-23): a native OLE drag with the Shell's data object
  (`SHCreateItemFromIDList`, `BHID_DataObject`) and `SHDoDragDrop` with no
  window and no drop source, so that the Shell provides the drag image and
  the source. Copy, move
  and link are offered. Compass never deletes the source: Explorer and the
  desktop move files themselves (the optimized move), and a target that
  expects the source to delete ends with a copy.
  - Where the loop runs. On a thread of its own, `compass-drag`, a
    single-threaded apartment started with the window. `SHDoDragDrop` is a
    modal loop, and a target that takes a drop synchronously holds it until it
    is done: on the UI thread no search reply, hotkey or other event of tao's
    loop got through meanwhile (measured: a reply 4.9 s late against a target
    that took 5 s). The thread stays for the life of the process and dispatches
    its messages while idle, since a target may keep the data object after the
    loop has returned. It is woken by an event (`event_bell.rs`), not by a
    thread message, which a modal loop nested in it would take and drop.
  - Input. The loop reads the mouse button from its own thread's input state,
    which never saw the press. For the length of a drag the thread attaches its
    input to the window's (`AttachThreadInput`) and, since attaching resets
    the key state, writes back the buttons and modifiers that are held. While
    attached the two input queues are one, so this lasts only from the final
    check to the reading of the drop's effect.
  - Preparation. The command checks the path and parses it into an item ID
    list on a blocking thread, where a slow disk or share may take its time.
    The drag thread builds the data object from the list and attaches, then
    checks again, right before the loop, that the drag is still wanted: the
    press is the newest one and not cancelled, no show or hide happened since,
    the primary button is still down (else the loop would drop at once under
    the pointer) and the launcher is still in the foreground.
  - Press numbers. The page numbers each press before any call and sends the
    number with `drag` and `drag_cancel`, so a cancellation that overtakes its
    drag still stops it, and a late one never stops a newer drag. A press is
    admitted once. One made while a drop is still running is refused for good,
    with a sentence for the error row.
  - Outcome. A drop is an effect of copy, move or link, or, for a target that
    moved the file itself and answered none, the move it recorded in "Logical
    Performed DropEffect". After a
    drop the window hides and the item is recorded like an opened one;
    otherwise it hides only if another window has taken the foreground.
    Neither hides a window hidden or shown again meanwhile. While the loop
    runs and the button is held, losing focus does not hide the window; once it
    is up the target has the drop, and taking the foreground hides it as usual.
  - The launcher takes no drops, so that a release over it is never one: the
    loop's drop target (`drag_and_drop(false)`), wry's (`dragDropEnabled:
    false`) and WebView2's (`SetAllowExternalDrop(false)`, or a dropped file
    would be opened in the page) are all off.

- `windows/event_bell.rs` is an auto-reset event whose wait dispatches the thread's
  window messages meanwhile, as a single-threaded apartment needs: the
  doorbell of the icon workers and of the drag thread.
- `windows/actions.rs` is what a result can be asked to do: `open` (`ShellExecuteExW`
  with the default verb and the item's folder as working directory; "Open
  with" when nothing is associated; a cancelled prompt is not an error),
  `reveal` (`SHOpenFolderAndSelectItems`; files, folders and drive roots) and
  `copy_path` (the clipboard as `CF_UNICODETEXT`, prepared before the clipboard
  is emptied, with a few retries when another program holds it). A path that no
  longer exists is reported before the Shell is asked, since the index can be a
  moment behind the disk; any other problem (access denied, say) is left to
  the Shell, since the item may still be there. A relative path is refused
  (it would resolve against the launcher's own folder). So is a path Windows
  may take for another (`is_misread`, issue #245), before anything else is
  asked: opening `folder.\run.cmd` ran `folder\run.cmd`, and no route through
  the Shell reaches the right file (it refuses `\\?\` paths, or drops the dot
  all the same). Refused are a last name that `std::path::absolute` changes (a
  dot or a space at its end, a device name such as `nul`), a folder above
  ending in a dot, and one ending in a space only when the folder without it
  exists, or that cannot be told: with no such twin Windows finds the right
  file, and these folders come from Macs and network drives (user decision
  2026-12-23). `open` passes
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
  building the text fails. The Shell and the clipboard get the exact units of a name
  that is not Unicode ([its text](compass-core.md#names-that-are-not-unicode-nativers)),
  and the error row shows U+FFFD.
- `index_status.rs` (issue #70, pure but for the request) asks the service for
  a `Status`, takes out what the client recognises (`settle_status`, as
  `compass status` does) and gives each condition to the innermost volume its
  path is in, by path identity; the rest belong to no volume. It uses the
  existing request, so nothing was added to the pipe. An older service sends
  no volumes, and its warnings come as conditions of no volume.
- `windows/drive_names.rs` reads a drive's label and file system for that page from
  the launcher, as the signed-in user: the service does not send them. Only
  the root of a removable, fixed or RAM drive is asked, never a share, so no
  network name is resolved. A fixed drive with no label is "Local Disk", as
  Explorer calls it. The look is a `Bounded` one
  ([the service crate](compass-service/README.md#crate-root-and-portable-modules)):
  a drive that hangs costs 1 s and leaves the names out.
- `shell_icon.rs` serves Windows shell icons to the page through the
  asynchronous `icon://` URI scheme ([shell icons](#shell-icons)). It holds
  the request (`parse`, `Key`, `Icons::handle`, the response) and the LRU
  caches; `shell_icon/workers.rs` the queue, the supervisor and the abandoned
  workers (generic over `Extractor` and `Doorbell`); `windows/icons.rs`
  the Win32 side (`Shell`, `shell_icon_png`, `Bitmap`, `straighten`,
  `encode_png`).
- `catalog.rs` and `windows/apps/` are the per-user application catalog (issue #16), merged into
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
  `Source`. `apps/shell.rs` is the Shell side, and `CatalogHandle`
  (`catalog/handle.rs`) runs it on its own thread. For the window scripts, `COMPASS_UI_CATALOG_FOLDER`
  (`apps::shell::FIXTURE_VARIABLE`) names a folder that replaces the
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
  before. A build logs the item problems that are new since the last build
  that completed (`CatalogReports`, counted per occurrence: a problem that
  disappears and returns is logged again). A build that aborts (no COM
  apartment, a panic) sets `Catalog::failed`, is logged once while it
  lasts, and leaves what the log remembers of the items as it was.

  `windows/watch.rs` waits on change notifications for the Start Menus, Quick
  Launch, the desktops, the execution aliases, and `%LOCALAPPDATA%\Packages`,
  which gets a folder for each package registered for the user. Files and
  folders created, deleted or renamed count everywhere; a file written
  counts too, except in `Packages`, because a shortcut edited in place (a
  new target or arguments) keeps its name. Saving a document on a desktop
  therefore asks for a rebuild too, which is harmless. Windows may report a
  folder's own write time up to about 2 s after the files written in it
  (1.7 s measured), so the count of rebuilds is a matter of timing, and a thread
  that stands still can split a burst too: the watcher's tests count them on `Schedule`
  alone, with a made-up clock. After a change it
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

  `spawn` takes the name of its thread: the catalog's watcher is
  `compass-catalog-watch`, and the settings thread starts a second one,
  `compass-settings-watch`, on the settings file's folder (names and writes,
  no subtree; `shell/preferences.rs`).
- `shell.rs` builds the application and owns its behaviour. `shell.rs` itself
  holds the start (`run`, `setup`, the log, `notify`, the startup `Look`,
  behind a `Mutex` since the theme and the season can change while it
  runs, and `change_look`, below); `shell/window.rs` the window (placement, show, hide, `set_view`), with
  its creation, the Win32 subclass, the Acrylic and WebView2's memory target in
  `windows/window.rs`; `shell/hotkey.rs` the hotkey's first registration, its
  handler and the hotkey gate; `windows/hotkeys.rs` the `RegisterHotKey` probe
  for a combination another program holds and the comparison of two
  shortcuts' keys; `windows/tray.rs` and `windows/autostart.rs` what their names
  say; `shell/preferences.rs` the settings thread, the commands of the settings
  view and the settings file's opening; `shell/commands.rs` the page's other commands and `Bar`:
  - the launcher's log (issue #20), started first: `compass-log` writing
    `%LOCALAPPDATA%\Compass\logs\compass-ui.log` (1 MiB, one rotated copy;
    local, not roaming, because it describes one machine), mirrored to stderr
    in development builds. It records the start (version, settings file,
    hotkey registered), every notification at its severity, each change of
    whether the service answers, action failures (`action.failed`, with
    their paths), and catalog, tray, border and icon failures. It never
    records what is typed. A failure that repeats is logged once while it
    lasts (`compass_log::Recurring`: when first met or when its text
    changes, and again only after the operation has succeeded once): the
    window's placement and hide, the WebView2 memory target, the history
    save and the start of an icon worker. An install whose hide cannot be
    posted to the UI thread reports that in its own result only, not also
    in the log;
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
    above), emits `compass://shown` and posts `Shown` to the settings thread,
    which checks the window's keys again ([the editor](#rust-modules)). The
    size is set after the move, so that it follows the new monitor's scale,
    and at once (`resize::set_now`), which also stops a growth that was under
    way when the window was hidden. The
    window is `resizable` only because a non-resizable undecorated window
    keeps an 8 px dialog frame where the Acrylic shows untinted, so
    `forbid_resizing` destroys the edge drag strip Tauri adds to resizable
    undecorated windows (`TAURI_DRAG_RESIZE_WINDOW`) and subclasses the
    window so that every sizing hit test answers `HTBORDER` (dragging an edge
    used to shrink the window); a failure there is only logged. The same
    subclass drops `SC_KEYMENU`, the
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
    retrying and drops what it was waiting to do, ends the settings view's
    session (bumps the hotkey gate's `hide_epoch` and posts `Hide` to the
    settings thread, `shell/preferences.rs` below: pending settings are
    saved), and sets WebView2's memory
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
    `COMPASS_UI_CATALOG_FOLDER` (the fixture catalog, above) and
    `COMPASS_UI_HISTORY_FILE` (a history of their own, `history.rs` above).
    `COMPASS_UI_TODAY` (`YYYY-MM-DD`, `season::TODAY_VARIABLE`) replaces
    today's date for the season, so `festive.mjs` can show the Christmas look
    in any month; it is read once at start.
    For the same scripts, `COMPASS_UI_DEVTOOLS_PORT` opens WebView2's DevTools on that port: the
    window is created at setup (`"create": false` in `tauri.conf.json`) from
    its configuration, with wry's default browser arguments
    (`browser_arguments`: an explicit list replaces them, and WebView2 no
    longer honours `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` beside them, issue
    #9) plus `--remote-debugging-port`; an invalid port is only logged.
    WebView2 always starts with `--disable-gpu`
    as well: the page draws in software, and the GPU process, the largest
    share of the resident tree, shrinks from 58 to 74 MB to 13 MB (issue #4,
    BENCHMARKS.md);
  - the look (issue #204): `change_look(app, change)` locks the `Mutex<Look>`
    (`appearance.rs` above), applies the change with today's local date and
    emits `compass://appearance` with the new snapshot when it returns one.
    It is called by `window::show` before `compass://shown`, so the season
    follows the date at each show and not while the window stays open (a
    window left open over midnight keeps its look until the next show); by
    the theme's apply and preview in `shell/preferences.rs`; and by the
    `seasonal` field's apply. Setup builds the `Look` from the settings, the
    backdrop, the fixed date (`fixed_today`, which logs an invalid
    `COMPASS_UI_TODAY` once) and today's date;
  - the commands of [between page and Rust](#between-page-and-rust): `search` hands the page's text to the `Searcher`
    started at setup with the shared `LiveOptions` (the settings' `limit` and
    `fuzzy`, which the settings view changes while it runs; the answer goes
    out as `compass://results`; if the worker thread cannot start, a
    notification says searching is unavailable); `parse` (asynchronous, off
    the UI thread) returns the `View` of a text with its completion and its
    answer (`answer::answer` with `region_decimal()`), from the
    managed `Bar` (the same `LiveOptions`, the profile folder, both
    histories unless `history` is off, kept with a `revision` behind one
    `Mutex` under which they are also loaded, saved and deleted, so that the
    setting can drop them or load them again (`set_history`) and a clear and
    a record stay in order; the `opened::Shared` the `Searcher` reads, which
    the `Bar` publishes after every change of the opened items in memory and
    before any file is written; and the folder lister, absent
    when its thread cannot start: no folder suggestions); `probe` asks the `Searcher`
    whether the service answers (answered as `compass://service`);
    `set_view` resizes the window between the bar, the bar plus rows and
    footer, the settings view (the height of the results, `expanded_height`)
    and the bar plus the alert (`resize.rs`, above); `open`, `reveal`
    and `copy_path` run an `actions` function on a blocking thread and hide
    the window when it worked, or reject with the reason when it did not; for
    an app row, `reveal` and `copy_path` act on the app's program (`AppProgram`),
    and `reveal` of a packaged app, which has none, or of an app no longer in
    the catalog is an error; `copy_text` puts a calculation's answer or the
    details of the Index status page on the
    clipboard (`actions::copy_text`, the function `copy_path` also uses) on a
    blocking thread and rejects with the reason; it does not hide the window
    (the page does, once the copy has worked and nothing has changed), is not
    a pipe operation and records nothing in the histories;
    `act` takes the current `Showing` (`shell/window.rs`, a number that every
    show and hide changes) before anything else, and hides the window when the
    action worked only if it is still that one: an action that ends late leaves
    alone a bar that was closed and opened again;
    `act` reads the history's token from `opened::Shared` when the command
    starts, before the action is queued (the `revision`, or none while
    `history` is off, published with every change of either), and when the
    action worked records,
    on a blocking thread (`Bar::remember`), the row's item (an app row by
    its catalog ID, nothing if the app is gone; a file or folder by the
    row's path, not the program an app's reveal or copy acted on) with the
    pick of the search's plain query, and the values that search used,
    logging only the fact of a failed save, never the text. It records
    nothing when the token is no longer the `revision`, compared under the
    mutation lock: a Clear history, or the setting switched off or on,
    while an action was running is not undone by it. The opened items are
    published before either file is saved. The completion's recent values
    take that lock with `try_lock`: a parse that meets a save or delete
    goes without them. An
    "Open with" chooser or a UAC prompt that the user cancels counts as a
    use and a pick, as it counts for the flag values: Compass cannot tell
    it from an item opened by mistake and closed at once either. The
    tray's "Clear history" (disabled when `history` is off) deletes both
    files and shows a failure in a notification (`platform::notify`, which
    does not log it again after `Bar::clear_history`); it runs
    `commands::clear_history` on a blocking thread, which the page's
    `clear_history` command also runs and whose failure it returns. That
    clears both (`Bar::clear_history`: each store empties only if its own
    delete worked, and the error names what failed), raises the
    `revision`, publishes, and then raises the search generation
    (`LiveOptions::refresh`, sent as `compass://options`), so a reply ranked
    with the old history is dropped and the page searches again; switching
    `history` does the same;
    `open_settings_file` is the tray's "Open settings file" and the link of
    the same name on the Updates page: it hides the
    window and asks the settings thread (`OpenFile`, queued behind the
    hide's commit) to recreate the file if it was deleted
    (`Editor::recreate`, the settings in effect with the page's edits) and
    open it, with a notification on failure ("Cannot recreate <path>: ...",
    the failure's only report). The settings thread is the
    only writer of the file while it runs: a second writer would race it on
    the same temporary file. Only when that thread could not start does the
    tray recreate the file itself, from the settings read at start
    (`SettingsFile::saved`). The footer's gear and the gear the fatal screen
    now has open the settings view instead, which is a page state and no
    command (the settings must work with the service down), as do Ctrl+, and
    the update button beside each gear;
  - what the start finds is told where it belongs (`setup`). Notifications
    remain for the settings file's problem (also given to the editor, so the
    watch's first reload does not tell it again), the hotkey fallback or no
    hotkey, searching unavailable and the settings unavailable. The history's
    load problem and the autostart sync's failure go to the editor as
    `Start` and show on their rows ([the editor](#rust-modules)); if the
    settings thread cannot start, they join the notification that says the
    settings cannot be changed. The window's edges not locking and an
    invalid DevTools port are only logged (user decision 2026-12-12: the
    user can act on neither);
  - the hotkey toggles the window; at start registration tries the candidates
    in order (`register_hotkey`), logs each failure with the library's text
    and the hotkey finally registered, and the notification says why the
    configured one failed and what is active (`start_notice`: "Ctrl+Alt+F9
    is used by another program; Ctrl+Alt+Space is active.", issue #158); a
    fallback's own failure is in the log only. The fallbacks are for the
    start only: a hotkey chosen in the settings view is registered as typed or
    refused;
  - `shell/preferences.rs` is how the settings view reaches the running
    launcher:
    - `HotkeyGate` (`shell/hotkey.rs`) is the state the shortcut handler (`on_hotkey`) reads: the
      `accepted` shortcut (its id and text, behind a small mutex that is only
      copied), `hide_epoch` (bumped synchronously by every native hide,
      starting at 1) and the recording, one `Recording { epoch, session,
      attempt, captured }` behind a mutex (`captured` being the `(id, chord)`
      list of the system chords the editor holds for it). Only the accepted
      shortcut toggles the window; any other registration is a leftover. A
      press of the accepted shortcut or of a captured chord while the window
      is visible and the recording's `epoch` equals `hide_epoch` is not a
      toggle: it goes to the page as `compass://hotkey-recorded`, carrying a
      `RecordedHotkey { session, attempt, hotkey }` (otherwise Windows would
      hide the window under the recorder). `Record(true)` stores the epoch its
      session was opened in, so a `Record(true)` queued behind a native hide
      holds a stale epoch and never diverts a press. `Record(false)` and
      `SetHotkey` of the latest session, `Hide` and `Close` clear the
      recording; `Record` and `SetHotkey` of a session that is no longer the
      latest leave it alone: a late `Record(false)` of an earlier session
      would otherwise stop the recording that the open page shows, and the
      next press would toggle the window under it. The page's `attempt` is
      kept so that a press queued for a cancelled attempt is told from the
      next one's ([the page's state machine](ui.md)).
    - `ShellHost` is the `Host` of the `Editor`. A write also tells
      `SettingsFile` what was saved. Applying a field: the theme
      (`set_theme`: the window's theme and `change_look`, which is also the
      preview); `seasonal` (`change_look` with `Look::set_seasonal` and
      today's date: the look is applied and the event sent when the season
      in effect changes); `limit` and `fuzzy`
      (`LiveOptions::update`, and `compass://options` with the new generation
      only when a value changed); `autostart` (`autostart`, the installed
      copy only, as at start); `history` (`Bar::set_history`, which drops
      both histories or loads them again, a load problem being the apply's
      warning, then `refresh_searches`, and the tray's Clear history item is
      enabled or not); `updates`
      (`Updates::set_automatic`). `notify` is `shell::notify` (each line
      logged, then shown); `warn` only logs. `Host::probe` is `windows/hotkeys.rs`'s
      `RegisterHotKey` probe; `same_key` compares the keys of two parsed
      shortcuts and `same_chord` their modifiers too (`hotkeys::same_chord`);
      `register` turns the plugin's error into a `Refusal`
      (`probe::refusal`). The three key fields apply nothing: `Host::keys`
      replaces the snapshot held in `KeySnapshot` (a `Mutex<WindowKeys>`
      held only to replace or clone it) and emits `compass://keys` with it.
      `shell.rs` seeds `KeySnapshot` at setup from the settings read,
      unprobed (`seq` 0, nothing taken), and the `window_keys` command
      returns the current one, so the page, which cannot be sure to have
      been listening when the first event went out, pulls it after
      subscribing.
    - `SettingsWorker` runs the `Editor` and the `ShellHost` on the
      `compass-settings` thread, fed by an `mpsc` queue of messages (`Open`,
      `Edit`, `Commit`, `Close`, `Record`, `Taken`, `View`, `SetHotkey`, `Flush`,
      `Unseal`, `Hide`, `Reload`, `OpenFile`, `Shown`), each with a reply channel
      where the caller wants an answer. `Reload` is sent by the watch of
      the settings file (below), not by a command. The reason is the
      global-shortcut plugin: registering and unregistering post to the main
      thread and block the caller until it has run them. Code that held a
      lock while calling the plugin, with the UI thread waiting for the lock
      (a hide, the shortcut handler), would deadlock. So the state is owned by
      one thread and no lock is held across its work, and the UI thread never
      waits for it: native `hide_window` bumps `hide_epoch` and posts `Hide`,
      and the handler only copies `accepted` and the recording, each behind a
      small mutex that is never held across a call, and reads `hide_epoch`. Messages
      are handled in the order sent, so a hide is processed before the next
      show's `Open`. The commands are `async`: they send, and await the reply
      on a blocking task, so no Tauri worker waits either. The thread is
      started last at setup (it uses the tray and `Updates`); if it cannot
      start, a notification says the settings cannot be changed.
    - `SettingsWorker::start` also watches the settings file's folder with
      `windows/watch.rs`'s watcher (`watch_file`, thread
      `compass-settings-watch`; names and writes of the folder, not a
      subtree; `RELOAD_TIMING`: a change settles for 300 ms, a second pass
      comes 10 s later, the folder's name is checked every 60 s). Its
      `changed` callback sends `Reload` to the settings thread, so that
      thread stays the only reader and writer of the file. Its `opened`
      callback sends one `Reload` too, so a save made between the start's
      read and the watch's opening is applied. A watch that cannot start is
      logged, and hand edits then apply when Settings opens.
    - The commands are `settings_open`, `settings_edit`, `settings_commit`,
      `settings_close`, `settings_record`, `settings_taken`, `settings_view` and
      `settings_set_hotkey` (the session's messages), `window_keys` (the
      snapshot above, synchronous, no thread involved), `clear_history` and
      `check_updates` (the tray's actions, now `async` and answering the
      page), `install_update`, `update_status`, `open_settings_file` and
      `open_log_folder` (`actions::reveal` of the log file). The settings
      worker's `flush` and `unseal` are called by `update.rs` through
      `shell::flush_settings` and `unseal_settings`, not by a command;
  - the tray (Show, Open settings file, Clear history, the update item, Quit;
    left click shows) names the active hotkey in its tooltip, and the Show
    item its accelerator, both changed when the hotkey changes
    (`Host::publish`); its icon is the
    dial alone, edge to edge (`icons-tray-source.svg`), in the smallest size of
    16, 20, 24 and 32 px that is at least the system's small-icon size
    (`tray_icon`), so it is not shrunk from the app icon with the app icon's
    margins. Linux has [the same menu](compass-ui-linux.md#the-tray-icon) where the
    desktop has a tray;
  - autostart (`compass_service::startup`: an `HKCU` Run entry with
    `--hidden`, for this user even when the launcher runs elevated) is synced
    to the setting only for an installed copy (a build run from `target` would
    otherwise register itself at every start), at start and when the setting
    changes in the settings view, and an
    entry switched off in Task Manager stays off; a launch without
    `--hidden` shows the window at once;
  - on Windows 11 (build 22000 or later, `WINDOWS_11_BUILD`; DWM Acrylic lags
    while resizing before it) the window gets an Acrylic effect,
    and its theme is set when the settings force light or dark.
- `windows/update.rs` updates the launcher (issue #88) through `tauri-plugin-updater`,
  from Rust, on its own threads; the page shows its state and asks it to
  check and install, through commands ([between page and
  Rust](#between-page-and-rust)). User decisions (2026-11-24): automatic
  checks a minute after start and then about daily (an hourly look at the
  wall clock, so sleep counts), off with the `updates` setting, and always
  on request from the tray or Check now in the settings view; the update is
  downloaded before it is announced; installing waits for the user's
  choice. User decisions (2026-12-12), which replace "the announcement is a
  notification and the tray item, never the window" and "the Updates page
  offers no installation": a ready or available update is announced in the
  window only, by the update button beside the gear and the Updates page,
  and by the tray item; there is no notification for an automatic find or a
  restored download; the page installs, as the tray does. The feed
  is `compass_service::release::feed_url` (the latest GitHub Release's
  `latest.json`, or `COMPASS_UPDATE_FEED` for tests), so the CLI reads the
  same one.
  - The tray item shows the `Phase`: "Check for updates", "Checking for
    updates…", "Downloading x.y.z…", "Install Compass x.y.z and restart",
    "Download Compass x.y.z…" or "Installing Compass x.y.z…", enabled only
    where choosing it does something; a check, download or installation runs
    one at a time. `Restoring` (the phase at start, until the cached update
    has been read) reads as checking and `Preparing` (an installation's
    first steps) as installing.
  - `UpdateStatus` is the `Phase` without its labels, tagged by `state`:
    `idle`, `checking` (`Restoring` too), `downloading` with `version` and
    `progress` (a percent, null while the size is unknown), `ready`,
    `available` and `installing` (`Preparing` too), the last three with
    `version`. It travels as an `UpdateSnapshot { seq, status }`: every
    publication, a phase change or a change of the percent, raises `seq` and
    builds the snapshot under the lock that holds the phase, and
    `compass://updates` and `update_status` both carry one; the page keeps
    only a higher `seq`, so a snapshot answered late never replaces a newer
    one. The page asks `update_status` once its listeners are registered
    (`subscribe`'s `ready`), so nothing published between the snapshot and
    the registration is lost.
  - One admission, one ordered publication. A phase changes only through
    `transition`, one function under the phase lock whose closure decides
    from the current phase (`admit_check`, `admit_install`, pure and
    tested), so a decision and its change are never split by another thread.
    No lock is held across a tray call or an emit: `MenuItem::set_text` off
    the UI thread waits for it, and the synchronous commands read the phase
    on it. The
    tray item is set by one callback posted to the UI thread per
    publication, with `(seq, label, enabled)`; `TrayApplier` applies it only
    when `seq` is above the last applied, setting the text and the enabled
    flag together, because each call marshals to the UI thread on its own
    and an older publisher could otherwise disable the item after a newer
    one labelled it. A change of the percent publishes a snapshot and never
    the tray (`percent`: none without a total, clamped to 100, reset at each
    phase change).
  - A check returns a `CheckOutcome`: `latest` (with the running version),
    `found` (the version), `failed` (the message) or `busy` (a check, the
    restore, a download or an installation is under way, so nothing was
    started). Who asked decides what is said (`Trigger` and `notice`, pure
    and tested; the tray's texts are in `crate::update`, shared with Linux). `Trigger::Tray` notifies: `latest` as info; `found` as info
    `update.available` (ready to install from the tray or Settings, or where
    to get it for a copy the setup does not own); `failed` as an error
    `update.failed`. `Trigger::Page`, the `check_updates` command (async, on
    a blocking task), returns the outcome to the page and says nothing
    itself, failures included: the page shows it on the Updates row.
    `Trigger::Automatic` only logs: a failure as a warning `update.failed`,
    a find as `update.available` info.
  - The automatic checks follow the `updates` setting while the launcher
    runs. The scheduler thread always starts, once the cached update is
    restored, and
    waits on a `Condvar` with the time to its next look; `set_automatic`
    stores the setting (on only in an installed copy) with a generation
    raised by every change, and wakes it. The scheduler decides its next
    step (`next_step`, pure and tested) and starts waiting under the same
    lock it read the setting under, so a change made between the two cannot
    be missed and leave it asleep for an hour; after a check, which runs
    without the lock, a changed setting is looked at again before any wait.
    Turned on, the first check comes `FIRST_CHECK_DELAY` after that change
    (the generation tells an off and on between two looks from no change),
    then the hourly look as before; turned off, it only waits. One
    scheduler, never a second timer.
  - Only a copy the setup program owns (`compass_service::installed_by_setup`:
    it runs from `%ProgramFiles%\Compass` and the setup's Installed apps entry
    names that folder) is updated in place. Any other copy, from `compass
    service install` or a build, is told about a newer version
    (`update.available`, logged) and its tray item, like the Updates row's
    "Download update", opens the release page. Automatic checks run only
    in an installed copy (`settings::is_installed`).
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
    longer offers (withdrawn) when a check finds the launcher up to date. The
    phase begins as `Restoring` and ends as `Ready` or `Idle` through
    `transition`; a check or an installation asked before then is refused
    (`Busy`), so a check never writes a second download beside the one being
    restored. A restored download is only logged: it is not announced. A
    check or a download takes at most 10 minutes (`REQUEST_TIMEOUT`). The
    plugin's `check` takes the builder's timeout, but the `Update` it returns
    has none, and its `download` uses that field, so a body that stalled
    would hold the phase in `Downloading` for ever and block every later
    check: `update.timeout = Some(REQUEST_TIMEOUT)` is set before `download`
    (reqwest's timeout covers the request until the body has been read), and
    a timeout is a failed download. A
    failed check or download leaves an update downloaded earlier offered. A
    purge deletes it with the
    rest of `%LOCALAPPDATA%\Compass`.
  - Installing (`Updates::install`: `run_install`, over the `InstallSteps`
    trait so that the tests drive it with a fake) is asked from the tray
    (`choose`) or from the page (`install_update`, which for an `Available`
    update opens the release page instead). It goes in this order, and every
    way back queues the settings editor's unseal before the phase is
    published again (so a command that follows the new phase is queued
    behind it; [the editor](#rust-modules)):
    1. Claim. `admit_install(expected)` takes only `Ready(expected)` to
       `Preparing(expected)` (published as `installing`), with a fresh
       attempt id. A second request (a double click, the tray), or one for
       a version a later check has replaced, finds it busy or different and
       does nothing (logged).
    2. Flush. `SettingsWorker::flush` saves the page's pending edits and
       seals the editor ([the editor](#rust-modules)), so that nothing
       accepted after the save is lost at the exit. If the settings cannot
       be saved there is no installation: unseal, `Ready` back, and "Your
       settings couldn't be saved, so the update wasn't installed: ...".
    3. Prepare. `prepared` reads `release.json` and `setup.exe`, checks that
       the restored update's version is the one asked for and verifies the
       setup again (`Update::verify`). A failure clears the cache and puts
       `Idle` back, so the page then offers Check now.
    4. Hide. `hide_for_install` posts a callback to the UI thread and waits
       up to 5 s (`HIDE_PATIENCE`) for it. The callback and the waiter share
       a `HideClaim`, one atomic that is `Pending`, `Hiding` or `Cancelled`:
       the callback claims it before it hides and does nothing if it finds it
       cancelled; on a timeout, or when the callback cannot be posted, the
       waiter cancels it. If that works, no hide will ever happen, and the
       installation gives up with "The update could not start: the window
       did not respond." (unseal, `Ready` back), with no setup started; if
       the callback had claimed it first, the hide is under way and the
       waiter waits for it. So the window never hides after the installer
       has given up, which would have dropped the page with its error. The
       answer is the hide's own result (`hide_now`: no window, or the native
       hide or visibility query failing, is an error), and an answer lost
       after the claim (`await_hide`) counts as no hide: the installation
       goes on only once the window has verifiably hidden. What a hide sets
       off (the hotkey gate, the settings thread's `Hide`,
       `compass://hidden`) follows only a hide that worked, so a window that
       failed to hide keeps its page, which then shows the error.
    5. Launch. The phase becomes `Installing`, the setup is written to a
       folder of its own under `%TEMP%` (`compass-update-*`, removed at the
       next start; `stage`) and started with
       `ShellExecuteExW` (`SEE_MASK_NOASYNC`) as `/P /UPDATE /R`, plus `/ARGS --hidden` for a
       launcher started hidden (`start_setup`): passive mode, which can ask
       for elevation (`/S` cannot), the arguments the plugin uses. Only once
       the setup has started does the launcher run Tauri's
       `cleanup_before_exit` and exit. It does not call the plugin's
       `Update::install`, which runs that cleanup (removing the tray icon)
       before starting the setup: a declined prompt then left a launcher
       with no tray icon still holding the hotkey (VM, 2026-11-24). The
       per-machine setup asks for elevation through UAC; a declined prompt
       (`ShellExecuteExW` failing with `ERROR_CANCELLED`, `launch_failure`)
       is not a failure: it unseals, puts `Ready` back and says nothing.
       Any other failure does the same and is reported, an access denied
       included: a setup that cannot be written (`stage`) and a refusal to
       run it are failures with their reason, never a declined prompt
       (`LaunchFailure`). `ShellExecuteW`, used before, answered both a
       declined prompt and a real access denied as `SE_ERR_ACCESSDENIED`.
    The setup then runs as any upgrade does ([host lifecycle](compass-service/host.md)),
    and `/R` starts the launcher again, as the desktop user (the template's
    `RunAsUser`). A failure before the hide ends as `InstallEnd::Before` and
    one after it as `InstallEnd::After`. Asked from the page, a `Before` is
    returned to it as an inline error (and logged), because the window is
    still shown; an `After` is a notification, since the window has hidden.
    Asked from the tray, both are notifications. The page is inert while an
    installation is pending ([the page's machine](ui.md)).
  - Failures are `update.failed`: a notification for a check from the tray
    and for an installation from the tray or one that failed after the
    window hid; shown on the Updates row for Check now and for an
    installation from the page that failed before the hide; a logged warning
    for an automatic check or download.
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
`settings.rs`, `settings/editor.rs`, `index_status.rs`, `layout.rs`,
`update.rs`, and `Condition` and `Severity`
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
| `appearance` (command) | page to Rust | Returns the `Appearance { seq, theme, backdrop, season }`: `theme` is `light`, `dark` or null to follow Windows, `season` is `christmas` or null. It is the look in effect, which the settings view and the date can change; `seq` rises by one with each change of theme or season, and the page applies a snapshot only if its `seq` is above the last it applied. |
| `search` (command) | page to Rust | `{ text, seq, settled }`: the full text, parsed again by the worker as the page's parse saw it (`settled` absent means false). Returns at once; the answer comes as `compass://results` with the same `seq`. A request overtaken before it started is never answered. |
| `parse` (command) | page to Rust | `{ text, settled }`. Returns the `View` of [the launcher's Rust modules](#rust-modules) (`query_syntax.rs`): `status` (`search` with its `key`, `nothing`, `no_match`, `invalid` with its `message`), `flags` (UTF-16 `start` and `end`, `chip`, `finished`, `draft`, `problem`), `notes`, `completion` and `answer` (`{ value, ghost }` or null: the answer of an arithmetic or conversion text with no flags; with `status` `nothing` it is a calculation). |
| `probe` (command) | page to Rust | `{ seq }`. Ask whether the service answers, with `Request::Status` and the same 2 s deadline as a search. Returns at once; the answer comes as `compass://service` with the same `seq`. A probe overtaken before it started is never answered; a waiting search runs first. |
| `set_view` (command) | page to Rust | `{ view }`: `bar`, `results`, `settings` or `alert`. Size the window as the bar alone (56 px), as bar, rows and footer, as the settings view (the same height as the results), or as bar and the fatal screen (272 px); the top stays where `show` put it. The window grows or shrinks to it over 150 ms (`resize.rs`). |
| `open`, `reveal`, `copy_path` (commands) | page to Rust | `{ path, query }`: `query` is the text of the search the row came from, or null. Resolve once the action has worked (the window is then hidden, and the row's item, with the pick of the search's plain query, and the values the search used are recorded in the histories); reject with a sentence for the error row. |
| `drag` (command) | page to Rust | `{ press, path, query }`: `press` is the page's number of the press that became a drag, `path` a file or folder row's (an app or Windows setting is refused). Resolves when the drag ends or is given up before it starts; after a drop the window is hidden and the item and the values the search used are recorded as for `open`. Rejects with a sentence for the error row. |
| `drag_cancel` (command) | page to Rust | `{ press }`: that press was released, or another began, or the window lost focus, or Escape was pressed; a drag of it, or of an older one, that has not started does not start. |
| `index_status` (command) | page to Rust | No payload. Ask the service for a `Status` with the same 2 s deadline as a search. Returns an `IndexStatus` told by `state`: `up` (`entries`, `complete`, `indexing`, `volumes`, each the service's `VolumeStatus` with its own `conditions`, and the `conditions` of no volume), `down` (`severity`, `code`, `message`, as `compass://service`) or `failed` (`message`: the service answered, but not with a status). |
| `drive_names` (command) | page to Rust | `{ paths }`. Returns a `DriveName { path, label, file_system }` for each path that is the root of a local drive Windows could read within 1 s for all of them; the others are left out. [On Linux](compass-ui-linux.md#names-and-file-systems-of-the-disks) for each mount point, and for a folder on a local disk without its label. |
| `copy_text` (command) | page to Rust | `{ value }`. Put the text on the clipboard; it does not hide the window. Resolves once copied; rejects with the reason (logged as `action.failed`). |
| `open_settings_file` (command) | page to Rust | No payload. Hide the window and open `ui-settings.json` (the Updates page's link; the tray has the same item). It was `open_settings`, the footer's gear, before the settings view. |
| `settings_open` (command) | page to Rust | No payload. Start a session: the file is read again and applied. Returns a `SettingsView`: `{ session, revision, settings, active_hotkey, desktop_hotkey, hotkey_error, refused, unsaved, errors, warnings, problem, installed, tray, version }`. `settings` is what the page shows (the edits not yet in the file laid over what is in effect, with the active hotkey and the three window keys); `desktop_hotkey` what [a Linux desktop](compass-ui-linux.md#assigned-by-the-desktop) assigned, null everywhere else; `hotkey_error` the configured hotkey that cannot be registered and `refused` a `FieldNote` (`{ field, message }`, or null) for a recorded hotkey or window key that was refused or found taken by another program; `unsaved` the fields whose write failed; `errors` the `{ field, message }` (a `FieldNote`) of fields that could not be applied; `warnings` the same for fields applied with a problem; `problem` what is wrong with the file or its saving; `installed` whether autostart and automatic updates apply; `tray` whether the desktop shows Compass in a tray, always true on Windows. Rejects only if the settings thread is unavailable. |
| `settings_edit` (command) | page to Rust | `{ session, edit }`, `edit` being `{ field, value }` for `theme` (`system`, `light`, `dark`), `limit` (clamped to 1 to 200), `autostart`, `seasonal`, `fuzzy`, `history` or `updates` (booleans), or `open_key`, `open_folder_key` or `copy_path_key` (the text of a recorded key, checked by `settings/keys.rs`; a refusal comes back as `refused`). Kept as pending, not yet written (the theme previews at once). Returns the `SettingsView`; rejects with `stale` when `session` is not the latest. |
| `settings_commit` (command) | page to Rust | `{ session }`. Write and apply what is pending (leaving a page); returns the `SettingsView`, or rejects with `stale`. |
| `settings_close` (command) | page to Rust | `{ session }`. The page left Settings' main page for the search, or was answered a session it no longer waits for. For the latest session it does what a hide does ([the editor](#rust-modules)); an older session's close changes nothing. |
| `settings_record` (command) | page to Rust | `{ session, on, attempt }`. Starts or ends the hotkey recorder, so that the accepted shortcut, and a system chord the editor holds for the recording, reaches the page as `compass://hotkey-recorded` instead of toggling the window. Returns a `RecordAnswer { recording, view }`: `recording` is whether recording is on (false when the session is not the open one, when an installation has sealed the editor, and always for `on` false); `view` is the `SettingsView` for the latest session, so that a refusal cleared by a recording's start reaches the page, and null otherwise. `attempt` is the page's own count of recordings, which the event carries back. |
| `settings_taken` (command) | page to Rust | `{ session, field, hotkey, virtual_key }`, `field` being the row that listens (`hotkey` or a window key's): a key release whose key-down the page never saw while the field listened, with the combination held at the release and the key's virtual key ([the editor](#rust-modules)). Returns the `SettingsView` carrying `refused` when the probe found the combination registered by another program, otherwise null (a stale session, a key Compass holds, free, a probe that failed). Recording is not ended. |
| `settings_set_hotkey` (command) | page to Rust | `{ session, hotkey }`, the text of a recorded shortcut (`Ctrl+Shift+K`). Registers it, saves it and releases the old one ([the editor](#rust-modules)); a refusal is `refused` (field `hotkey`) in the returned `SettingsView`. Rejects with `stale`. |
| `window_keys` (command) | page to Rust | No payload. Returns the current `WindowKeys { seq, keys }`: for each of Open, Open folder and Copy path a `WindowKey { field, text, virtual_key, ctrl, alt, shift, taken }`, `taken` being the message of a key that Compass's hotkey or another program holds, or null. Works without a settings session; before the first check of the editor it is the settings read at start, unprobed (`seq` 0). |
| `settings_view` (command) | page to Rust | `{ session }`. Returns the current `SettingsView` of the session if it is the latest and open, otherwise null; changes nothing. The page asks it after an installation fails, whose save may have left a field `unsaved`. |
| `clear_history` (command) | page to Rust | No payload. Delete the history of used flag values and that of opened items (the tray's item does the same, logging a failure), then search again. Resolves once both files are deleted (or were not there) and rejects with the reason, naming which failed; it works with the history setting off. |
| `check_updates` (command) | page to Rust | No payload. Check for a new version, never installing and never notifying. Resolves with a `CheckOutcome`: `{ outcome: "latest", version }` (the running one), `{ outcome: "found", version }`, `{ outcome: "failed", message }` or `{ outcome: "busy" }` (another check, the restore, a download or an installation is under way). The phase is also published as `compass://updates`. |
| `install_update` (command) | page to Rust | `{ version }`, the version the page showed as `ready` or `available`. For `available` it opens the release page; for `ready` it runs the installation of [update.rs](#rust-modules) (save the settings, verify, hide, start the setup); once the setup has started the launcher exits, so there is no answer. Rejects with the reason when the installation could not begin: the settings could not be saved, the cache is bad, the window did not hide. It resolves for a declined UAC prompt and for a request that found the phase no longer `ready` for that version. A failure after the window hid is a notification, not a rejection. On Linux the answer comes once the package manager has ended, which waits for a password, so the page does not hold its later calls for it ([updates on Linux](compass-ui-linux.md#updates)). |
| `update_status` (command) | page to Rust | Returns the `UpdateSnapshot { seq, status }`; `status` is `{ state }` with `idle`, `checking`, `downloading` (with `version` and `progress`, a percent or null), `ready`, `available` or `installing` (with `version`). |
| `open_log_folder` (command) | page to Rust | No payload. Show the launcher's log file in Explorer; rejects with the reason, which the page shows under the links. |
| `compass://shown` (event) | Rust to page | No payload. The window was just shown: focus the input and select the query, search it again. |
| `compass://hidden` (event) | Rust to page | No payload. The window was hidden by any route: stop retrying, drop a deferred Enter. |
| `compass://appearance` (event) | Rust to page | The same `Appearance`, sent at startup and whenever the theme or the season changes (a preview in the settings view, each show of the window and the `seasonal` switch included). |
| `compass://options` (event) | Rust to page | The new `generation` (a number) of the search options, sent when a `limit`, `fuzzy`, `multi_word` or `windows_settings` change took effect. It is native, not an answer of a session, so it is never lost when the settings page has closed. |
| `compass://reparse` (event) | Rust to page | No payload. The `currency` setting changed: parse the text again (its answer may go or come), without searching the same query again. |
| `compass://updates` (event) | Rust to page | The `UpdateSnapshot { seq, status }`, at every change of the updater's phase and of a download's percent. The page keeps the highest `seq`. |
| `compass://hotkey-recorded` (event) | Rust to page | `RecordedHotkey { session, attempt, hotkey }` (generated into `bindings.ts`): the session and attempt of the recording that was on, and the text of the hotkey pressed, the accepted one or a system chord of the recording. The page takes it as the recorded hotkey if the session and attempt are its own (for the accepted one, "unchanged"). |
| `compass://keys` (event) | Rust to page | The `WindowKeys` snapshot, whenever the keys in effect or their `taken` messages change (the editor checks at each show and after each save, reload or hotkey change). Native, not a session's answer, so it also reaches the page with Settings closed. The page keeps the highest `seq`. |
| `compass://results` (event) | Rust to page | `{ seq, generation, status, ... }`, flat; `generation` is that of the options the search ran with. `status` is `ok` (with `entries`, `complete`, `warnings`), `empty` (nothing to search for), `invalid`, `not_running`, `not_responding` or `failed` (each with `message`). An entry is `{ path, name, is_dir, attributes, modified }` (Windows attribute bits; Unix seconds or null). A failure also carries the `severity` and `code` of [§5.1](../ARCHITECTURE.md#51-conditions); the page takes `fatal` for the unreachable service. |
| `compass://service` (event) | Rust to page | The answer to a `probe`: `{ seq, state: "ok" }`, or `{ seq, state: "down", severity: "fatal", code, message }` with `code` one of `service.not_running`, `service.not_responding`, `service.refused`. Any reply of the service, an error reply included, is `ok`. |
| `icon://` (URI scheme) | page to Rust | `http://icon.localhost/icon?path=<full path>&size=<px>&v=<modified>`, answered with a PNG or a status ([shell icons](#shell-icons)); `/windows-settings-symbols.ttf` is the Settings app's symbol font. |

The CSP allows images from `self`, `data:`, `icon:` and `http://icon.localhost`,
fonts from `http://icon.localhost` alone,
and `capabilities/default.json` still grants `core:default` only.

## Shell icons

Icons must never delay results and one bad file must not break the others, so
`shell_icon.rs`, its `workers.rs` and `windows/icons.rs` are built around
isolation (the policy, in `workers.rs`, is generic over the extraction, in
`icons.rs`, and its tests drive it with a fake one, without the Shell):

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
  (`shell:AppsFolder\...`) has an icon of its own whatever its name looks like,
  and so has a Control Panel row (`settings:<id>`), whose item ID list the
  extractor looks up in the list of Windows settings.
  A folder named like a file type is answered but not cached under that type.
  Failures go to a negative cache of 1024 and are answered 404 at once.
- A request is `GET /icon?path=<full path>&size=<px>&v=<version>` (the host is
  `icon.localhost` on Windows, `localhost` elsewhere; only the path and query
  matter); the path must be absolute, an app row or a Windows setting, and the
  size 16 to 256.
  The Shell's bitmap is 32-bit premultiplied BGRA, read top down
  (`Bitmap::pixels`) and made straight RGBA (`straighten`); a bitmap with no
  alpha anywhere is an old icon format and is opaque. The worker's doorbell
  (`EventBell`) uses `windows-sys`, whose event functions the workspace already
  builds (the `windows` crate's need its `Win32_Security` feature).

## Known limits

- The window stays on top while a result is dragged out of it, so the part of
  a target under it is not reachable.
- While a target is still taking a drop the launcher stays usable, but it does
  not start another drag. Explorer copies inside the drop, so a large folder
  dragged to it holds the next drag back until it is copied. On the Windows 11 build tested, asking the Shell's
  data object for asynchronous extraction changes nothing: it accepts the
  request and stays synchronous. A data object of
  Compass's own around the Shell's was judged not worth its risk.
- A target that expects the source of a drag to delete the file after a move
  ends with a copy (user decision: Compass never deletes it).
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
- Windows settings (issue #28): settings of hardware, editions or policies
  this PC does not have are listed, and open Settings without going to them; a
  later build could ignore the requests altogether. A catalogue file that
  still parses but lost part of its entries is used as it is, and an XML
  reference (`&amp;`) or CDATA in a field is not decoded (no Settings entry
  measured has one). A search made before the catalogue is read has no
  settings until the next one, and a new display language or a Windows update
  needs the launcher restarted.
- Listing the Control Panel (issue #232) makes the Shell load every
  registered `.cpl` file for a moment, in the launcher's process, once per
  start; both folders do it, and icons and opening do not. A file that
  crashes there takes the launcher down at each start, and one stuck while it
  loads can block the threads that open results. The log says "listing the
  Control Panel's tools and tasks" before it starts, and
  `"windows_settings": false` in the settings file avoids it. A process of
  its own for the listing was judged not worth it until such a file is
  reported: PowerToys, Wox and Open-Shell list the same folders in their own
  process.
- The order "ordinary files, single settings, hidden and noisy files" is a
  fixed offset among scores that overlap (accepted by the user 2026-12-23):
  an ordinary file deeper than 16 components (drive and name included; a few
  less with several words out of order) can come after a single setting,
  and a shallow hidden or system file, mostly when changed recently or matched
  by its full name, before one. On one PC's index, 99.98 % of 200,606 ordinary
  files and 99.42 % of 1,727 hidden or system files were on their side.
- A drive that takes more than 1 s to tell its label is shown on Index status
  by its letter, with its file system unknown, until the page is opened again
  or the drives change: a look that timed out is not told from one that found
  nothing.
- A hand edit of the settings file made while Settings is open applies when
  the page is left or the window hides, not at once: the reload waits for
  the view to close. A commit made from the page reads the file again first
  and keeps what was edited since, except for a field the page changed too,
  where the page's value wins. A file that is missing when the watch reports
  a change is left alone until the next commit, open or hide recreates it.
- If the watch of the settings folder cannot start (logged), hand edits apply
  when Settings is opened.
- An edit of the settings page whose IPC is delayed past the next time
  Settings is opened (a show and a click on the gear) is refused, even for
  another field, and logged. Human timing makes this practically
  unreachable, and refusing it keeps the fence between sessions: a late
  edit of an older session must never overwrite a newer one's.
- The hotkey field shows the reason the plugin gives for a refused
  shortcut. A combination another program has registered is told only from
  the key's release, which Windows still delivers when it gives the press to
  that program, and only when the combination is pressed in the usual order
  (modifiers down, the key, the key released first). It is not told when a
  modifier is released before the key or was held from before the recording
  started; when the program takes the press with a keyboard hook, not a
  registration (the probe finds the combination free), or swallows the
  release too; for a press of a key Compass holds with other modifiers;
  when the key's name and virtual key disagree (the numeric keypad with Num
  Lock off); and for combinations that move the focus before the release
  (Win+E: Explorer takes the foreground). The message names the combination
  held at the release, not proof of what was pressed: a modifier added while
  the key was down changes it. There is no global hook and nothing is
  injected or swallowed, so the other program still gets its hotkey.
- The window's keys (issue #133) are checked for another program's
  registration the same way, so the same limits hold. Only a `RegisterHotKey`
  owner is found: a program that takes keys with a low-level keyboard hook,
  or otherwise eats them, is not reported. The check is a sample taken
  when the window shows and when the keys change, so a program that
  registers the key later is seen at the next show. The probe registers the
  combination for an instant, and a press of it at that moment can be lost
  (the hotkey field's probe has the same limit). While a key row records,
  Compass's own hotkey still shows and hides the window, so it cannot be
  recorded there, and a release of any key Compass's hotkey uses is not
  reported as taken, whatever its modifiers. A key row's recording clears
  the last refusal in the page only, so the answer of a probe still in
  flight from the previous recording can bring that refusal back after a
  quick restart; it is a note and saves nothing. On an AltGr layout,
  Ctrl+Alt plus a key with an AltGr character is turned into that character
  by Windows and never matches; `keys.rs` does not know the layout and
  accepts it (measured in [the page's document](ui.md)).
- A file the settings view cannot read or parse is not written over: the
  page's edits stay pending, "Not saved" with the reason, until the file is
  readable again.
- Autostart is registered only for an installed copy, under `%ProgramFiles%`
  (`compass service install`) or `%LOCALAPPDATA%\Programs`, and only once the
  user has started the launcher there.
- The Christmas look follows the date at each show of the window, not while
  it stays open, and the `seasonal` switch has no live preview: it applies
  when the Settings page is left.
- Not checked by hand: Ctrl+Shift+C in the real window (the clipboard round
  trip is an ignored Rust test), "Open with" for a file with no program, a
  cancelled elevation prompt, revealing a folder or a drive root, a shell
  extension that really hangs (the time limit and the abandoned workers are
  tested with a fake extractor), the tray menu, real typing and the real
  hotkey (the window scripts drive the page instead), several monitors or scaling other than 200 %, the light theme,
  and the keystroke-to-paint numbers on the VM's index (#32, #45).
- The ghost completion shows only while the input's text fits in the bar:
  the copy under the input does not follow its sideways scroll, so past that
  width the completion falls outside and is clipped. The answer's ghost is
  clipped the same way.
- The calculator has no thousands separators, no `x` or `%` operator (`x`
  would answer file names such as `1920x1080`; modulo or percent would be a
  guess), no `e` notation and no functions. A difference below `1e-12` that
  is within its operands' rounding error is taken as 0 before any later
  operation, so magnifying it afterwards gives 0: `(1-0.9999999999999999)*100000000000000`
  shows 0. A conversion takes one number, not an expression, currencies
  included.
- Currencies are the ECB's: the euro and the 29 it publishes, at its daily
  reference rates (no intraday rates, none on its holidays). New rates, and
  the date note once a day passes, reach an answer already on screen only at
  the next edit; the switch re-parses at once. A download of a day older
  than the one held (a stale cache on the way) is refused like a failure
  and tried again after 15 minutes, until a current one comes; so rates
  held with a day in the future (a hand-damaged `rates.json` or a bad
  feed) refuse every download until the ECB reaches that day, unless
  `rates.json` is deleted with the launcher stopped.
- Only `:type`, `:kind` and `:in` have completion and history; `:modified`
  and the other value flags suggest nothing. After `:in C:\x\folder.\` the
  folders suggested are those of `C:\x\folder`.
- A file below a folder ending in a space can still be taken for another if
  the folder without the space appears between the check and the Shell's own
  lookup. A program started from such a folder does not have it as its working
  directory, and `cmd.exe` does not find a script there.

The page is described in [ui.md](ui.md). Back to the overview: [ARCHITECTURE.md](../ARCHITECTURE.md)
